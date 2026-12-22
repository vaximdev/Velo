use super::*;
use crate::nvidia;
use discover::Release;
use std::env;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::thread::Builder;
use velo_settings::conflicts;
use velo_settings::conflicts::Preview;
use velo_settings::{
    Value, legacy,
    resolve::{Layers, resolve},
    store::Ini,
    velo_config::VeloConfig,
};
use velo_settings_core::lock::{LockProbe, classify_marker, lock_path};

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PrewarmProgress {
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub done: u32,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub pid: u32,
}

/// Read the engine's atomic `--progress-file` (`logs/prewarm-progress.json`) for the Launching view.
pub fn read_prewarm_progress(root: &Path) -> Option<PrewarmProgress> {
    let file_path = inside(root, Path::new("logs/prewarm-progress.json")).ok()?;
    let raw_bytes = read(&file_path, 65536).ok()?;
    serde_json::from_slice(&raw_bytes).ok()
}

fn same_installation(root: &Path, picture: Option<&Path>) -> Result<bool> {
    let Some(file_path) = picture.and_then(|this_image| this_image.canonicalize().ok()) else {
        eprintln!("warning: running game image could not be identified");
        return Ok(false);
    };
    Ok(file_path.starts_with(root.canonicalize()?))
}
#[test]
fn positive_match_only() {
    let tempdir_result = tempfile::tempdir().unwrap();
    let path_result = tempdir_result.path();
    assert!(!same_installation(path_result, None).unwrap());
    assert!(!same_installation(path_result, Some(&path_result.join("unknown"))).unwrap());
    assert!(same_installation(path_result, Some(path_result)).unwrap())
}
pub fn ensure_idle(root: &Path) -> Result<()> {
    let marker = lock_path(&root.join("velo.toml"));
    let marker = inside(
        root,
        Path::new(marker.file_name().context("settings lock name")?),
    )?;
    let stale = match fs::read(&marker) {
        Ok(raw_bytes) => match classify_marker(
            std::str::from_utf8(&raw_bytes).unwrap_or_default(),
            is_live_velo_pid,
        ) {
            LockProbe::Held(_) => anyhow::bail!("game already running at this installation"),
            LockProbe::Stale(_) => Some(raw_bytes),
            LockProbe::Free => None,
        },
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("Read settings lock"),
    };
    let mut sys = sysinfo::System::new();
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing(),
    );
    let candidates: Vec<_> = sys
        .processes()
        .values()
        .filter(|item| is_game_process(item.name()))
        .map(|item| item.pid())
        .collect();
    if !candidates.is_empty() {
        sys.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&candidates),
            true,
            sysinfo::ProcessRefreshKind::nothing()
                .with_cmd(sysinfo::UpdateKind::Always)
                .with_exe(sysinfo::UpdateKind::Always),
        );
    }
    for item in sys.processes().values() {
        if is_game_process(item.name()) {
            // The read-only profile/cpu-variant queries use the same executable as the game.
            if item
                .cmd()
                .get(1)
                .is_some_and(|argument| argument == "nv-profile" || argument == "cpu-variant")
            {
                continue;
            }
            ensure!(
                !same_installation(root, item.exe())?,
                "game already running at this installation since {}",
                item.start_time()
            )
        }
    }
    // Recheck after the process scan in case a game claimed settings in the meantime.
    match fs::read(&marker) {
        Ok(current) if stale.as_ref() == Some(&current) => {
            let _ = fs::remove_file(marker);
        }
        Ok(current) => ensure!(
            !matches!(
                classify_marker(
                    std::str::from_utf8(&current).unwrap_or_default(),
                    is_live_velo_pid
                ),
                LockProbe::Held(_)
            ),
            "game already running at this installation"
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Recheck settings lock"),
    }
    Ok(())
}

fn is_velo_image(picture: &Path) -> bool {
    picture.file_name().is_some_and(|name| {
        let name = name.to_string_lossy().to_ascii_lowercase();
        (cfg!(not(windows)) && name == "velo")
            || (name.starts_with("velo")
                && name.ends_with(".exe")
                && !name.starts_with("velo-launcher")
                && !name.starts_with("velo_launcher"))
    })
}

fn marker_start_matches(created_unix: u64, started_unix: u64) -> bool {
    // The engine records the time it claims settings, which can be after its
    // process creation. A reused PID was created after that claim. Allow one
    // second for timestamp resolution around the boundary.
    started_unix == 0 || created_unix <= started_unix.saturating_add(1)
}

#[cfg(windows)]
fn is_live_velo_pid(pid: u32, started_unix: u64) -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        Win32::{
            Foundation::{FILETIME, WAIT_TIMEOUT},
            System::Threading::{
                GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
                WaitForSingleObject,
            },
        },
        core::{Owned, PWSTR},
    };

    // Retain one handle for the name, creation time and liveness queries.
    unsafe {
        let Ok(raw_handle) = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        ) else {
            return false;
        };
        let raw_handle = Owned::new(raw_handle);
        let mut file_path = vec![0u16; 32768];
        let mut length = file_path.len() as u32;
        if QueryFullProcessImageNameW(
            *raw_handle,
            PROCESS_NAME_WIN32,
            PWSTR(file_path.as_mut_ptr()),
            &mut length,
        )
        .is_err()
            || !is_velo_image(Path::new(&std::ffi::OsString::from_wide(
                &file_path[..length as usize],
            )))
        {
            return false;
        }

        if started_unix != 0 {
            let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
            if GetProcessTimes(
                *raw_handle,
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
            .is_ok()
            {
                let ticks =
                    (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
                let created_unix = (ticks / 10_000_000).saturating_sub(11_644_473_600);
                if !marker_start_matches(created_unix, started_unix) {
                    return false;
                }
            }
        }
        WaitForSingleObject(*raw_handle, 0) == WAIT_TIMEOUT
    }
}

#[cfg(not(windows))]
fn is_live_velo_pid(pid: u32, started_unix: u64) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind};

    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    system.process(pid).is_some_and(|process| {
        !matches!(
            process.status(),
            ProcessStatus::Dead | ProcessStatus::Zombie
        ) && process.exe().is_some_and(is_velo_image)
            && marker_start_matches(process.start_time(), started_unix)
    })
}

fn is_game_process(name: &OsStr) -> bool {
    matches!(
        name.to_string_lossy().to_ascii_lowercase().as_str(),
        "velo.exe" | "velo-znver5.exe" | "velo-alderlake.exe" | "velo"
    )
}

/// Build v0.7.0 engine CLI arguments with `--config <root>\velo.toml` and
/// `--progress-file <root>\logs\prewarm-progress.json`.
pub fn args_v07(root: &Path, title: &Path, config: &VeloConfig) -> Result<Vec<String>> {
    let console = config.effective_console();
    ensure!(title.is_absolute() && matches!(console, "series-s" | "series-x"));
    let config_path = root.join("velo.toml");
    let progress_path = root.join("logs").join("prewarm-progress.json");
    let mut arguments = vec![
        "run".into(),
        title.to_str().context("title")?.into(),
        "--execute".into(),
        "--console".into(),
        console.into(),
        "--config".into(),
        config_path.to_str().context("config path")?.into(),
        "--progress-file".into(),
        progress_path.to_str().context("progress path")?.into(),
    ];
    for (flag, value) in [
        ("--stream-budget", config.graphics.stream_budget),
        ("--card-budget", config.graphics.card_budget),
    ] {
        if value > 0 {
            arguments.extend([flag.into(), value.to_string()]);
        }
    }
    arguments.push("--".into());
    Ok(arguments)
}

pub fn args(title: &Path, console: &str, option: &Map<String>) -> Result<Vec<String>> {
    ensure!(title.is_absolute() && matches!(console, "series-s" | "series-x"));
    let mut arguments = vec![
        "run".into(),
        title.to_str().context("title")?.into(),
        "--execute".into(),
        "--console".into(),
        console.into(),
    ];
    for item in ["stream_budget", "card_budget"] {
        if let Some(v) = option
            .get(item)
            .filter(|s| !matches!(s.as_str(), "default" | "title"))
        {
            let parse_result = v.parse::<u32>()?;
            ensure!(parse_result > 0);
            arguments.extend([
                format!("--{}", item.replace('_', "-")),
                parse_result.to_string(),
            ])
        }
    }
    arguments.push("--".into());
    Ok(arguments)
}
fn options(root: &Path) -> Result<Map<String>> {
    let join_result = root.join("options.ini");
    clean(&join_result)?;
    if !join_result.try_exists()? {
        return Ok(Map::new());
    }
    Ok(frontier::launch_options(&Ini::decode(&read(
        &join_result,
        4 << 20,
    )?)?))
}
fn wire(contents: &str, this_text: &str) -> String {
    match (contents, this_text) {
        ("streamline", "on") => "streamline",
        ("streamline", "off") => "",
        ("vsync" | "no_tearing" | "mfg_unlocker", "on") => "1",
        ("vsync" | "no_tearing" | "mfg_unlocker", "off") => "0",
        _ => this_text,
    }
    .into()
}
pub fn signed_preview(
    root: &Path,
    release: &Release,
    option: &Map<String>,
    game: &Map<String>,
    environment: &Map<String>,
) -> Result<(Preview, Map<String>)> {
    let mut output: Map<String> = release
        .paths
        .iter()
        .map(|(k, p)| (k.clone(), root.join(p).to_string_lossy().into_owned()))
        .collect();
    let mut layers = Layers::default();
    for setting in &release.catalog.settings {
        let source = if setting.owner == "game" {
            game
        } else {
            option
        };
        if let Some(v) = source.get(&setting.key) {
            let ascii_lowercase = v.to_ascii_lowercase();
            if setting
                .domain
                .accepts(&Value::String(ascii_lowercase.clone()))
            {
                layers
                    .owner
                    .insert(setting.key.clone(), ascii_lowercase.clone().into());
            } else {
                ensure!(
                    setting.key == "frame_rate" && frontier::custom_rate(&ascii_lowercase),
                    "unsupported saved {}",
                    setting.key
                )
            }
            if let Some(this_environment) = &setting.env
                && setting.owner == "options"
                && ascii_lowercase != "default"
            {
                output.insert(
                    this_environment.clone(),
                    wire(&setting.key, &ascii_lowercase),
                );
            }
        }
        if let Some(this_environment) = &setting.env
            && let Some(v) = environment.get(this_environment)
            && setting.domain.accepts(&Value::String(v.clone()))
        {
            layers.env_ini.insert(setting.key.clone(), v.clone().into());
        }
    }
    let known_facts = Map::new();
    let chosen_plan = resolve(&release.catalog, &layers, &known_facts)?;
    let preview = conflicts::solve_mode(
        &release.catalog,
        &release.rules,
        &chosen_plan.effective,
        &known_facts,
        &chosen_plan.pins,
        true,
    )?;
    Ok((preview, output))
}
fn signed_env(
    root: &Path,
    release: &Release,
    option: &Map<String>,
    game: &Map<String>,
    environment: &Map<String>,
) -> Result<(Map<String>, Vec<String>)> {
    let (preview, mut output) = signed_preview(root, release, option, game, environment)?;
    ensure!(
        preview.blockers.is_empty(),
        "conflicts {:?}",
        preview.blockers
    );
    for change in preview.changes {
        let get_result = release.catalog.get(&change.key)?;
        let lookup_key = get_result.env.clone().context("unsupported repair")?;
        if let Some(v) = change.after.as_ref().and_then(Value::as_str) {
            output.insert(lookup_key, wire(&change.key, v));
        } else {
            output.remove(&lookup_key);
        }
    }
    if output.get("VELO_FG_BACKEND").is_some_and(String::is_empty) {
        output.remove("VELO_FG_BACKEND");
    }
    if output
        .get("VELO_FRAME_WARP")
        .is_some_and(|this_value| this_value == "on")
    {
        output.insert("VELO_FG_BACKEND".into(), "native".into());
    }
    let mut warnings = Vec::new();
    for lookup_key in [frontier::SHADER_REPLACE, "VELO_CORES"] {
        if let Ok(value) = env::var(lookup_key)
            && !value.is_empty()
        {
            output.insert(lookup_key.into(), value);
        }
    }
    frontier::core_placement(option, environment, &mut output, frontier::intel_hybrid());
    frontier::shader_overrides(root, option, environment, &mut output, &mut warnings)?;
    signed_overrides(
        &mut output,
        env::var("VELO_TEXTURE_BIAS").ok().as_deref(),
        environment,
    );
    Ok((output, warnings))
}

fn signed_overrides(mapping: &mut Map<String>, bias: Option<&str>, environment: &Map<String>) {
    let lookup_key = "VELO_TEXTURE_BIAS";
    if let Some(value) = bias.filter(|bia| !bia.is_empty()) {
        mapping.insert(lookup_key.into(), value.into());
    } else {
        mapping
            .entry(lookup_key.into())
            .or_insert_with(|| "auto".into());
    }
    for (k, v) in environment {
        if v.is_empty() {
            mapping.remove(k);
        } else {
            mapping.insert(k.clone(), v.clone());
        }
    }
}
#[test]
fn signed_texture_bias_precedence() {
    let lookup_key = "VELO_TEXTURE_BIAS";
    let layer = |value: Option<&str>| {
        value
            .map(|this_value| Map::from([(lookup_key.into(), this_value.to_owned())]))
            .unwrap_or_default()
    };
    for (option, shell, ini, expected) in [
        (None, None, None, Some("auto")),
        (Some("1"), Some(""), None, Some("1")),
        (Some("1"), Some("0.75"), None, Some("0.75")),
        (Some("1"), Some("0.75"), Some("0.5"), Some("0.5")),
        (Some("1"), Some("0.75"), Some(""), None),
    ] {
        let mut output = layer(option);
        signed_overrides(&mut output, shell, &layer(ini));
        assert_eq!(output.get(lookup_key).map(String::as_str), expected);
    }
}

fn logs(root: &Path) -> Result<(fs::File, fs::File)> {
    let log = root.join("logs");
    clean(&log)?;
    fs::create_dir_all(&log)?;
    let open = |name: &str| -> Result<fs::File> {
        let join_result = log.join(name);
        clean(&join_result)?;
        if join_result.try_exists()? {
            let previous = log.join(format!("{name}.prev"));
            clean(&previous)?;
            fs::rename(&join_result, previous)?
        }
        Ok(fs::File::create_new(join_result)?)
    };
    Ok((open("play.log")?, open("play.log.err")?))
}
pub fn vrr_rate(hz: u32, game: &Map<String>) -> Option<u32> {
    use velo_settings::pacing::*;
    let fg = game
        .get("frame_generation")
        .and_then(|value| value.strip_suffix('x'))
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|item| (2..=6).contains(item))
        .unwrap_or(1);
    resolve_cap(
        CapRequest::Auto,
        Some(Display {
            num: hz.into(),
            den: 1,
            vrr_confirmed_or_assumed: true,
        }),
        Some(fg),
        Policy::default(),
    )
    .map(|item| item.base_millihz / 1000)
}
pub struct LaunchPlan {
    title_id: String,
    base: PathBuf,
    r: Release,
    use_v07: bool,
    argv: Vec<String>,
    vars: Map<String>,
    env: Map<String>,
    game: Map<String>,
    screen: Option<String>,
    warnings: Vec<String>,
    memory: Option<String>,
    clean_launch: bool,
    mods_active: bool,
    auto_backup_saves: bool,
    slot: Option<frontier::LaunchSlot>,
    _lock: fs::File,
    #[cfg(windows)]
    _mutex: std::os::windows::io::OwnedHandle,
}

#[test]
fn play_uses_verified_engine_capabilities_and_migrates_under_its_launch_lock() -> Result<()> {
    for version in ["v1.0.0", "v0.8.0", "v0.7.0-ux-preview", "v0.6.3"] {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        fs::create_dir_all(root.join("bin"))?;
        fs::create_dir_all(root.join("data/1234ABCD"))?;
        fs::write(
            root.join("bin/version.json"),
            format!(r#"{{"version":"{version}"}}"#),
        )?;
        fs::write(root.join("bin/velo.exe"), b"engine")?;
        fs::write(root.join("title.exe"), b"title")?;
        for name in discover::GAME_FILES {
            fs::write(root.join(name), [])?;
        }
        fs::write(root.join("options.ini"), "ds_speaker = off\n")?;
        let settings = root.join("data/1234ABCD/settings.ini");
        fs::write(&settings, "[picture]\nhdr_vignette = 0.50\n")?;
        let v07 = legacy::check_engine_version(version).is_native();
        if !v07 {
            fs::write(root.join("velo.toml"), "[meta]\nsetup_done = true\n")?;
        }
        let pack = root.join("bin/shader-replace");
        fs::create_dir_all(&pack)?;
        fs::write(pack.join("abc123.dxil"), b"dxil")?;
        fs::write(
            pack.join("MANIFEST.json"),
            format!(
                r#"{{"schema":1,"release":"{version}","version":"{version}","compat_version":"{version}","files":{{"abc123.dxil":"sha"}}}}"#
            ),
        )?;
        let chosen_plan = prepare(root, (!v07).then_some("PS5 Pro"), true, || {
            Ok(discover::Hardware {
                vendor: Some(0x1002),
                ..Default::default()
            })
        })?;
        for flag in ["--config", "--progress-file"] {
            assert_eq!(
                chosen_plan.argv.iter().any(|argument| argument == flag),
                v07
            );
        }
        drop(chosen_plan);
        assert_eq!(settings.exists(), !v07);
        assert_eq!(root.join("options.ini").exists(), !v07);
        if v07 {
            let log = fs::read_to_string(root.join("logs/system.log"))?;
            assert!(!log.contains("check[game.files]"), "{log}");
            assert!(log.contains("check[game.build] Warning"), "{log}");
            let mut config = store::load_velo(root)?;
            assert!(!config.controls.ds_speaker && config.graphics.vignette);
            config.ui.reduce_motion = true;
            store::save_velo(root, &config, "Reduce motion")?;
            assert_eq!(
                store::load_velo(root)?.graphics.game["hdr_vignette"],
                "0.50"
            );
            assert!(
                pack.join("abc123.dxil").is_file(),
                "{version} pack quarantined"
            );
        }
    }
    Ok(())
}

// The fixture has PE headers but no NVIDIA Authenticode signature.
#[cfg(all(test, not(windows)))]
#[test]
fn installed_mfg_unlocker_resolves_the_rtx_20_and_30_launch_plan() -> Result<()> {
    use velo_settings_core::pipeline::{FgBackend, NvidiaArch};

    for (model, arch) in [
        ("2080", NvidiaArch::Turing20),
        ("3080", NvidiaArch::Ampere30),
    ] {
        let hardware = discover::Hardware {
            gpu: Some(format!("GeForce RTX {model}")),
            vendor: Some(0x10de),
            hags_enabled: Some(true),
            is_windows_11_or_newer: true,
            refresh: Some(144),
            ..Default::default()
        };
        for name in ["winmm.dll", "MFGUnlocker.dll"] {
            let folder = tempfile::tempdir()?;
            let root = folder.path();
            let sl = root.join("bin/streamline");
            fs::create_dir_all(&sl)?;
            fs::write(root.join("bin/version.json"), br#"{"version":"v0.8.0"}"#)?;
            fs::write(root.join("bin/velo.exe"), b"fixture")?;
            fs::write(root.join("title.exe"), b"fixture")?;
            for game_file in discover::GAME_FILES {
                fs::write(root.join(game_file), [])?;
            }

            let mut pe = mods::pe::synthetic_pe(0x8664, true, &[0; 160]);
            let nt = 0x80;
            pe[nt + 24..nt + 26].copy_from_slice(&0x020bu16.to_le_bytes());
            pe[nt + 168..nt + 172].copy_from_slice(&((nt + 176) as u32).to_le_bytes());
            pe[nt + 172..nt + 176].copy_from_slice(&8u32.to_le_bytes());
            for library in [
                "nvngx_dlss.dll",
                "nvngx_dlssg.dll",
                "nvngx_dlssd.dll",
                "sl.interposer.dll",
                "sl.common.dll",
                "sl.dlss_g.dll",
                "sl.reflex.dll",
                "sl.pcl.dll",
            ] {
                fs::write(sl.join(library), &pe)?;
            }
            let picked = root.join(name);
            fs::write(&picked, &pe)?;
            assert_eq!(
                crate::mfg_unlocker::install_mfg_unlocker(root, &picked)?,
                name
            );

            for multiplier in ["2x", "3x"] {
                let mut config = VeloConfig::default();
                config.edit_document(|document| {
                    document.set("graphics", "fg_backend", "dlss_streamline");
                    document.set("graphics", "fg_multiplier", multiplier);
                    document.set("graphics", "mfg_unlocker", "auto");
                    document.set("display", "vsync", "off");
                });
                store::save_velo(root, &config, "Streamline frame generation")?;
                let config = store::load_velo(root)?;
                let capabilities = frontier::system_caps(root, &hardware, &config);
                assert_eq!(capabilities.nvidia_arch, arch);
                assert!(capabilities.has_mfg_unlocker_dll);
                let effective = frontier::effective_pipeline(root, &config, &hardware);
                assert_eq!(effective.fg_backend, FgBackend::DlssStreamline);
                assert_eq!(effective.fg_multiplier.as_str(), multiplier);
                assert_eq!(effective.mfg_unlocker.effective, "on");
                let case = format!("RTX {model}, {name}, {multiplier}");
                let guardrails = frontier::evaluate_guardrails(root, &config, &hardware);
                assert!(guardrails.is_empty(), "{case}: {guardrails:?}");
                let chosen_plan = preflight(root, &hardware)?;
                assert!(chosen_plan.use_v07, "{case}");
                assert_eq!(chosen_plan.vars["VELO_FG_BACKEND"], "streamline", "{case}");
                assert_eq!(chosen_plan.vars["VELO_MFG_UNLOCKER"], "1", "{case}");
                assert!(
                    chosen_plan.warnings.is_empty(),
                    "{case}: {:?}",
                    chosen_plan.warnings
                );
            }
        }
    }
    Ok(())
}

pub fn preflight(root: &Path, hardware: &discover::Hardware) -> Result<LaunchPlan> {
    prepare(root, None, false, || Ok(hardware.clone()))
}

fn prepare(
    root: &Path,
    profile: Option<&str>,
    force_v3: bool,
    hardware: impl FnOnce() -> Result<discover::Hardware>,
) -> Result<LaunchPlan> {
    let base = resolved_root(root)?;
    let root = base.as_path();
    inside(root, Path::new("logs"))?;
    #[cfg(windows)]
    let _mutex = win::mutex()?;
    let mut call_result = discover::verify_for_launch_with_options(root, force_v3)?;
    let _lock =
        lock(root, ".launcher-start.lock").context("Another launch or save is in progress")?;
    ensure_idle(root)?;
    if let Ok(restored) = mods::inventory::restore_stashed_proxies(root)
        && !restored.is_empty()
    {
        launcher_log(
            root,
            &format!(
                "Recovered stashed clean-session proxies: {}",
                restored.join(", ")
            ),
        );
    }
    if root.join("settings-backup/pending.json").try_exists()? {
        store::recover_for_play(root)?;
        call_result = discover::verify_for_launch_with_options(root, force_v3)?;
    }

    let title = discover::game(root, &discover::steam_roots(), &discover::xbox_roots())
        .context("Select target executable")?;
    let title_id = discover::title_id(root, Some(&title));

    if call_result.is_v07 {
        let hw = hardware()?;
        // Ensure velo.toml exists (migrating from legacy v0.6 once if needed)
        let (mut config, mut mig) =
            migrate::migrate_if_needed_locked_with_hardware(root, &_lock, Some(&hw))?;
        if let Some(notice) =
            migrate::check_and_quarantine_shader_replace(root, &call_result.version)?
        {
            mig.warnings.push(format!(
                "Quarantined stale shader-replace to {}: {}",
                notice.quarantined_to.display(),
                notice.reason
            ));
        }
        let local_app_data = env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let reconciled = frontier::reconcile_cache_epoch(
            root,
            &mut config,
            frontier::ReleaseShaders::of(&call_result),
            local_app_data.as_deref(),
        );
        if reconciled.changed
            && let Some(edit) = store::preview_velo(root, &config)?
        {
            store::save_locked(root, &[edit])?;
        }
        if let Some(this_profile) = profile {
            let presets = preset_library::discover(root);
            let preset = preset_library::find(&presets, this_profile)
                .with_context(|| format!("Unknown preset {this_profile}"))?;
            preset_library::apply(&mut config, preset);
            // Save updated velo.toml without re-acquiring .launcher-start.lock (we already hold it)
            if let Some(edit) = store::preview_velo(root, &config)? {
                store::save_locked(root, &[edit])?;
            }
        } else if !root.join("velo.toml").is_file() {
            if let Some(edit) = store::preview_velo(root, &config)? {
                store::save_locked(root, &[edit])?;
            }
        }

        let runtime_exes = preflight::runtime_exe_paths(root);
        let _ = preflight::ensure_gpu_preference(&runtime_exes);
        let _ = preflight::ensure_game_bar_registration(&runtime_exes);
        let _ = preflight::run_health_checks(root, &config, &hw, None, title.parent());

        let host =
            frontier::Host::probe(root, config.effective_console() == "series-s", hw.clone());
        let (mut variables, mut warnings) = frontier::v07_env(root, &config, &host)?;
        let mod_inv = mods::inventory::scan(root, &config, host.local.as_deref());
        let clean_launch = config.mods.clean_launch;
        let mods_active = mod_inv.mods_active(clean_launch);
        let auto_backup_saves = !clean_launch
            && config.mods.auto_backup_saves
            && mod_inv.has_trainer_or_mod_active()
            && !saves::has_backup_with_prefix(root, &title_id, "pre-mods-");

        if clean_launch {
            variables.insert("VELO_NO_MODS".into(), "1".into());
            variables.insert("VISE_XINPUT_NO_BOOTSTRAP".into(), "1".into());
            variables.insert("VISE_DISABLE_BOOTSTRAP".into(), "1".into());
        } else if mod_inv.has_reshade
            && mod_inv.vise_active()
            && !variables.contains_key("VISE_MENU_OVERLAY")
        {
            variables.insert("VISE_MENU_OVERLAY".into(), "dx12".into());
        }

        warnings.extend(mig.warnings);
        nvidia::check_v07(root, &config, &hw)?;

        let argv = args_v07(root, &title, &config)?;
        let screen = hw.selected_resolution(&config.display.monitor);
        let slot =
            frontier::LaunchSlot::of(root, &config, local_app_data.as_deref(), reconciled.carry);
        return Ok(LaunchPlan {
            title_id,
            base,
            r: call_result,
            use_v07: true,
            argv,
            vars: variables,
            env: config.overrides.clone(),
            game: config.graphics.game.clone(),
            screen,
            warnings,
            memory: None,
            clean_launch,
            mods_active,
            auto_backup_saves,
            slot,
            _lock,
            #[cfg(windows)]
            _mutex,
        });
    }

    // Legacy v0.6.x compatibility path
    let option = options(root).context("Cannot read options.ini")?;
    let console = if option.get("_console").is_some_and(|value| value == "s")
        || option
            .get("console")
            .is_some_and(|value| value == "series-s")
    {
        "series-s"
    } else {
        &call_result.console
    };
    let argv = if call_result.legacy {
        args(
            &title,
            console,
            &frontier::validated(&legacy::load_for(&call_result.version)?, &option)?,
        )?
    } else {
        args(&title, console, &option)?
    };
    let environment = frontier::env_file(root).context("Cannot read env.ini")?;
    let settings = inside(root, Path::new(&discover::settings_rel(&title_id)))?;
    let game = if settings.try_exists()? {
        Ini::decode(&read(&settings, 4 << 20)?)
            .context("Cannot read settings.ini")?
            .all_values()
    } else {
        Map::new()
    };
    let hw = if call_result.legacy {
        hardware()?
    } else {
        Default::default()
    };
    let monitor_sel = option
        .get("monitor")
        .map(String::as_str)
        .unwrap_or("primary");
    let (mut variables, mut warnings, memory) = if call_result.legacy {
        let load_for_result = legacy::load_for(&call_result.version)?;
        let (preview, _) =
            frontier::preview(root, &load_for_result, &option, &game, &environment, &hw)?;
        ensure!(
            preview.blockers.is_empty(),
            "conflicts {:?}",
            preview.blockers
        );
        let host = frontier::Host::probe(root, console == "series-s", hw.clone());
        let (variables, warnings) =
            frontier::scoped_env(root, &load_for_result, &option, &game, &environment, &host)?;
        nvidia::check(root, &game, &variables, &hw)?;
        let low_ram = frontier::validated(&load_for_result, &option)?
            .get("low_memory")
            .is_some_and(|value| value == "on");
        let memory = Some(frontier::memory_summary(low_ram, &variables));
        (variables, warnings, memory)
    } else {
        let (variables, warnings) = signed_env(root, &call_result, &option, &game, &environment)?;
        (variables, warnings, None)
    };
    if profile.is_some() {
        warnings
            .push("Profiles require v0.7 or newer. Using the installed v0.6 INI settings.".into());
    }
    if call_result.legacy {
        if !environment.contains_key("VELO_MONITOR")
            && let Some(m) = option
                .get("monitor")
                .map(|item| item.trim())
                .filter(|item| {
                    !item.is_empty()
                        && !item.eq_ignore_ascii_case("primary")
                        && !item.eq_ignore_ascii_case("default")
                })
        {
            variables.insert("VELO_MONITOR".into(), m.to_string());
        }
        if !environment.contains_key("VELO_FRAME_RATE") {
            if option
                .get("launcher_pacing")
                .is_some_and(|value| value == "auto")
            {
                let hz = hw
                    .selected_refresh(monitor_sel)
                    .context("Refresh unavailable. Pick a fixed cap.")?;
                let limit = vrr_rate(hz, &game).context("Invalid display rate")?;
                variables.insert("VELO_FRAME_RATE".into(), limit.to_string());
                // Never export competing VELO_FRAME_PACING + VELO_FRAME_RATE together
                variables.remove("VELO_FRAME_PACING");
                variables.remove("VELO_FRAME_PACING_FPS");
            } else if option.contains_key("launcher_pacing")
                && let Some(rate) = game.get("frame_rate").filter(|s| {
                    frontier::custom_rate(s)
                        && !matches!(s.as_str(), "30" | "40" | "60" | "120" | "240")
                })
            {
                variables.insert("VELO_FRAME_RATE".into(), rate.clone());
                variables.remove("VELO_FRAME_PACING");
                variables.remove("VELO_FRAME_PACING_FPS");
            }
        }
    }
    let screen = hw.selected_resolution(monitor_sel);
    let mod_inv = mods::inventory::scan(root, &VeloConfig::default(), None);
    let mods_active = mod_inv.mods_active(false);
    Ok(LaunchPlan {
        title_id,
        base,
        r: call_result,
        use_v07: false,
        argv,
        vars: variables,
        env: environment,
        game,
        screen,
        warnings,
        memory,
        clean_launch: false,
        mods_active,
        auto_backup_saves: false,
        slot: None,
        _lock,
        #[cfg(windows)]
        _mutex,
    })
}

pub fn launcher_log(root: &Path, notice: &str) {
    use std::io::Write;
    let write = || -> Result<()> {
        let inside_result = inside(root, Path::new("logs/launcher.log"))?;
        fs::create_dir_all(inside_result.parent().unwrap())?;
        if inside_result
            .metadata()
            .is_ok_and(|md| md.len() > 256 * 1024)
        {
            let previous = inside(root, Path::new("logs/launcher.log.prev"))?;
            fs::rename(&inside_result, previous)?;
        }
        writeln!(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(inside_result)?,
            "{} {}",
            time::OffsetDateTime::now_utc().unix_timestamp(),
            notice.chars().take(1536).collect::<String>()
        )?;
        Ok(())
    };
    let _ = write();
}

#[cfg(any(windows, test))]
fn isolated_hardware(
    root: &Path,
    command: &mut std::process::Command,
    limit: std::time::Duration,
) -> Result<discover::Hardware> {
    let mut probe = || -> Result<_> {
        let mut child = command.stdout(std::process::Stdio::piped()).spawn()?;
        let status = crate::nv_heap::bounded(&mut child, limit)?;
        ensure!(status.success(), "Hardware probe exited with {status}");
        Ok(serde_json::from_reader(
            child.stdout.take().context("Hardware probe output")?,
        )?)
    };
    probe()
        .context("Hardware probe failed")
        .inspect_err(|e| launcher_log(root, &format!("{e:#}")))
}
fn play_hardware(
    known_facts: Option<&str>,
    cold: impl FnOnce() -> Result<discover::Hardware>,
) -> Result<discover::Hardware> {
    match known_facts {
        Some(json) => Ok(serde_json::from_str(json)?),
        None => cold(),
    }
}
#[test]
fn hardware_pass_through() -> Result<()> {
    let hardware = discover::Hardware {
        refresh: Some(144),
        ram_mib: 32563,
        gpu: Some("Test GPU".into()),
        ..Default::default()
    };
    let string = serde_json::to_string(&hardware)?;
    let actual = play_hardware(Some(&string), || panic!("unexpected probe"))?;
    assert_eq!(serde_json::to_string(&actual)?, string);
    assert_eq!(
        frontier::Host::probe(tempfile::tempdir()?.path(), false, actual).ram,
        32563
    );
    assert!(play_hardware(Some("invalid"), || panic!()).is_err());
    Ok(())
}
#[test]
fn hardware_timeout() -> Result<()> {
    if env::var_os("VELO_PROBE_SLEEP").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(5));
        return Ok(());
    }
    let folder = tempfile::tempdir()?;
    let mut command = std::process::Command::new(env::current_exe()?);
    command
        .args(["--exact", "launch::hardware_timeout"])
        .env("VELO_PROBE_SLEEP", "1");
    let current_time = std::time::Instant::now();
    let error = play_hardware(None, || {
        isolated_hardware(
            folder.path(),
            &mut command,
            std::time::Duration::from_millis(100),
        )
    })
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        ErrorKind::TimedOut
    );
    assert!(current_time.elapsed().as_secs() < 3);
    assert!(
        fs::read_to_string(folder.path().join("logs/launcher.log"))?
            .contains("Hardware probe failed")
    );
    Ok(())
}
fn seed_settings(
    root: &Path,
    title_id: &str,
    marker: &str,
    game: &Map<String>,
    variables: &Map<String>,
    screen: Option<&str>,
) -> Result<()> {
    let legacy = legacy::load_for(marker)?;
    let options = frontier::validated(&legacy, &options(root)?)?;
    let rate = match options["frame_rate"].as_str() {
        "menu" => legacy.preset.set["frame_rate"]
            .as_str()
            .context("missing frame rate")?,
        rate => rate,
    };
    let seeds = frontier::game_seeds(&options["resolution"], screen, game, variables);
    if seeds.is_empty()
        && game
            .get("frame_rate")
            .is_some_and(|this_value| !this_value.eq_ignore_ascii_case("default"))
    {
        return Ok(());
    }
    let file_path = discover::settings_rel(title_id);
    let settings = inside(root, Path::new(&file_path))?;
    let parent = settings.parent().context("Missing settings directory")?;
    fs::create_dir_all(parent)?;
    let _settings_lock = lock(parent, "settings.ini.lock").context("Game settings are in use")?;
    let edit = store::preview(root, &file_path, |ini| {
        ensure!(ini.all_values() == *game, "Settings changed before launch");
        for (lookup_key, value) in &seeds {
            ini.set_game(lookup_key, value)?;
        }
        if let Some(current) = game.get("frame_rate")
            && (!current.eq_ignore_ascii_case("default")
                || options["frame_rate"] != "menu"
                || game.iter().any(|(key, value)| {
                    !matches!(key.as_str(), "borderless" | "language" | "vehicle_camera")
                        && !value.is_empty()
                        && !value.eq_ignore_ascii_case("default")
                })
                || ini.text().lines().any(|text_line| {
                    text_line
                        .trim_start()
                        .strip_prefix(';')
                        .is_some_and(|this_value| {
                            this_value.trim_start().starts_with("frontier-profile:")
                        })
                })
                || root
                    .join(discover::profile_applied_rel(title_id))
                    .try_exists()?
                || [
                    "resolution",
                    "stream_budget",
                    "kept_textures",
                    "ui_half",
                    "rt_experimental",
                    "rr_rt_blend",
                    "stream_pool_12g",
                ]
                .iter()
                .any(|lookup_key| options[*lookup_key] != legacy.plan.options[*lookup_key][0]))
        {
            return Ok(());
        }
        ini.set_game("frame_rate", rate)
    })?;
    if let Some(edit) = edit {
        store::save_locked(root, &[edit])?;
    }
    Ok(())
}

#[test]
fn v06_plain_launch_rate_preserves_customizations() -> Result<()> {
    for (earlier, option, expected) in [
        ("", "menu", "unlimited"),
        ("frame_rate = default\nborderless = on", "menu", "unlimited"),
        (
            "frame_rate = default\nupscaler_mode = native",
            "menu",
            "default",
        ),
        ("frame_rate = 60 # keep", "menu", "60"),
        ("", "120", "120"),
        ("", "unlimited", "unlimited"),
    ] {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let file_path = root.join("data/1234ABCD/settings.ini");
        fs::write(root.join("options.ini"), format!("frame_rate = {option}"))?;
        if !earlier.is_empty() {
            fs::create_dir_all(file_path.parent().unwrap())?;
            fs::write(&file_path, earlier)?;
        }
        seed_settings(
            root,
            "1234ABCD",
            legacy::V06,
            &Ini::decode(earlier.as_bytes())?.all_values(),
            &Map::new(),
            None,
        )?;
        assert_eq!(
            Ini::decode(&fs::read(&file_path)?)?.all_values()["frame_rate"],
            expected
        );
    }
    Ok(())
}

fn claim_cache_slot(
    root: &Path,
    slot: Option<frontier::LaunchSlot>,
) -> Result<Option<frontier::LaunchClaim>> {
    let Some(slot) = slot else {
        return Ok(None);
    };
    let claim = slot
        .claim()
        .context("The shader cache is busy in another launcher. Close it and press Play again")?;
    if let Err(error) = &claim.carried {
        launcher_log(root, &format!("Pipeline catalog not carried: {error:#}"));
    }
    Ok(Some(claim))
}

#[cfg(not(windows))]
#[test]
fn a_failed_preflight_leaves_the_catalog_carry_for_the_retry() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    fs::create_dir(root.join("bin"))?;
    fs::write(root.join("bin/velo.exe"), b"engine")?;
    fs::write(root.join("title.exe"), b"title")?;
    let ship = |epoch: &str, digest: &str| {
        fs::write(
            root.join("bin/version.json"),
            format!(r#"{{"version":"v0.7.0","cache_epoch":"{epoch}","shader_hash":"{digest}"}}"#),
        )
    };
    let radeon = discover::Hardware {
        vendor: Some(0x1002),
        ..Default::default()
    };
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let cache = |root: &Path| -> Result<PathBuf> {
        Ok(frontier::resolved_cache_dir(
            root,
            &store::load_velo(root)?,
            local.as_deref(),
        ))
    };

    ship("v070-a", "aa")?;
    drop(prepare(root, None, true, || Ok(radeon.clone()))?);
    let previous = cache(root)?;
    fs::create_dir_all(previous.join("pipelines"))?;
    for (name, list) in [
        ("created-pipelines.bin", &b"pipeline list"[..]),
        ("created-shaders.bin", b"shader list"),
    ] {
        fs::write(previous.join("pipelines").join(name), list)?;
    }

    ship("v070-b", "bb")?;
    let geforce = discover::Hardware {
        vendor: Some(0x10de),
        gpu: Some("NVIDIA GeForce RTX 4070".into()),
        ..Default::default()
    };
    let rejected = prepare(root, None, true, || Ok(geforce)).err();
    assert!(
        format!(
            "{:#}",
            rejected.context("preflight passed without the DLSS library")?
        )
        .contains("nvngx_dlss.dll")
    );
    let renewed = cache(root)?;
    assert_ne!(
        renewed, previous,
        "the failed preflight did not record the new slot"
    );
    assert!(!renewed.join("pipelines").exists());

    let mut chosen_plan = prepare(root, None, true, || Ok(radeon))?;
    let frontier::LaunchClaim { carried, .. } =
        chosen_plan.slot.take().context("managed slot")?.claim()?;
    carried?;
    assert_eq!(
        fs::read(renewed.join("pipelines/created-pipelines.bin"))?,
        b"pipeline list"
    );
    assert_eq!(
        fs::read(renewed.join("pipelines/created-shaders.bin"))?,
        b"shader list"
    );
    drop(chosen_plan);

    let mut chosen_plan = prepare(root, None, true, || {
        Ok(discover::Hardware {
            vendor: Some(0x1002),
            ..Default::default()
        })
    })?;
    let frontier::LaunchClaim { carried, .. } =
        chosen_plan.slot.take().context("managed slot")?.claim()?;
    carried?;
    assert_eq!(fs::read_dir(renewed.join("pipelines"))?.count(), 2);
    Ok(())
}

pub fn play(root: &Path, known_facts: Option<&str>) -> Result<i32> {
    play_with_options(root, known_facts, None, false)
}

pub fn play_with_options(
    root: &Path,
    known_facts: Option<&str>,
    profile: Option<&str>,
    force_v3: bool,
) -> Result<i32> {
    let chosen_plan = prepare(root, profile, force_v3, || {
        play_hardware(known_facts, || {
            #[cfg(windows)]
            return isolated_hardware(
                root,
                std::process::Command::new(env::current_exe()?).arg("--hardware-json"),
                std::time::Duration::from_secs(5),
            );
            #[cfg(not(windows))]
            Ok(discover::hardware())
        })
    })?;
    let LaunchPlan {
        title_id,
        base,
        r,
        use_v07,
        argv,
        vars: variables,
        env: environment,
        game,
        screen,
        warnings,
        memory,
        clean_launch,
        mods_active,
        auto_backup_saves,
        slot,
        _lock,
        #[cfg(windows)]
        _mutex,
    } = chosen_plan;
    let root = base.as_path();
    let _slot = claim_cache_slot(root, slot)?;
    if !use_v07 && r.legacy {
        seed_settings(
            root,
            &title_id,
            &r.version,
            &game,
            &variables,
            screen.as_deref(),
        )?;
    }

    // Trigger non-blocking pre-mod save backup once before the first modded launch when saves exist
    let backup_job = if auto_backup_saves {
        let root_background = base.clone();
        let thread_id_background = title_id.clone();
        Builder::new()
            .spawn(move || {
                if let Err(error) = saves::backup_saves_with_prefix(
                    &root_background,
                    &thread_id_background,
                    "pre-mods-",
                ) {
                    launcher_log(
                        &root_background,
                        &format!("Pre-mod save backup skipped: {error:#}"),
                    );
                }
            })
            .ok()
    } else {
        None
    };

    // Crash-safe Clean Launch proxy stash with unconditional Drop restoration
    struct CleanStashGuard {
        root: PathBuf,
        active: bool,
    }
    impl Drop for CleanStashGuard {
        fn drop(&mut self) {
            if self.active
                && let Err(error) = mods::inventory::restore_stashed_proxies(&self.root)
            {
                launcher_log(
                    &self.root,
                    &format!("Failed to restore clean-session proxies: {error:#}"),
                );
            }
        }
    }
    let _stash_guard = if clean_launch {
        let moved = mods::inventory::stash_proxies_for_clean_launch(root)?;
        CleanStashGuard {
            root: base.clone(),
            active: !moved.is_empty(),
        }
    } else {
        CleanStashGuard {
            root: base.clone(),
            active: false,
        }
    };

    let files = logs(root)?;
    // Remove stale progress JSON before launch so Launching UI starts clean
    let progress_file = root.join("logs/prewarm-progress.json");
    if progress_file.is_file() {
        let _ = fs::remove_file(&progress_file);
    }
    let rate = environment
        .get("VELO_FRAME_RATE")
        .or_else(|| game.get("frame_rate"));
    let custom = rate.filter(|this_rate| {
        frontier::custom_rate(this_rate)
            && r.catalog
                .get("frame_rate")
                .is_ok_and(|value| !value.domain.accepts(&Value::String((*this_rate).clone())))
    });
    let mut session = serde_json::json!({
        "warnings": warnings,
        "custom_frame_rate": custom,
        "cpu_variant": r.cpu_variant,
        "launch_id": nonce(),
        "image": r.exe.file_name().unwrap().to_string_lossy(),
        "build": r.version,
        "sha256": r.hash,
        "custom_binary_bypass": r.custom_binary_bypass,
        "start": time::OffsetDateTime::now_utc().unix_timestamp(),
        "pending": true,
        "mods_active": mods_active,
        "clean_launch": clean_launch
    });
    atomic(&root.join("logs/session.json"), &canonical(&session)?)?;
    if let Some(memory) = &memory {
        launcher_log(root, memory);
    }
    let mut child = match spawn(root, &r.exe, &argv, &variables, &environment, files) {
        Ok(child) => child,
        Err(error) => {
            session["pending"] = false.into();
            session["spawn_failed"] = true.into();
            let _ = atomic(&root.join("logs/session.json"), &canonical(&session)?);
            if let Some(task) = backup_job {
                let _ = task.join();
            }
            return Err(error);
        }
    };
    drop(variables);
    drop(r);
    drop(argv);
    drop(environment);
    drop(game);
    let code = child.wait()?;
    drop(_stash_guard);
    if let Some(task) = backup_job {
        let _ = task.join();
    }
    session["pending"] = false.into();
    session["exit_code"] = code.into();
    if let Err(error) = atomic(&root.join("logs/session.json"), &canonical(&session)?) {
        eprintln!("session receipt: {error}")
    }
    Ok(code)
}
#[cfg(not(windows))]
struct Child(std::process::Child);
#[cfg(not(windows))]
impl Child {
    fn wait(&mut self) -> Result<i32> {
        use std::os::unix::process::ExitStatusExt;
        let status = self.0.wait()?;
        Ok(status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
    }
}
#[cfg(not(windows))]
fn spawn(
    root: &Path,
    executable: &Path,
    arguments: &[String],
    environment: &Map<String>,
    overrides: &Map<String>,
    files: (fs::File, fs::File),
) -> Result<Child> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(executable);
    for (k, _) in env::vars_os() {
        let upper = k.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("VELO_")
            || upper == "VISE_XINPUT_NO_BOOTSTRAP"
            || upper == "VISE_DISABLE_BOOTSTRAP"
        {
            command.env_remove(k);
        }
    }
    for (k, v) in overrides {
        if v.is_empty() {
            let upper = k.trim().to_ascii_uppercase();
            command.env_remove(k);
            command.env_remove(upper);
        }
    }
    Ok(Child(
        command
            .args(arguments)
            .current_dir(root)
            .envs(environment)
            .stdin(Stdio::null())
            .stdout(files.0)
            .stderr(files.1)
            .spawn()?,
    ))
}
#[cfg(windows)]
use win::spawn;
#[cfg(windows)]
mod win {
    use super::*;
    use std::collections::BTreeMap;
    use std::env;
    use std::iter;
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows::{
        Win32::{Foundation::*, System::Threading::*},
        core::{HSTRING, PWSTR, w},
    };
    pub fn mutex() -> Result<OwnedHandle> {
        unsafe {
            let m = CreateMutexW(None, false, w!("Local\\velo-start"))?;
            let latest = GetLastError();
            let lock_guard = OwnedHandle::from_raw_handle(m.0);
            ensure!(latest != ERROR_ALREADY_EXISTS, "another launch in progress");
            Ok(lock_guard)
        }
    }
    struct List(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for List {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) }
        }
    }
    pub struct Child {
        process: OwnedHandle,
        _job: OwnedHandle,
    }
    impl Child {
        pub fn wait(&mut self) -> Result<i32> {
            unsafe {
                let process = HANDLE(self.process.as_raw_handle());
                // Discard cold setup pages once before the kernel wait.
                use windows::Win32::System::Memory::*;
                let me = GetCurrentProcess();
                let (mut minimum, mut maximum, mut flag_bits) = (0, 0, 0);
                let bounded =
                    GetProcessWorkingSetSizeEx(me, &mut minimum, &mut maximum, &mut flag_bits)
                        .as_bool()
                        && SetProcessWorkingSetSizeEx(
                            me,
                            64 << 10,
                            2 << 20,
                            QUOTA_LIMITS_HARDWS_MAX_ENABLE,
                        )
                        .is_ok();
                let _ = SetProcessWorkingSetSize(me, usize::MAX, usize::MAX);
                let wait = WaitForSingleObject(process, INFINITE);
                if bounded {
                    let restore = if flag_bits & QUOTA_LIMITS_HARDWS_MAX_ENABLE.0 != 0 {
                        QUOTA_LIMITS_HARDWS_MAX_ENABLE
                    } else {
                        QUOTA_LIMITS_HARDWS_MAX_DISABLE
                    };
                    let _ = SetProcessWorkingSetSizeEx(me, minimum, maximum, restore);
                }
                ensure!(wait == WAIT_OBJECT_0, "wait for game");
                let mut code = 0;
                GetExitCodeProcess(process, &mut code)?;
                Ok(code as i32)
            }
        }
    }
    pub fn spawn(
        root: &Path,
        executable: &Path,
        arguments: &[String],
        variables: &Map<String>,
        overrides: &Map<String>,
        files: (fs::File, fs::File),
    ) -> Result<Child> {
        let mut environment = BTreeMap::new();
        for (k, v) in env::vars_os() {
            let ascii_uppercase = k.to_string_lossy().to_ascii_uppercase();
            if !ascii_uppercase.starts_with("VELO_")
                && ascii_uppercase != "VISE_XINPUT_NO_BOOTSTRAP"
                && ascii_uppercase != "VISE_DISABLE_BOOTSTRAP"
            {
                environment.insert(ascii_uppercase, v);
            }
        }
        for (k, v) in overrides {
            if v.is_empty() {
                environment.remove(&k.trim().to_ascii_uppercase());
            }
        }
        for (k, v) in variables {
            environment.insert(k.clone(), v.into());
        }
        let mut block = vec![];
        for (k, v) in environment {
            block.extend(k.encode_utf16());
            block.push(61);
            block.extend(v.encode_wide());
            block.push(0)
        }
        block.push(0);
        let mut text_line = vec![];
        for argument in iter::once(executable.to_str().context("exe")?)
            .chain(arguments.iter().map(String::as_str))
        {
            ensure!(!argument.contains(['"', '\0']) && !argument.ends_with('\\'));
            if !text_line.is_empty() {
                text_line.push(32)
            }
            text_line.push(34);
            text_line.extend(argument.encode_utf16());
            text_line.push(34)
        }
        text_line.push(0);
        let input = fs::File::open("NUL")?;
        let handles = [&input, &files.0, &files.1].map(|item| HANDLE(item.as_raw_handle()));
        unsafe {
            for raw_handle in handles {
                SetHandleInformation(raw_handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?
            }
            let mut raw_bytes = 0;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut raw_bytes);
            ensure!(raw_bytes > 0);
            let mut storage = vec![0usize; raw_bytes.div_ceil(size_of::<usize>())];
            let pointer = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(pointer), 1, None, &mut raw_bytes)?;
            let list = List(pointer);
            UpdateProcThreadAttribute(
                list.0,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                size_of_val(&handles),
                None,
                None,
            )?;
            let mut startupinfoexw = STARTUPINFOEXW::default();
            startupinfoexw.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startupinfoexw.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startupinfoexw.StartupInfo.hStdInput = handles[0];
            startupinfoexw.StartupInfo.hStdOutput = handles[1];
            startupinfoexw.StartupInfo.hStdError = handles[2];
            startupinfoexw.lpAttributeList = list.0;
            let mut process_information = PROCESS_INFORMATION::default();
            use windows::Win32::System::JobObjects::*;
            let task = OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                HANDLE(task.as_raw_handle()),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            )?;
            CreateProcessW(
                &HSTRING::from(executable),
                Some(PWSTR(text_line.as_mut_ptr())),
                None,
                None,
                true,
                CREATE_SUSPENDED
                    | CREATE_NO_WINDOW
                    | CREATE_UNICODE_ENVIRONMENT
                    | EXTENDED_STARTUPINFO_PRESENT,
                Some(block.as_ptr().cast()),
                &HSTRING::from(root),
                &startupinfoexw.StartupInfo,
                &mut process_information,
            )?;
            let _thread = OwnedHandle::from_raw_handle(process_information.hThread.0);
            let process = OwnedHandle::from_raw_handle(process_information.hProcess.0);
            if let Err(error) =
                AssignProcessToJobObject(HANDLE(task.as_raw_handle()), process_information.hProcess)
            {
                let _ = TerminateProcess(process_information.hProcess, 1);
                return Err(error.into());
            }
            ensure!(ResumeThread(process_information.hThread) != u32::MAX);
            Ok(Child {
                process,
                _job: task,
            })
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_mapping() {
        let load_result = legacy::load().unwrap();
        for setting in load_result.catalog.settings {
            if let velo_settings::Domain::Enum { values } = setting.domain {
                for value in values {
                    let w = wire(&setting.key, &value);
                    match (setting.key.as_str(), value.as_str()) {
                        ("streamline", "on") => assert_eq!(w, "streamline"),
                        ("streamline", "off") => assert!(w.is_empty()),
                        (_, "on" | "off") if setting.codec == "one_zero" => {
                            assert!(w == "1" || w == "0")
                        }
                        _ => assert_eq!(w, value),
                    }
                }
            }
        }
    }
    #[test]
    fn argv_and_v07_args() {
        let root = std::env::current_dir().unwrap();
        let arguments_result = args(
            &root.join("My Title.exe"),
            "series-s",
            &Map::from([("stream_budget".into(), "123".into())]),
        )
        .unwrap();
        assert_eq!(
            &arguments_result[2..],
            [
                "--execute",
                "--console",
                "series-s",
                "--stream-budget",
                "123",
                "--"
            ]
        );
        let mut config = VeloConfig::default();
        config.meta.console = "series-x".into();
        config.graphics.card_budget = 512;
        let v07 = args_v07(&root, &root.join("Title.exe"), &config).unwrap();
        assert_eq!(v07[0], "run");
        assert_eq!(v07[2], "--execute");
        assert_eq!(v07[5], "--config");
        assert!(v07[6].ends_with("velo.toml"));
        assert_eq!(v07[7], "--progress-file");
        assert!(v07[8].ends_with("prewarm-progress.json"));
        assert_eq!(&v07[9..], ["--card-budget", "512", "--"]);
    }
    #[test]
    fn parked_child() {
        if std::env::var_os("VELO_TEST_CHILD").is_some() {
            assert_eq!(std::env::var("VELO_FRAME_RATE").unwrap(), "60");
            println!("child log");
            std::thread::sleep(std::time::Duration::from_millis(150));
            std::process::exit(37);
        }
        let tempdir_result = tempfile::tempdir().unwrap();
        let root = tempdir_result.path();
        let mut child = spawn(
            root,
            &std::env::current_exe().unwrap(),
            &[
                "--exact".into(),
                "launch::tests::parked_child".into(),
                "--nocapture".into(),
            ],
            &Map::from([
                ("VELO_TEST_CHILD".into(), "yes".into()),
                ("VELO_FRAME_RATE".into(), "60".into()),
            ]),
            &Map::new(),
            logs(root).unwrap(),
        )
        .unwrap();
        assert_eq!(child.wait().unwrap(), 37);
        assert!(
            fs::read_to_string(root.join("logs/play.log"))
                .unwrap()
                .contains("child log")
        )
    }
}

pub fn log_failure(root: &Path, notice: &str) -> Result<()> {
    let inside_result = inside(root, Path::new("logs/play.log.err"))?;
    fs::create_dir_all(inside_result.parent().unwrap())?;
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(inside_result)?,
        "{notice}"
    )?;
    Ok(())
}
#[test]
fn append_failure() {
    let folder = tempfile::tempdir().unwrap();
    for item in ["one", "two"] {
        log_failure(folder.path(), item).unwrap()
    }
    assert_eq!(
        fs::read_to_string(folder.path().join("logs/play.log.err")).unwrap(),
        "one\ntwo\n"
    )
}

#[cfg(windows)]
#[test]
fn deny_write() {
    let tempdir_result = tempfile::tempdir().unwrap();
    let file_path = tempdir_result.path().join("image.exe");
    fs::write(&file_path, b"image").unwrap();
    let raw_handle = pinned(&file_path, &digest(b"image")).unwrap();
    assert!(fs::write(&file_path, b"replacement").is_err());
    drop(raw_handle);
    fs::write(file_path, b"replacement").unwrap()
}

#[test]
fn v06_rr_launch_seed_and_override_precedence() -> Result<()> {
    for (chosen_mode, expected) in [
        ("default", Some("default")),
        ("", None),
        ("quality", Some("quality")),
        ("performance", Some("performance")),
    ] {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let file_path = root.join("data/1234ABCD/settings.ini");
        fs::create_dir_all(file_path.parent().unwrap())?;
        let mut game = Map::from([
            ("upscaler".into(), "dlss-rr".into()),
            ("frame_rate".into(), "60".into()),
        ]);
        if !chosen_mode.is_empty() {
            game.insert("rr_mode".into(), chosen_mode.to_string());
        }
        fs::write(
            &file_path,
            game.iter()
                .map(|(k, v)| format!("{k}={v}\n"))
                .collect::<String>(),
        )?;
        seed_settings(root, "1234ABCD", legacy::V06, &game, &Map::new(), None)?;
        let stored = Ini::decode(&fs::read(file_path)?)?.all_values();
        assert_eq!(stored.get("rr_mode").map(String::as_str), expected);
        assert_eq!(stored["frame_rate"], "60");
        let load_result = legacy::load()?;
        let lookup_key = "VELO_DLSS_RR_SCALE";
        for requested in [None, Some(""), Some("native")] {
            let overrides = requested
                .into_iter()
                .map(|this_requested| (lookup_key.into(), this_requested.into()))
                .collect::<Map<String>>();
            let (output, _) = frontier::scoped_env(
                root,
                &load_result,
                &load_result.plan.shipped,
                &game,
                &overrides,
                &Default::default(),
            )?;
            let want = match requested {
                Some("") => None,
                Some(this_requested) => Some(this_requested),
                None => None,
            };
            assert_eq!(output.get(lookup_key).map(String::as_str), want);
        }
    }
    Ok(())
}

#[test]
fn f10_seeds_under_settings_lock_and_preserves_explicit_modes() -> Result<()> {
    let marker = "v0.6.0";
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let folder = root.join("data/1234ABCD");
    fs::create_dir_all(&folder)?;
    let file_path = folder.join("settings.ini");
    fs::write(root.join("options.ini"), "resolution=monitor")?;
    fs::write(
        &file_path,
        "[picture]\nresolution=default\nupscaler=fsr\nrr_mode=default\nframe_rate=60\n",
    )?;
    let read_game =
        || -> Result<Map<String>> { Ok(Ini::decode(&fs::read(&file_path)?)?.all_values()) };
    let game = read_game()?;
    let variables = Map::from([("VELO_UPSCALER".into(), "dlss-rr".into())]);
    let retained = lock(&folder, "settings.ini.lock")?;
    assert!(
        seed_settings(
            root,
            "1234ABCD",
            marker,
            &game,
            &variables,
            Some("1920x1080")
        )
        .is_err()
    );
    assert_eq!(read_game()?, game);
    #[cfg(unix)]
    retained.unlock()?;
    drop(retained);
    seed_settings(
        root,
        "1234ABCD",
        marker,
        &game,
        &variables,
        Some("1920x1080"),
    )?;
    let stored = read_game()?;
    assert_eq!(stored["resolution"], "1920x1080");
    assert_eq!(stored["rr_mode"], "default");
    assert_eq!(stored["frame_rate"], "60");
    seed_settings(
        root,
        "1234ABCD",
        marker,
        &stored,
        &variables,
        Some("2560x1440"),
    )?;
    assert_eq!(read_game()?, stored);
    Ok(())
}

#[test]
fn stale_marker_does_not_block_play_save_or_update() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    fs::create_dir(root.join("bin"))?;
    fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;
    fs::write(root.join("bin/velo.exe"), b"engine")?;
    fs::write(root.join("title.exe"), b"title")?;

    let marker = lock_path(&root.join("velo.toml"));
    let non_game_owner = format!("pid = {}\nstarted_unix = 0\n", std::process::id());
    for stale in [
        b"pid = 4294967295\nstarted_unix = 1\n".as_slice(),
        non_game_owner.as_bytes(),
        b"\xffcorrupt",
        b"",
    ] {
        fs::write(&marker, stale)?;
        ensure_idle(root)?;
        assert!(!marker.exists());

        fs::write(&marker, stale)?;
        let hardware = discover::Hardware {
            vendor: Some(0x1002),
            ..Default::default()
        };
        let chosen_plan = prepare(root, None, true, || Ok(hardware))?;
        assert!(!marker.exists());
        drop(chosen_plan);

        fs::write(&marker, stale)?;
        let mut config = store::load_velo(root)?;
        config.ui.reduce_motion = !config.ui.reduce_motion;
        let edit = store::preview_velo(root, &config)?.context("settings edit")?;
        assert!(store::save(root, &[edit])?.is_some());
        assert!(!marker.exists());
        assert_eq!(
            store::load_velo(root)?.ui.reduce_motion,
            config.ui.reduce_motion
        );

        fs::write(&marker, stale)?;
        updater::ensure_idle_for_update(root)?;
        assert!(!marker.exists());
    }
    Ok(())
}

#[test]
fn lock_start_time_accepts_startup_delay_and_rejects_pid_reuse() {
    assert!(marker_start_matches(1_700_000_000, 0));
    assert!(marker_start_matches(1_700_000_000, 1_700_000_300));
    assert!(marker_start_matches(1_700_000_001, 1_700_000_000));
    assert!(!marker_start_matches(1_700_000_002, 1_700_000_000));
}

#[test]
fn clean_launch_and_reshade_vise_env_plumbing() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    fs::create_dir_all(root.join("bin"))?;
    fs::create_dir_all(root.join("data/1234ABCD/saves/0009000000000001"))?;
    fs::write(
        root.join("data/1234ABCD/saves/0009000000000001/slot0.sav"),
        b"save-bytes",
    )?;
    fs::write(root.join("bin/version.json"), r#"{"version":"v0.7.0"}"#)?;
    fs::write(root.join("bin/velo.exe"), b"engine")?;
    fs::write(root.join("title.exe"), b"title")?;

    // Install VISE + ReShade dxgi.dll
    let zip = mods::vise::build_synthetic_vise_zip("0.8.0", false);
    let mut config = VeloConfig::default();
    config.meta.setup_done = true;
    mods::vise::install_vise_from_zip_bytes(root, &zip, None, &config)?;
    fs::write(root.join("bin/dxgi.dll"), mods::pe::synthetic_reshade_dll())?;
    store::save_velo(root, &config, "init")?;

    // Modded launch: VISE_MENU_OVERLAY=dx12 set, mods_active=true, auto_backup_saves=true
    let chosen_plan = prepare(root, None, true, || {
        Ok(discover::Hardware {
            vendor: Some(0x1002),
            ..Default::default()
        })
    })?;
    assert!(!chosen_plan.clean_launch);
    assert!(chosen_plan.mods_active);
    assert!(chosen_plan.auto_backup_saves);
    assert_eq!(
        chosen_plan
            .vars
            .get("VISE_MENU_OVERLAY")
            .map(String::as_str),
        Some("dx12")
    );
    assert!(!chosen_plan.vars.contains_key("VELO_NO_MODS"));
    assert!(!chosen_plan.vars.contains_key("VISE_XINPUT_NO_BOOTSTRAP"));
    drop(chosen_plan);

    // Clean Launch enabled: injects VELO_NO_MODS + VISE_* bypasses, mods_active=false
    config.mods.clean_launch = true;
    store::save_velo(root, &config, "clean")?;
    let clean_plan = prepare(root, None, true, || {
        Ok(discover::Hardware {
            vendor: Some(0x1002),
            ..Default::default()
        })
    })?;
    assert!(clean_plan.clean_launch);
    assert!(!clean_plan.mods_active);
    assert!(!clean_plan.auto_backup_saves);
    assert_eq!(
        clean_plan.vars.get("VELO_NO_MODS").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        clean_plan
            .vars
            .get("VISE_XINPUT_NO_BOOTSTRAP")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        clean_plan
            .vars
            .get("VISE_DISABLE_BOOTSTRAP")
            .map(String::as_str),
        Some("1")
    );
    assert!(!clean_plan.vars.contains_key("VISE_MENU_OVERLAY"));
    Ok(())
}
