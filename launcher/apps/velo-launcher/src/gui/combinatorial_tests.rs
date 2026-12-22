use super::*;
use velo_settings_core::{
    pipeline::{FeatureStatus, FgBackend},
    registry::{self, RAW_BLOCK_REGISTRY, REGISTRY, SettingId},
    toml::VeloValue,
};

fn installation(root: &Path) -> Result<()> {
    fs::create_dir_all(root.join("bin"))?;
    fs::write(root.join("bin/version.json"), br#"{"version":"v0.7.0"}"#)?;
    fs::write(root.join("bin/velo.exe"), b"non-executable fixture")?;
    fs::write(root.join("title.exe"), [])?;
    for name in discover::GAME_FILES {
        fs::write(root.join(name), [])?;
    }
    Ok(())
}

fn open(root: &Path) -> Result<AppState> {
    let app = AppState::open(root, root.join("art"), true)?;
    ensure!(app.writable(), "{:?}", app.banner);
    Ok(app)
}

#[test]
fn fluxer_quoted_paths_and_semicolon_comments_in_env_and_velo_toml() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    installation(root)?;
    fs::write(
        root.join("env.ini"),
        r#"VELO_CACHE_DIR = "E:\My Cache" ; user comment"#,
    )?;
    let open_result = open(root)?;
    let migrated = saved(&open_result)?;
    assert_eq!(migrated.meta.cache_dir, r"E:\My Cache");
    assert!(!migrated.overrides.contains_key("VELO_CACHE_DIR"));
    fs::write(
        root.join("velo.toml"),
        "[meta]\ncache_dir = \"E:\\My Cache\" ; comment\n",
    )?;
    assert_eq!(open(root)?.cfg.meta.cache_dir, r"E:\My Cache");
    Ok(())
}

#[test]
fn fluxer_dirty_v053_v060_folder_migration_preserves_saves_and_quarantines_shaders() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    installation(root)?;
    let stale_options = [
        ("_console", "x"),
        ("launcher_pacing", "manual"),
        ("dynamic_depth_bias", "on"),
        ("dlc_ultimate_edition", "on"),
        ("launcher_language", "en"),
        ("nv_vsync", "1"),
        ("vibrance", "0.5"),
        ("dark_edges", "off"),
        ("lumasharpen", "on"),
    ];
    let mut options = String::from("[launcher]\nlauncher_setup = 1\n");
    for (lookup_key, value) in stale_options {
        options.push_str(&format!("{lookup_key} = {value}\n"));
    }
    fs::write(root.join("options.ini"), &options)?;
    let payload = root.join("data/7952987A");
    let saves = payload.join("saves");
    fs::create_dir_all(&saves)?;
    let save_files: [(&str, &[u8]); 2] = [
        ("slot0.sav", b"\x00\xffslot0\r\n"),
        ("slot1.sav", b"\x01slot1\x00"),
    ];
    for (file, raw_bytes) in save_files {
        fs::write(saves.join(file), raw_bytes)?;
    }
    fs::write(
        payload.join("settings.ini"),
        "[picture]\ntree_tessellation_enabled = on\n",
    )?;
    let shaders = root.join("bin/shader-replace");
    fs::create_dir(&shaders)?;
    fs::write(shaders.join("old.dxil"), b"stale shader override")?;

    let mut open_result = open(root)?;
    let summary = open_result.migration.as_ref().context("migration notice")?;
    assert!(summary.migrated && summary.tree_tess_carryover);
    assert_eq!(summary.dropped_dead_keys, 6); // Launcher pacing -> display.frame_pacing; dark_edges -> graphics.vignette.
    assert!(open_result.cfg.addons.ultimate_edition && !open_result.cfg.addons.vice_city_pack);
    let archive = summary.archived_dir.as_ref().context("legacy archive")?;
    assert_eq!(fs::read_to_string(archive.join("options.ini"))?, options);
    assert!(!root.join("options.ini").exists());
    let contents = fs::read_to_string(root.join("velo.toml"))?;
    for (lookup_key, _) in stale_options {
        assert!(
            !contents
                .lines()
                .any(|text_line| text_line.starts_with(&format!("{lookup_key} ="))),
            "{lookup_key} carried over"
        );
    }
    assert_eq!(open_result.cfg.display.frame_pacing, "manual");
    assert!(!open_result.cfg.graphics.vignette);
    assert!(open_result.cfg.graphics.tree_tessellation_enabled);

    let quarantine = open_result
        .quarantine
        .as_ref()
        .context("shader quarantine notice")?
        .quarantined_to
        .clone();
    assert!(!shaders.exists());
    assert_eq!(
        fs::read(quarantine.join("old.dxil"))?,
        b"stale shader override"
    );
    assert_eq!(open_result.page, Page::Home);
    frame(&mut open_result)?;
    click(&mut open_result, TREE_FIX)?;
    assert!(!saved(&open_result)?.graphics.tree_tessellation_enabled);
    assert!(!open_result.banners().iter().any(|item| {
        item.buttons
            .iter()
            .any(|&(identifier, _)| identifier == TREE_FIX)
    }));
    frame(&mut open_result)?;
    click(&mut open_result, QUAR_RESTORE)?;
    assert!(!quarantine.exists() && open_result.quarantine.is_none());
    assert_eq!(
        fs::read(shaders.join("old.dxil"))?,
        b"stale shader override"
    );
    for (file, raw_bytes) in save_files {
        assert_eq!(fs::read(saves.join(file))?, raw_bytes);
    }
    Ok(())
}

#[test]
fn all_registry_rows_keep_their_canonical_locations_defaults_and_domains() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut app_result = app(folder.path())?;
    let default = VeloDoc::new();
    assert!(ROW + ROWS.len() as u32 <= TITLE);
    assert_eq!(ROWS.len(), REGISTRY.len() + RAW_BLOCK_REGISTRY.len());
    for def in REGISTRY {
        let table_row = ROWS.iter().enumerate().find(|(_, row)| {
            matches!(row.source, SearchHit::Setting(candidate) if candidate.id == def.id)
        });
        let (i, table_row) = table_row.with_context(|| format!("{} missing", def.key))?;
        assert_eq!(table_row.location(), (def.section, def.key));
        assert_eq!(table_row.value(&default), def.default);
        assert_eq!(table_row.title, def.label);
        let help = match def.when {
            registry::When::Live => "Can be changed in F10 during play.",
            registry::When::FrameReset => "Takes effect when the game resets the renderer.",
            registry::When::Restart => "Takes effect on game restart.",
        };
        assert_eq!(table_row.help, help, "{}", def.key);
        let page = PAGES
            .into_iter()
            .find(|this_page| this_page.section() == Some(table_row.section))
            .unwrap();
        app_result.goto(page);
        assert_eq!(
            app_result.items().contains(&Item::Row(i)),
            def.id != SettingId::RrRtBlend,
            "{} on {page:?}",
            def.key
        );
        let values = match def.kind {
            registry::Kind::Enum(choices) => {
                assert_eq!(
                    table_row
                        .choices()
                        .iter()
                        .map(|(v, _)| v.as_str())
                        .collect::<Vec<_>>(),
                    choices.iter().map(|choice| choice.text).collect::<Vec<_>>()
                );
                choices
                    .iter()
                    .map(|choice| choice.text.to_owned())
                    .collect::<Vec<_>>()
            }
            registry::Kind::FloatStep { values } => values.iter().map(f64::to_string).collect(),
            registry::Kind::Bool => vec!["on".into(), "off".into()],
            registry::Kind::IntRange {
                min: minimum,
                max: maximum,
                ..
            } => vec![minimum.to_string(), maximum.to_string()],
            registry::Kind::Text if def.id == SettingId::ExtraIds => {
                vec!["ABCD1234, WXYZ9876".into()]
            }
            registry::Kind::Text => vec!["2".into()],
        };
        for value in values {
            let mut config = VeloConfig::default();
            assert!(table_row.accepts(&value), "{} rejected {value}", def.key);
            table_row.set(&mut config, &value);
            let doc = VeloDoc::parse(&config.document().to_toml());
            let follows_vsync = def.id == SettingId::SyncInterval && value == "0";
            assert_eq!(
                doc.get(def.section, def.key).is_some(),
                !follows_vsync,
                "{} stored {value}",
                def.key
            );
            assert_eq!(table_row.value(&doc), value, "{}", def.key);
        }
    }
    app_result.goto(Page::Experimental);
    assert!(
        !app_result
            .items()
            .iter()
            .any(|item| matches!(item, Item::Row(i) if ROWS[*i].section == Section::Raw))
    );
    app_result.activate(RAW_TOGGLE, 1, None)?;
    for raw_value in RAW_BLOCK_REGISTRY {
        let key_result = key(raw_value.key);
        assert!(
            app_result.items().contains(&Item::Row(key_result)),
            "{}",
            raw_value.key
        );
        assert_eq!(
            ROWS[key_result].help, "Takes effect on game restart.",
            "{}",
            raw_value.key
        );
        app_result.set_row(key_result, raw_value.choices[0].text)?;
        assert!(
            app_result
                .settings
                .get("raw_block", raw_value.key)
                .is_some()
        );
    }
    app_result.flush()?;
    let doc = store::load_velo(folder.path())?.document();
    for raw_value in RAW_BLOCK_REGISTRY {
        assert!(
            doc.get("raw_block", raw_value.key).is_some(),
            "{}",
            raw_value.key
        );
    }
    Ok(())
}

#[test]
fn controls_follow_shared_search_and_unified_dropdowns() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut app_result = app(folder.path())?;
    app_result.goto(Page::Home);
    app_result.input(Input::Char('/'))?;
    assert_eq!(app_result.page, Page::Graphics);
    assert!(app_result.search_focused);
    for character in "aim vignette".chars() {
        app_result.input(Input::Char(character))?;
    }
    assert!(app_result.items().contains(&Item::Row(key("aim_vignette"))));
    for legacy in [
        "frame_generator",
        "streamline",
        "xess_fg",
        "reflex",
        "frame_warp",
    ] {
        assert!(!ROWS.iter().any(|table_row| table_row.key == legacy));
    }
    for (name, value) in [
        ("fg_backend", "dlss_streamline"),
        ("fg_multiplier", "3x"),
        ("latency_mode", "frame_warp"),
    ] {
        app_result.settings_search = name.into();
        let key_result = key(name);
        app_result.row_activate(key_result, 1, None)?;
        let position_result = app_result
            .choices(key_result)
            .iter()
            .position(|(token, _)| token == value)
            .unwrap();
        assert!(
            app_result
                .items()
                .contains(&Item::Choice(key_result, position_result))
        );
        app_result.activate(CHOICE + position_result as u32, 1, None)?;
        assert_eq!(ROWS[key_result].value(&app_result.settings), value);
    }
    app_result.flush()?;
    Ok(())
}

#[test]
fn templates_apply_detect_custom_and_round_trip_portably() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut app_result = app(folder.path())?;
    let default_export = folder.path().join("defaults.toml");
    app_result.export_preset_file(default_export.clone())?;
    assert!(
        presets::import_preset(&fs::read_to_string(default_export)?)?
            .stripped_keys
            .is_empty()
    );

    for (index, template) in BUILTIN_PRESETS.iter().enumerate() {
        app_result.preset(index)?;
        assert_eq!(app_result.active_preset(), template.name);
        assert_eq!(
            presets::detect_active_preset(&app_result.settings, &BUILTIN_PRESETS[..]),
            template.name
        );
        app_result.set_row(key("upscaler_mode"), "native")?;
        assert_eq!(app_result.active_preset(), "Custom");
        assert_eq!(
            presets::detect_active_preset(&app_result.settings, &BUILTIN_PRESETS[..]),
            "Custom"
        );
        app_result.flush()?;
    }
    app_result.preset(0)?;
    // Non-template-owned edits also update the label.
    app_result.set_row(key("boot_hint"), "off")?;
    assert_eq!(app_result.subtitle(), "Custom");
    app_result.flush()?;
    app_result.reload_cfg();
    assert_eq!(app_result.subtitle(), "Custom");

    app_result.save_now("Machine settings", |config| {
        config.meta.cache_dir = folder
            .path()
            .join("my-cache")
            .to_string_lossy()
            .into_owned();
        config.display.monitor = "2".into();
        config.addons.extra_ids = vec!["PRIVATEID".into()];
        config.updates.channel = "experimental".into();
        config
            .overrides
            .insert("VELO_FG_BACKEND".into(), "off".into());
        Ok(())
    })?;
    let exported = folder.path().join("portable.toml");
    app_result.export_preset_file(exported.clone())?;
    let export = fs::read_to_string(&exported)?;
    for token in [
        "my-cache",
        "monitor =",
        "PRIVATEID",
        "[addons]",
        "[updates]",
        "[overrides]",
    ] {
        assert!(!export.contains(token), "{token}");
    }
    assert!(presets::import_preset(&export)?.stripped_keys.is_empty());
    let incoming = folder.path().join("incoming.toml");
    fs::write(
        &incoming,
        "[meta]\nname='Test preset'\ncache_dir='D:/private'\n[graphics]\ntexture_detail='2 levels down'\n[display]\nmonitor='3'\n[addons]\nextra_ids=['OTHERID']\n[updates]\nchannel='stable'\n[overrides]\nVELO_FG_BACKEND='fsr'\n",
    )?;
    app_result.input(Input::DropFiles(vec![incoming]))?;
    assert_eq!(app_result.active_preset(), "Test preset");
    assert_eq!(
        ROWS[key("texture_detail")].value(&app_result.settings),
        "2 levels down"
    );
    assert_eq!(app_result.cfg.display.monitor, "2");
    assert_eq!(app_result.cfg.addons.extra_ids, ["PRIVATEID"]);
    assert_eq!(app_result.cfg.updates.channel, "experimental");
    assert_eq!(app_result.cfg.overrides["VELO_FG_BACKEND"], "off");
    assert!(
        app_result
            .preset_notice
            .as_deref()
            .unwrap()
            .contains("overrides.VELO_FG_BACKEND")
    );
    let reopened = AppState::open(folder.path(), folder.path().join("art"), true)?;
    assert_eq!(reopened.active_preset(), "Test preset");
    assert!(
        preset_library::discover(folder.path())
            .iter()
            .any(|item| item.name == "Test preset")
    );
    Ok(())
}

fn ada() -> discover::Hardware {
    discover::Hardware {
        vendor: Some(0x10de),
        gpu: Some("GeForce RTX 4090".into()),
        gpu_arch: Some("ada".into()),
        hags_enabled: Some(true),
        dedicated_mib: Some(24 * 1024),
        ..Default::default()
    }
}

#[test]
fn shared_pipeline_blocks_requested_features_and_launcher_fixes_converge() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut a = app(folder.path())?;
    a.hw = ada();
    for (file, raw_bytes) in [
        ("bin/dlssnr/fp8/nvngx_dlssnr.dll", b"fp8".as_slice()),
        ("bin/dlss/nvngx_dlssg.dll", b"fg"),
        ("bin/mfg/MFGUnlocker.dll", b"mfg"),
    ] {
        let file_path = folder.path().join(file);
        fs::create_dir_all(file_path.parent().unwrap())?;
        fs::write(file_path, raw_bytes)?;
    }
    a.save_now("Requested pipeline", |config| {
        config.edit_document(|document| {
            document.set("graphics", "dlss_nr", VeloValue::Bool(true));
            document.set("graphics", "fg_backend", "dlss_streamline");
            document.set("graphics", "fg_multiplier", "3x");
        });
        Ok(())
    })?;
    assert!(
        matches!(&a.pipeline.dlss5_nr.status, FeatureStatus::Blocked { reason, .. } if reason.contains("FP16"))
    );
    assert!(
        matches!(&a.pipeline.frame_gen.status, FeatureStatus::Blocked { reason, .. } if reason.contains("Streamline"))
    );
    assert_eq!(a.pipeline.fg_backend, FgBackend::Off);
    for identifier in ["dlss_nr", "fg"] {
        let position_result = a
            .guardrails
            .iter()
            .position(|lock_guard| lock_guard.id == identifier)
            .unwrap();
        a.activate(GUARD + position_result as u32 * 4, 1, None)?;
        assert!(
            a.guardrails
                .iter()
                .all(|lock_guard| lock_guard.id != identifier)
        );
    }
    assert!(!store::load_velo(folder.path())?.graphics.dlss_nr);

    fs::create_dir_all(folder.path().join("bin/streamline"))?;
    for leaf in [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.pcl.dll",
        "sl.reflex.dll",
    ] {
        fs::write(folder.path().join("bin/streamline").join(leaf), b"fixture")?;
    }
    a.hw.monitors.push(discover::MonitorInfo {
        hdr_capable: Some(false),
        ..Default::default()
    });
    a.save_now("Streamline with blocked HDR", |config| {
        config.edit_document(|document| {
            document.set("graphics", "fg_backend", "dlss_streamline");
            document.set("graphics", "fg_multiplier", "3x");
            document.set("graphics", "mfg_unlocker", "on");
            document.set("display", "hdr", VeloValue::Bool(true));
        });
        Ok(())
    })?;
    assert_eq!(a.pipeline.fg_backend, FgBackend::DlssStreamline);
    assert_eq!(a.pipeline.mfg_unlocker.effective, "on");
    assert!(matches!(
        &a.pipeline.hdr.status,
        FeatureStatus::Blocked { .. }
    ));
    let position_result = a
        .guardrails
        .iter()
        .position(|lock_guard| lock_guard.id == "hdr")
        .unwrap();
    a.activate(GUARD + position_result as u32 * 4, 1, None)?;
    assert!(matches!(a.pipeline.hdr.status, FeatureStatus::Off));
    assert_eq!(a.pipeline.fg_backend, FgBackend::DlssStreamline);
    Ok(())
}

#[test]
fn overrides_are_resolved_and_the_row_is_read_only() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut a = app(folder.path())?;
    a.hw = ada();
    a.save_now("Override", |config| {
        config
            .overrides
            .insert("VELO_LATENCY_MODE".into(), "ignored".into());
        config.overrides.insert("VELO_REFLEX".into(), "2".into());
        Ok(())
    })?;
    assert_eq!(a.pipeline.latency.effective, "reflex_boost");
    assert!(matches!(
        a.pipeline.latency.status,
        FeatureStatus::OverriddenByEnv { .. }
    ));
    assert!(a.overridden(key("latency_mode")));
    assert!(a.set_row(key("latency_mode"), "off").is_err());
    Ok(())
}

#[test]
fn game_owner_locks_all_saves_and_exit_reloads_f10_settings() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    app_result.goto(Page::Graphics);
    let file_path = root.join("velo.toml");
    let marker = velo_settings_core::lock::lock_path(&file_path);
    let previous = fs::read(&file_path)?;
    // Use an executable outside the installation so only the marker can lock it.
    let engine = tempfile::tempdir()?;
    let executable = engine.path().join("velo.exe");
    let keep_alive = engine.path().join("keep-alive");
    fs::copy(std::env::current_exe()?, &executable)?;
    fs::write(&keep_alive, [])?;
    let (_, module) = module_path!()
        .split_once("::")
        .context("fixture module name")?;
    let mut child = std::process::Command::new(&executable)
        .arg("--exact")
        .arg(format!("{module}::settings_owner_fixture"))
        .env("VELO_TEST_SETTINGS_OWNER", engine.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()?;
    let prepared = engine.path().join("ready");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !prepared.try_exists()? {
        ensure!(
            child.try_wait()?.is_none(),
            "settings owner fixture exited during startup"
        );
        ensure!(
            Instant::now() < deadline,
            "settings owner fixture did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = child.id();
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    fs::write(&marker, format!("pid = {pid}\nstarted_unix = 1\n"))?;
    launch::ensure_idle(root)?;
    assert!(!marker.exists());

    fs::write(&marker, format!("pid = {pid}\nstarted_unix = {started}\n"))?;
    assert!(launch::ensure_idle(root).is_err());
    assert!(marker.is_file());
    let key_result = key("texture_detail");
    assert!(app_result.set_row(key_result, "1 level down").is_err());
    app_result.next_game_probe = Instant::now();
    app_result.poll()?;
    assert!(!app_result.enabled(key_result));
    assert!(
        app_result.banners()[0]
            .text
            .contains("edit settings in F10")
    );
    assert!(store::save_velo(root, &app_result.cfg, "concurrent").is_err());
    assert_eq!(fs::read(&file_path)?, previous);
    let mut game_doc = VeloDoc::parse(std::str::from_utf8(&previous)?);
    game_doc.set("graphics", "texture_detail", "2 levels down");
    fs::write(&file_path, game_doc.to_toml())?;
    app_result.next_game_probe = Instant::now();
    app_result.poll()?;
    assert_eq!(app_result.value_label(key_result), "Full");
    fs::remove_file(keep_alive)?;
    assert!(child.wait()?.success());
    app_result.next_game_probe = Instant::now();
    app_result.poll()?;
    assert!(!marker.exists());
    assert_eq!(
        ROWS[key_result].value(&app_result.settings),
        "2 levels down"
    );
    assert!(app_result.enabled(key_result));

    let (status, _) = launch(&mut app_result);
    assert!(!app_result.enabled(key_result));
    assert!(app_result.set_row(key_result, "1 level down").is_err());
    game_doc.set("graphics", "texture_detail", "1 level down");
    fs::write(file_path, game_doc.to_toml())?;
    *status.lock().unwrap() = Some(0);
    assert_eq!(app_result.poll()?, Action::Restore);
    assert_eq!(ROWS[key_result].value(&app_result.settings), "1 level down");
    Ok(())
}

#[test]
fn settings_owner_fixture() -> Result<()> {
    let Some(folder) = std::env::var_os("VELO_TEST_SETTINGS_OWNER") else {
        return Ok(());
    };
    let folder = Path::new(&folder);
    fs::write(folder.join("ready"), [])?;
    let keep_alive = folder.join("keep-alive");
    let deadline = Instant::now() + Duration::from_secs(30);
    while keep_alive.try_exists()? {
        ensure!(
            Instant::now() < deadline,
            "settings owner fixture timed out"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn canonical_migration_backs_up_the_original_exactly_once() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    installation(root)?;
    let earlier = b"[display]\nsync_interval=2\n[graphics]\nframe_generator='dlss'\nframe_generation='2x'\nstreamline='on'\n[graphics.game]\nsync_interval=4\naim_vignette=false\n[future.nested]\nfoo={ value=42 }\n";
    let file_path = root.join("velo.toml");
    let bak = root.join("velo.toml.bak");
    fs::write(&file_path, earlier)?;
    let mut open_result = open(root)?;
    assert_eq!(fs::read(&bak)?, earlier);
    assert_eq!(
        open_result.settings.get("display", "sync_interval"),
        Some(&VeloValue::Int(2))
    );
    assert_eq!(
        open_result
            .settings
            .get("graphics", "fg_backend")
            .and_then(VeloValue::as_str),
        Some("dlss_streamline")
    );
    assert_eq!(
        open_result.settings.get("graphics", "aim_vignette"),
        Some(&VeloValue::Bool(false))
    );
    assert_eq!(open_result.settings.section("graphics.game").count(), 0);
    open_result.set_row(key("boot_hint"), "off")?;
    open_result.flush()?;
    let current = fs::read_to_string(file_path)?;
    assert!(
        VeloDoc::parse(&current)
            .get("future.nested", "foo")
            .is_some()
    );
    assert_eq!(fs::read(bak)?, earlier);
    Ok(())
}

#[test]
fn legacy_skodar_fg_backend_silently_migrates_to_dlss_streamline_and_is_not_in_dropdown()
-> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    installation(root)?;
    fs::write(
        root.join("velo.toml"),
        "[graphics]\nfg_backend = \"skodar\"\nfg_multiplier = \"2x\"\n",
    )?;
    let mut open_result = open(root)?;
    let fg_row = key("fg_backend");
    let choices = open_result.choices(fg_row);
    assert!(
        choices.iter().all(|(token, _)| token != "skodar"),
        "retired skodar token must not appear in fg_backend dropdown: {choices:?}"
    );
    assert_eq!(
        choices
            .iter()
            .filter(|(token, _)| token == "dlss_streamline")
            .map(|(_, label)| label.as_str())
            .collect::<Vec<_>>(),
        ["Streamline (Skodar)"]
    );
    assert_eq!(
        choices
            .iter()
            .filter(|(_, label)| label.to_ascii_lowercase().contains("skodar"))
            .count(),
        1,
        "{choices:?}"
    );
    assert_eq!(ROWS[fg_row].value(&open_result.settings), "dlss_streamline");
    assert_eq!(
        store::load_velo(root)?
            .document()
            .get("graphics", "fg_backend"),
        Some(&VeloValue::from("dlss_streamline"))
    );
    open_result.save_now("Confirm migrated fg_backend", |_| Ok(()))?;
    let on_disk = fs::read_to_string(root.join("velo.toml"))?;
    assert!(
        on_disk.contains("fg_backend = \"dlss_streamline\""),
        "{on_disk}"
    );
    assert!(!on_disk.contains("skodar"), "{on_disk}");
    Ok(())
}

#[test]
fn dirty_config_preset_switch_wipes_quality_and_raw_keys_and_preserves_personal_keys() -> Result<()>
{
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    app_result.save_now("Seed dirty quality & personal settings", |config| {
        config.edit_document(|doc| {
            doc.set("graphics", "lod_scale", "4");
            doc.set("graphics", "view_distance", "1.5");
            doc.set("graphics", "rt_ultra", "max");
            doc.set("raw_block", "grass_lod", "ultra");
            doc.set("display", "frame_rate", VeloValue::Int(120));
            doc.set("display", "hdr_paper_white", VeloValue::Int(250));
            doc.set("graphics", "card_budget", VeloValue::Int(6144));
        });
        Ok(())
    })?;

    // Apply PS5 Pro preset (index 0) and verify save + reload cleanliness.
    app_result.preset(0)?;
    assert_eq!(app_result.active_preset(), "ps5_pro");
    let reloaded = store::load_velo(root)?;
    let doc = reloaded.document();
    assert_eq!(
        doc.get("meta", "profile"),
        Some(&VeloValue::from("ps5_pro"))
    );
    assert_eq!(
        presets::detect_active_preset(&doc, &BUILTIN_PRESETS[..]),
        "ps5_pro"
    );
    assert!(doc.get("graphics", "lod_scale").is_none());
    assert!(doc.get("graphics", "view_distance").is_none());
    assert_eq!(
        doc.get("graphics", "rt_ultra"),
        Some(&VeloValue::from("crisp"))
    );
    assert_eq!(doc.get("graphics", "rr_raw"), Some(&VeloValue::Bool(true)));
    assert!(doc.get("raw_block", "grass_lod").is_none());
    assert_eq!(reloaded.display.frame_rate, 120);
    assert_eq!(reloaded.display.hdr_paper_white, 250);
    assert_eq!(reloaded.graphics.card_budget, 6144);

    // PS5 Pro -> High End PC parity: all 11 RT/lighting keys remain at >= PS5 Pro quality.
    app_result.preset(4)?;
    assert_eq!(app_result.active_preset(), "high_end_pc");
    let reloaded = store::load_velo(root)?;
    let doc = reloaded.document();
    assert_eq!(
        doc.get("meta", "profile"),
        Some(&VeloValue::from("high_end_pc"))
    );
    assert_eq!(reloaded.display.frame_rate, 120);
    assert_eq!(reloaded.display.hdr_paper_white, 250);
    assert_eq!(reloaded.graphics.card_budget, 6144);
    for (section, lookup_key, expected) in [
        ("raw_block", "lighting_quality", "ultra"),
        ("raw_block", "rt_directional_shadows", "low"),
        ("raw_block", "rt_lod_light_shadows", "true"),
        ("raw_block", "rt_dynamic_shadows", "true"),
        ("raw_block", "global_illumination_quality", "high"),
        ("graphics", "reflection_quality", "ultra"),
        ("raw_block", "mirror_quality", "ultra"),
        ("raw_block", "shadow_alpha_tinted_shadows", "true"),
        ("raw_block", "map_msaa", "true"),
        ("raw_block", "directional_screen_space_shadow_quality", "3"),
        ("raw_block", "decoration_resolution_shift", "0"),
    ] {
        assert_eq!(
            doc.get(section, lookup_key)
                .and_then(VeloValue::scalar_text)
                .as_deref(),
            Some(expected),
            "High-End PC parity mismatch on [{section}] {lookup_key}"
        );
    }
    Ok(())
}

#[test]
fn rr_raw_gui_row_roundtrips_through_save_velo_checked_and_keeps_v07_env_minimal() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    rtx(&mut app_result);
    let index = key("rr_raw");
    let row = ROWS[index];
    assert_eq!(row.title, "Beer RR (Raw Reflections)");
    assert_eq!(row.section, rows::Section::Core);
    assert!(matches!(row.kind, rows::Kind::Toggle));
    assert_eq!(row.default(), "off");
    assert_eq!(row.help, "Takes effect on game restart.");
    assert_eq!(row.value(&app_result.settings), "off");

    app_result.goto(Page::Graphics);
    assert!(app_result.items().contains(&Item::Row(index)));
    app_result.set_row(index, "on")?;
    app_result.flush()?;

    let reloaded = store::load_velo(root)?;
    assert_eq!(
        reloaded.document().get("graphics", "rr_raw"),
        Some(&VeloValue::Bool(true))
    );
    assert_eq!(row.value(&reloaded.document()), "on");

    // v07_env stays minimal: rr_raw travels via velo.toml, not VELO_RR_RAW env var.
    let (environment, _) = frontier::v07_env(root, &reloaded, &frontier::Host::default())?;
    assert!(
        !environment.contains_key("VELO_RR_RAW"),
        "v07_env must not leak VELO_RR_RAW: {environment:?}"
    );
    Ok(())
}

fn rtx(app_state: &mut AppState) {
    app_state.hw.vendor = Some(0x10de);
    app_state.hw.gpu = Some("NVIDIA GeForce RTX 4090".into());
}

fn seed(app_state: &mut AppState, graphics: &[(&str, VeloValue)]) -> Result<()> {
    app_state.save_now("Seed", |config| {
        config.edit_document(|document| {
            for (name, value) in graphics {
                document.set("graphics", name, value.clone());
            }
        });
        Ok(())
    })
}

fn graphics(root: &Path, name: &str) -> Result<Option<String>> {
    Ok(store::load_velo(root)?
        .document()
        .get("graphics", name)
        .and_then(VeloValue::scalar_text))
}

const BEER_RR_COMBO: [&str; 5] = [
    "upscaler",
    "ray_reconstruction",
    "rt_ultra",
    "rr_rt_blend",
    "rr_raw",
];

fn combo(root: &Path) -> Result<Vec<String>> {
    BEER_RR_COMBO
        .iter()
        .map(|name| Ok(graphics(root, name)?.unwrap_or_default()))
        .collect()
}

#[test]
fn beer_rr_sits_beside_ray_reconstruction_on_the_graphics_page_and_is_searchable() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut app_result = app(folder.path())?;
    let index = key("rr_raw");
    assert_eq!(index, key("ray_reconstruction") + 1);
    assert_eq!(ROWS.len(), REGISTRY.len() + RAW_BLOCK_REGISTRY.len());

    app_result.goto(Page::Graphics);
    let displayed = app_result.items();
    let location = |name: &str| {
        displayed
            .iter()
            .position(|item| *item == Item::Row(key(name)))
    };
    assert_eq!(
        location("rr_raw"),
        location("ray_reconstruction").map(|this_item| this_item + 1),
        "{displayed:?}"
    );
    assert!(location("rr_raw") < location("rt_ultra"));
    app_result.goto(Page::Experimental);
    assert!(!app_result.items().contains(&Item::Row(index)));

    for query in [
        "beer",
        "rr",
        "raw",
        "reflections",
        "beer rr",
        "raw reflections",
    ] {
        app_result.goto(Page::Controls);
        app_result.settings_search = query.into();
        assert!(app_result.items().contains(&Item::Row(index)), "{query}");
    }
    assert!(
        ROWS[index]
            .about
            .contains("DLSS + Ray Reconstruction + RT Quality (Crisp) + Raw Reflections")
    );
    Ok(())
}

#[test]
fn turning_beer_rr_on_wires_the_whole_combo_and_turning_it_off_only_clears_rr_raw() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    rtx(&mut app_result);
    seed(
        &mut app_result,
        &[
            ("upscaler", "fsr".into()),
            ("ray_reconstruction", VeloValue::Bool(false)),
            ("rt_ultra", "off".into()),
            ("rr_rt_blend", "on".into()),
        ],
    )?;
    assert_eq!(combo(root)?, ["fsr", "false", "off", "off", ""]);

    app_result.goto(Page::Graphics);
    app_result.row_activate(key("rr_raw"), 1, None)?;
    app_result.flush()?;
    assert_eq!(combo(root)?, ["dlss", "true", "crisp", "off", "true"]);
    assert_eq!(
        app_result.message,
        "Beer RR enabled: DLSS + Ray Reconstruction + RT Quality (Crisp) + Raw Reflections"
    );
    let on_disk = fs::read_to_string(root.join("velo.toml"))?;
    for text_line in [
        "upscaler = \"dlss\"",
        "ray_reconstruction = true",
        "rt_ultra = \"crisp\"",
        "rr_rt_blend = \"off\"",
        "rr_raw = true",
    ] {
        assert!(on_disk.contains(text_line), "{text_line}\n{on_disk}");
    }
    assert_eq!(store::load_velo(root)?, app_result.cfg);

    app_result.row_activate(key("rr_raw"), 1, None)?;
    app_result.flush()?;
    assert_eq!(combo(root)?, ["dlss", "true", "crisp", "off", "false"]);
    Ok(())
}

#[test]
fn beer_rr_keeps_a_ray_tracing_quality_that_is_already_set() -> Result<()> {
    for retained in ["auto", "crisp", "max", "raw", "rr"] {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let mut app_result = app(root)?;
        rtx(&mut app_result);
        seed(&mut app_result, &[("rt_ultra", retained.into())])?;
        app_result.goto(Page::Graphics);
        app_result.set_row(key("rr_raw"), "on")?;
        app_result.flush()?;
        assert_eq!(graphics(root, "rt_ultra")?.as_deref(), Some(retained));
        assert_eq!(
            graphics(root, "rr_raw")?.as_deref(),
            Some("true"),
            "{retained}"
        );
        assert_eq!(
            app_result.message,
            format!(
                "Beer RR enabled: DLSS + Ray Reconstruction + RT Quality ({}) + Raw Reflections",
                ROWS[key("rt_ultra")].label(retained)
            )
        );
    }
    Ok(())
}

#[test]
fn beer_rr_leaves_an_amd_or_intel_setup_untouched() -> Result<()> {
    for vendor in [0x1002, 0x8086] {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let mut app_result = app(root)?;
        app_result.hw.vendor = Some(vendor);
        seed(&mut app_result, &[("upscaler", "fsr".into())])?;
        let earlier = combo(root)?;
        app_result.goto(Page::Graphics);
        let rejected = app_result.row_activate(key("rr_raw"), 1, None).unwrap_err();
        assert_eq!(format!("{rejected}"), beer_rr::NEEDS_RTX);
        app_result.flush()?;
        assert_eq!(combo(root)?, earlier, "{vendor:#x}");
        app_result.goto(Page::Home);
        frame(&mut app_result)?;
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == BEER_RR),
            "{vendor:#x}"
        );
    }
    Ok(())
}

#[test]
fn beer_rr_treats_gtx_16_series_cards_as_non_rtx() -> Result<()> {
    for gpu in [
        "NVIDIA GeForce GTX 1650",
        "NVIDIA GeForce GTX 1660 Ti",
        "NVIDIA GeForce GTX 1660 SUPER",
    ] {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let mut app_result = app(root)?;
        app_result.hw.vendor = Some(0x10de);
        app_result.hw.gpu = Some(gpu.into());
        app_result.hw.gpu_arch = Some("turing".into());
        seed(&mut app_result, &[("upscaler", "fsr".into())])?;
        let earlier = combo(root)?;
        app_result.goto(Page::Graphics);
        let rejected = app_result.row_activate(key("rr_raw"), 1, None).unwrap_err();
        assert_eq!(format!("{rejected}"), beer_rr::NEEDS_RTX, "{gpu}");
        app_result.flush()?;
        assert_eq!(combo(root)?, earlier, "{gpu}");
        app_result.goto(Page::Home);
        frame(&mut app_result)?;
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == BEER_RR),
            "{gpu}"
        );

        seed(
            &mut app_result,
            &[
                ("upscaler", "dlss".into()),
                ("rr_raw", VeloValue::Bool(true)),
                ("ray_reconstruction", VeloValue::Bool(true)),
            ],
        )?;
        assert_eq!(
            app_result.row_badge(key("rr_raw")),
            Some(beer_rr::INACTIVE),
            "{gpu}"
        );
        frame(&mut app_result)?;
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == BEER_RR),
            "{gpu}"
        );
    }
    Ok(())
}

#[test]
fn home_quick_pill_toggles_the_beer_rr_combo_for_rtx_owners() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    frame(&mut app_result)?;
    assert!(!app_result.hits.iter().any(|hit| hit.node == BEER_RR));

    rtx(&mut app_result);
    seed(
        &mut app_result,
        &[("upscaler", "xess".into()), ("rr_rt_blend", "auto".into())],
    )?;
    app_result.goto(Page::Home);
    frame(&mut app_result)?;
    click(&mut app_result, BEER_RR)?;
    app_result.flush()?;
    assert_eq!(combo(root)?, ["dlss", "true", "crisp", "off", "true"]);
    assert!(
        app_result
            .message
            .starts_with("Beer RR enabled: DLSS + Ray Reconstruction")
    );

    frame(&mut app_result)?;
    click(&mut app_result, BEER_RR)?;
    app_result.flush()?;
    assert_eq!(combo(root)?, ["dlss", "true", "crisp", "off", "false"]);
    Ok(())
}

#[test]
fn retired_rr_blend_is_off_the_settings_pages_and_search_but_still_loads_as_off() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    rtx(&mut app_result);
    let blend = Item::Row(key("rr_rt_blend"));
    for raw_tweaks in [false, true] {
        app_result.raw_tweaks = raw_tweaks;
        for page in PAGES {
            app_result.goto(page);
            assert!(!app_result.items().contains(&blend), "{page:?}");
            for query in [
                "rr_rt_blend",
                "RR ray tracing blend",
                "blend",
                "ray tracing",
                "VELO_RR_RT_BLEND",
            ] {
                app_result.settings_search = query.into();
                assert!(!app_result.items().contains(&blend), "{page:?} {query}");
            }
            app_result.settings_search.clear();
        }
    }
    app_result.goto(Page::Graphics);
    app_result.settings_search = "ray tracing".into();
    assert!(app_result.items().contains(&Item::Row(key("rt_ultra"))));
    assert!(
        app_result
            .row_activate(key("rr_rt_blend"), 1, None)
            .is_err()
    );

    for stored in ["on", "auto", "default", "1", "true", "strip", "raw", "0.5"] {
        fs::write(
            root.join("velo.toml"),
            format!("[graphics]\nupscaler = \"fsr\"\nrr_rt_blend = \"{stored}\"\n"),
        )?;
        let loaded = store::load_velo(root)?;
        assert_eq!(loaded.graphics.rr_rt_blend, "off", "{stored}");
        assert_eq!(loaded.graphics.upscaler, "fsr", "{stored}");
        assert!(
            loaded.serialize().contains("rr_rt_blend = \"off\""),
            "{stored}"
        );
    }
    for preset in ["ps5-pro", "high-end", "low-spec"] {
        let mut config = VeloConfig::parse("[graphics]\nrr_rt_blend = \"on\"\n")?;
        config.apply_profile(preset)?;
        assert_eq!(config.graphics.rr_rt_blend, "off", "{preset}");
    }
    Ok(())
}

#[test]
fn fg_camera_sits_beside_frame_generation_with_named_choices_and_saves() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    let camera = key("fg_camera");
    assert_eq!(camera, key("fg_multiplier") + 1);
    assert_eq!(key("fg_multiplier"), key("fg_backend") + 1);
    assert_eq!(ROWS[camera].section, Section::Core);
    assert_eq!(ROWS[camera].title, "FG camera mode");
    assert_eq!(
        ROWS[camera].about,
        "Camera data sent to DLSS Frame Generation. Projection avoids pan ghosting; Synced (GPU) uses render-frame matrices to reduce character warble; Real uses legacy CPU camera."
    );
    assert_eq!(
        app_result.choices(camera),
        [
            ("projection".to_owned(), "Projection (Default)".to_owned()),
            ("synced".to_owned(), "Synced (GPU)".to_owned()),
            ("real".to_owned(), "Real (CPU)".to_owned()),
        ]
    );

    app_result.goto(Page::Graphics);
    let displayed = app_result.items();
    let location = |name: &str| {
        displayed
            .iter()
            .position(|item| *item == Item::Row(key(name)))
    };
    assert!(location("fg_multiplier").is_some());
    assert_eq!(
        location("fg_camera"),
        location("fg_multiplier").map(|this_item| this_item + 1),
        "{displayed:?}"
    );
    assert_eq!(app_result.value_label(camera), "Projection (Default)");
    assert_eq!(graphics(root, "fg_camera")?, None);

    for (token, label) in [
        ("synced", "Synced (GPU)"),
        ("real", "Real (CPU)"),
        ("projection", "Projection (Default)"),
    ] {
        app_result.set_row(camera, token)?;
        app_result.flush()?;
        assert_eq!(graphics(root, "fg_camera")?.as_deref(), Some(token));
        assert_eq!(app_result.value_label(camera), label);
        assert_eq!(app_result.message, format!("FG camera mode · {label}"));
        let on_disk = fs::read_to_string(root.join("velo.toml"))?;
        assert_eq!(
            on_disk
                .lines()
                .filter(|text_line| text_line.starts_with("fg_camera"))
                .collect::<Vec<_>>(),
            [format!("fg_camera = \"{token}\"")]
        );
        assert_eq!(store::load_velo(root)?, app_result.cfg);
    }
    assert!(app_result.set_row(camera, "cpu").is_err());

    app_result.set_row(camera, "synced")?;
    app_result.flush()?;
    let (environment, _) = frontier::v07_env(root, &app_result.cfg, &frontier::Host::default())?;
    assert!(!environment.contains_key("VELO_FG_CAMERA"));
    app_result.goto(Page::Controls);
    app_result.settings_search = "camera".into();
    assert!(app_result.items().contains(&Item::Row(camera)));
    Ok(())
}

#[test]
fn dualsense_ps5_feel_is_a_controls_choice_that_defaults_to_auto_and_saves() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    let feel = key("ds_ps5_feel");
    assert_eq!(feel, key("ds_haptics") + 1);
    assert_eq!(ROWS[feel].section, Section::Controls);
    assert_eq!(ROWS[feel].title, "DualSense PS5 feel");
    assert_eq!(
        ROWS[feel].about,
        "Uses PS5 engine and shake tuning on PlayStation DualSense controllers only. Auto leaves Xbox controllers on stock Xbox rumble."
    );
    assert_eq!(ROWS[feel].help, "Takes effect on game restart.");
    assert_eq!(
        app_result.choices(feel),
        [
            ("auto".to_owned(), "Auto".to_owned()),
            ("on".to_owned(), "On".to_owned()),
            ("off".to_owned(), "Off".to_owned()),
        ]
    );
    let controls = |root: &Path| -> Result<Option<String>> {
        Ok(store::load_velo(root)?
            .document()
            .get("controls", "ds_ps5_feel")
            .and_then(VeloValue::scalar_text))
    };

    app_result.goto(Page::Controls);
    assert!(app_result.items().contains(&Item::Row(feel)));
    assert_eq!(app_result.value_label(feel), "Auto");
    assert_eq!(controls(root)?, None);
    for (token, label) in [("on", "On"), ("off", "Off"), ("auto", "Auto")] {
        app_result.set_row(feel, token)?;
        app_result.flush()?;
        assert_eq!(controls(root)?.as_deref(), Some(token));
        assert_eq!(app_result.value_label(feel), label);
        assert_eq!(store::load_velo(root)?, app_result.cfg);
    }
    assert!(app_result.set_row(feel, "ps5").is_err());

    app_result.set_row(feel, "on")?;
    app_result.flush()?;
    let mut reset = app_result.cfg.clone();
    reset.apply_profile("low-spec")?;
    assert_eq!(
        reset
            .document()
            .get("controls", "ds_ps5_feel")
            .and_then(VeloValue::scalar_text)
            .as_deref(),
        Some("on")
    );
    Ok(())
}

#[test]
fn v07_env_forces_the_rr_blend_off_under_beer_rr_unless_overrides_pin_it() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let host = frontier::Host::default();
    let config = |contents: &str| VeloConfig::from_document(VeloDoc::parse(contents));
    let blend = |config: &VeloConfig| -> Result<Option<String>> {
        Ok(frontier::v07_env(root, config, &host)?
            .0
            .get("VELO_RR_RT_BLEND")
            .cloned())
    };
    assert_eq!(blend(&config("[graphics]\nrr_rt_blend = \"on\"\n"))?, None);
    assert_eq!(
        blend(&config(
            "[graphics]\nrr_raw = false\nrr_rt_blend = \"on\"\n"
        ))?,
        None
    );
    assert_eq!(
        blend(&config("[graphics]\nrr_raw = true\nrr_rt_blend = \"on\"\n"))?.as_deref(),
        Some("off")
    );
    assert_eq!(
        blend(&config(
            "[graphics]\nrr_raw = true\n\n[overrides]\nVELO_RR_RT_BLEND = \"on\"\n"
        ))?
        .as_deref(),
        Some("on")
    );
    Ok(())
}

#[test]
fn ps5_pro_and_high_end_presets_run_beer_rr_only_where_dlss_ray_reconstruction_resolves()
-> Result<()> {
    for preset in ["ps5-pro", "high-end"] {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let mut config = VeloConfig::default();
        config.apply_profile(preset)?;
        let doc = config.document();
        let stored = |name: &str| doc.get("graphics", name).and_then(VeloValue::scalar_text);
        assert_eq!(stored("rr_raw").as_deref(), Some("true"), "{preset}");
        assert_eq!(stored("rt_ultra").as_deref(), Some("crisp"), "{preset}");
        assert_eq!(stored("rr_rt_blend").as_deref(), Some("off"), "{preset}");

        let host = |vendor: u32, gpu: &str| {
            let mut host = frontier::Host::default();
            host.gpu.vendor = Some(vendor);
            host.gpu.gpu = Some(gpu.into());
            host
        };
        for (vendor, gpu, raw_value) in [
            (0x10de, "NVIDIA GeForce RTX 5090", None),
            (0x10de, "NVIDIA GeForce RTX 4070", None),
            (0x10de, "NVIDIA GeForce RTX 3080", None),
            (0x10de, "NVIDIA GeForce RTX 2060", None),
            (0x10de, "NVIDIA GeForce GTX 1650", Some("0")),
            (0x10de, "NVIDIA GeForce GTX 1660 Ti", Some("0")),
            (0x10de, "NVIDIA GeForce GTX 1660 SUPER", Some("0")),
            (0x10de, "NVIDIA GeForce GTX 1080 Ti", Some("0")),
            (0x1002, "AMD Radeon RX 9070 XT", Some("0")),
            (0x8086, "Intel(R) Arc(TM) B580 Graphics", Some("0")),
        ] {
            let host = host(vendor, gpu);
            let (environment, _) = frontier::v07_env(root, &config, &host)?;
            assert_eq!(
                environment.get("VELO_RR_RAW").map(String::as_str),
                raw_value,
                "{preset} {gpu}"
            );
            assert_eq!(
                environment.get("VELO_RR_RT_BLEND").map(String::as_str),
                Some("off"),
                "{preset} {gpu}"
            );
            assert_eq!(
                frontier::beer_rr_active(
                    &doc,
                    &frontier::effective_pipeline(root, &config, &host.gpu)
                ),
                raw_value.is_none(),
                "{preset} {gpu}"
            );
        }

        let mut pinned = config.clone();
        pinned.overrides.insert("VELO_RR_RAW".into(), "1".into());
        let (environment, _) =
            frontier::v07_env(root, &pinned, &host(0x1002, "AMD Radeon RX 9070 XT"))?;
        assert_eq!(
            environment.get("VELO_RR_RAW").map(String::as_str),
            Some("1")
        );
    }
    Ok(())
}

#[test]
fn beer_rr_needs_dlss_ray_reconstruction_even_on_rtx() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut host = frontier::Host::default();
    host.gpu.vendor = Some(0x10de);
    host.gpu.gpu = Some("NVIDIA GeForce RTX 5090".into());
    for (contents, raw_value) in [
        (
            "[graphics]\nrr_raw = true\nupscaler = \"dlss\"\nray_reconstruction = true\n",
            None,
        ),
        (
            "[graphics]\nrr_raw = true\nupscaler = \"fsr\"\nray_reconstruction = true\n",
            Some("0"),
        ),
        (
            "[graphics]\nrr_raw = true\nupscaler = \"dlss\"\nray_reconstruction = false\n",
            Some("0"),
        ),
        ("[graphics]\nrr_raw = false\nupscaler = \"fsr\"\n", None),
    ] {
        let config = VeloConfig::from_document(VeloDoc::parse(contents));
        let (environment, _) = frontier::v07_env(root, &config, &host)?;
        assert_eq!(
            environment.get("VELO_RR_RAW").map(String::as_str),
            raw_value,
            "{contents}"
        );
    }
    Ok(())
}

#[test]
fn beer_rr_row_says_it_is_inactive_off_rtx_and_can_still_be_turned_off() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    let index = key("rr_raw");
    app_result.hw.vendor = Some(0x1002);
    app_result.hw.gpu = Some("AMD Radeon RX 9070 XT".into());
    seed(
        &mut app_result,
        &[
            ("rr_raw", VeloValue::Bool(true)),
            ("ray_reconstruction", VeloValue::Bool(true)),
        ],
    )?;
    assert_eq!(app_result.row_badge(index), Some(beer_rr::INACTIVE));
    app_result.goto(Page::Home);
    frame(&mut app_result)?;
    assert!(!app_result.hits.iter().any(|hit| hit.node == BEER_RR));

    rtx(&mut app_result);
    app_result.recheck();
    assert_eq!(app_result.row_badge(index), None);

    app_result.hw.vendor = Some(0x8086);
    app_result.hw.gpu = Some("Intel(R) Arc(TM) B580 Graphics".into());
    app_result.recheck();
    assert_eq!(app_result.row_badge(index), Some(beer_rr::INACTIVE));
    app_result.set_row(index, "off")?;
    app_result.flush()?;
    assert_eq!(app_result.row_badge(index), None);
    assert_eq!(graphics(root, "rr_raw")?.as_deref(), Some("false"));
    Ok(())
}

fn low_commit_limit(app_state: &mut AppState) {
    app_state.hw.pagefile_mib = Some(18_432);
    app_state.hw.ram_mib = 16_384;
    app_state.health = Some(preflight::HealthReport {
        checks: vec![preflight::pagefile_check(18_432, 16_384, None)],
        system_log: String::new(),
    });
}

fn pagefile_row(app_state: &AppState) -> preflight::HealthCheck {
    app_state
        .health
        .as_ref()
        .and_then(|summary| {
            summary
                .checks
                .iter()
                .find(|check| check.id == "system.pagefile")
        })
        .cloned()
        .unwrap()
}

#[test]
fn low_commit_limit_row_offers_the_one_click_fix_and_the_manual_route() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut a = app(folder.path())?;
    low_commit_limit(&mut a);
    a.goto(Page::Home);
    frame(&mut a)?;
    for identifier in [PAGEFILE, PAGEFILE_SETTINGS, HEALTH_ROW] {
        assert!(
            a.hits.iter().any(|hit| hit.node == identifier),
            "{identifier}"
        );
    }
    assert!(matches!(
        click(&mut a, PAGEFILE_SETTINGS)?,
        Action::PagefileSettings
    ));
    #[cfg(not(windows))]
    assert_eq!(
        click(&mut a, PAGEFILE).unwrap_err().to_string(),
        "The pagefile fix requires Windows"
    );

    a.health = Some(preflight::HealthReport {
        checks: vec![preflight::pagefile_check(32_768, 16_384, None)],
        system_log: String::new(),
    });
    frame(&mut a)?;
    for identifier in [PAGEFILE, PAGEFILE_SETTINGS] {
        assert!(
            !a.hits.iter().any(|hit| hit.node == identifier),
            "{identifier}"
        );
    }
    Ok(())
}

#[test]
fn applied_pagefile_fix_turns_the_warning_into_a_reboot_reminder_without_buttons() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut app_result = app(folder.path())?;
    low_commit_limit(&mut app_result);
    assert_eq!(
        pagefile_row(&app_result).severity,
        preflight::HealthSeverity::Warning
    );
    assert_eq!(app_result.health.as_ref().unwrap().issue_count(), 1);

    let finished = pagefile::plan('C', 16_384, 500_000).unwrap();
    app_result.pagefile_done(Ok(pagefile::FixOutcome::Applied(finished)))?;
    assert_eq!(
        app_result.message,
        "Pagefile set to 16-32 GB on C: — reboot Windows once to apply"
    );
    let table_row = pagefile_row(&app_result);
    assert_eq!(table_row.severity, preflight::HealthSeverity::Tip);
    assert_eq!(table_row.title, app_result.message);
    assert_eq!(app_result.health.as_ref().unwrap().issue_count(), 0);
    app_result.goto(Page::Home);
    frame(&mut app_result)?;
    for identifier in [PAGEFILE, PAGEFILE_SETTINGS] {
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == identifier),
            "{identifier}"
        );
    }
    Ok(())
}

#[test]
fn refused_canceled_and_failed_pagefile_fixes_leave_the_warning_and_say_why() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let mut app_result = app(folder.path())?;
    low_commit_limit(&mut app_result);
    let warning = pagefile_row(&app_result);

    let low_disk = pagefile::plan('C', 16_384, 21_504).unwrap_err();
    let rejected = app_result
        .pagefile_done(Ok(pagefile::FixOutcome::LowDisk(low_disk)))
        .unwrap_err();
    assert_eq!(
        rejected.to_string(),
        "Pagefile not changed: C: has 21 GB free and the fix needs 40 GB. Free up space, or set the pagefile yourself with Manual."
    );
    assert_eq!(pagefile_row(&app_result), warning);

    app_result.pagefile_done(Ok(pagefile::FixOutcome::Canceled))?;
    assert_eq!(app_result.message, "Canceled — no system changes made.");
    assert_eq!(pagefile_row(&app_result), warning);

    let failed = app_result
        .pagefile_done(Err(
            "Failed to set the Windows pagefile: Access denied (Win32 error 5)".into(),
        ))
        .unwrap_err();
    assert_eq!(
        failed.to_string(),
        "Failed to set the Windows pagefile: Access denied (Win32 error 5)"
    );
    assert_eq!(pagefile_row(&app_result), warning);
    Ok(())
}

#[test]
fn check_game_owner_surfaces_warning_when_game_lock_blocks_unsaved_edits() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut app_result = app(root)?;
    let file_path = root.join("velo.toml");
    let marker = velo_settings_core::lock::lock_path(&file_path);

    // Queue an unsaved edit before an external game process takes ownership of velo.toml.
    app_result.edit("Frame rate", |c| c.display.frame_rate = 144)?;
    assert!(app_result.pending.is_some());

    let engine = tempfile::tempdir()?;
    let executable = engine.path().join("velo.exe");
    let keep_alive = engine.path().join("keep-alive");
    fs::copy(std::env::current_exe()?, &executable)?;
    fs::write(&keep_alive, [])?;
    let (_, module) = module_path!()
        .split_once("::")
        .context("fixture module name")?;
    let mut child = std::process::Command::new(&executable)
        .arg("--exact")
        .arg(format!("{module}::settings_owner_fixture"))
        .env("VELO_TEST_SETTINGS_OWNER", engine.path())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()?;
    let prepared = engine.path().join("ready");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !prepared.try_exists()? {
        ensure!(
            child.try_wait()?.is_none(),
            "settings owner fixture exited during startup"
        );
        ensure!(
            Instant::now() < deadline,
            "settings owner fixture did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = child.id();
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    fs::write(&marker, format!("pid = {pid}\nstarted_unix = {started}\n"))?;

    app_result.next_game_probe = Instant::now() - Duration::from_secs(1);
    assert!(app_result.check_game_owner());
    assert!(app_result.game_running);
    assert!(app_result.pending.is_none());
    assert!(
        app_result
            .save_error
            .as_deref()
            .is_some_and(|msg| msg.contains("unsaved edits") && msg.contains("F10")),
        "expected clear save_error when game lock blocks flush, got: {:?}",
        app_result.save_error
    );
    assert!(
        app_result.message.contains("unsaved launcher edits"),
        "expected toast warning, got: {}",
        app_result.message
    );

    fs::remove_file(keep_alive)?;
    assert!(child.wait()?.success());
    Ok(())
}

#[test]
fn fg_backend_dropdown_uses_the_shared_labels_and_offers_mvfg() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    installation(root)?;
    let open_result = open(root)?;
    let choices = open_result.choices(key("fg_backend"));
    assert_eq!(
        choices
            .iter()
            .map(|(token, label)| (token.as_str(), label.as_str()))
            .collect::<Vec<_>>(),
        [
            ("auto", "Auto"),
            ("off", "Off"),
            ("dlss_streamline", "Streamline (Skodar)"),
            ("dlss_ngx", "DLSS NGX"),
            ("fsr", "FSR"),
            ("xess", "XeSS"),
            ("mvfg", "MVFG"),
        ]
    );
    for (token, label) in &choices {
        assert_eq!(
            FgBackend::from_token(token).map(FgBackend::label),
            Some(label.as_str())
        );
    }
    Ok(())
}

#[test]
fn mvfg_round_trips_from_the_dropdown_and_from_a_legacy_generator() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    installation(root)?;
    let mut open_result = open(root)?;
    let fg_row = key("fg_backend");
    open_result.save_now("Select MVFG", |config| {
        config.edit_document(|document| {
            document.set("graphics", "fg_backend", "mvfg");
            document.set("graphics", "fg_multiplier", "3x");
        });
        Ok(())
    })?;
    assert_eq!(ROWS[fg_row].value(&open_result.settings), "mvfg");
    assert_eq!(open_result.value_label(fg_row), "MVFG");
    let on_disk = fs::read_to_string(root.join("velo.toml"))?;
    assert!(on_disk.contains("fg_backend = \"mvfg\""), "{on_disk}");
    let stored = store::load_velo(root)?;
    assert_eq!(stored.graphics.frame_generator, "mvfg");
    assert_eq!(stored.graphics.frame_generation, "3x");

    let legacy = tempfile::tempdir()?;
    let legacy_root = legacy.path();
    installation(legacy_root)?;
    fs::write(
        legacy_root.join("velo.toml"),
        "[graphics]\nframe_generator = \"mvfg\"\nframe_generation = \"6x\"\n",
    )?;
    let migrated = open(legacy_root)?;
    assert_eq!(ROWS[fg_row].value(&migrated.settings), "mvfg");
    assert_eq!(ROWS[key("fg_multiplier")].value(&migrated.settings), "6x");
    Ok(())
}

fn mfg_hardware(model: &str, vendor: u32) -> discover::Hardware {
    discover::Hardware {
        vendor: Some(vendor),
        gpu: Some(format!("GeForce RTX {model}")),
        hags_enabled: Some(true),
        is_windows_11_or_newer: true,
        ..Default::default()
    }
}

fn mfg_graphics_fixture(root: &Path) -> Result<AppState> {
    installation(root)?;
    let sl = root.join("bin/streamline");
    fs::create_dir_all(&sl)?;
    for library in [
        "sl.interposer.dll",
        "sl.common.dll",
        "sl.dlss_g.dll",
        "sl.reflex.dll",
        "sl.pcl.dll",
        "nvngx_dlssg.dll",
    ] {
        fs::write(sl.join(library), b"fixture")?;
    }
    open(root)
}

fn mfg_dll() -> Vec<u8> {
    // Minimal DOS and COFF headers for the DLL validator.
    let mut payload = vec![0u8; 88];
    payload[..2].copy_from_slice(b"MZ");
    payload[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
    payload[64..68].copy_from_slice(b"PE\0\0");
    payload[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
    payload[86..88].copy_from_slice(&0x2000u16.to_le_bytes());
    payload
}

#[test]
fn mfg_buttons_follow_supported_hardware_and_live_install_state() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut call_result = mfg_graphics_fixture(tempdir_result.path())?;
    let picked = tempdir_result.path().join("winmm.dll");
    fs::write(&picked, mfg_dll())?;
    for (gpu, vendor, graphics, tools) in [
        ("2080", 0x10de, true, true),
        ("3080", 0x10de, true, true),
        ("4090", 0x10de, false, true),
        ("5090", 0x10de, false, false),
        ("3080", 0x1002, false, false),
    ] {
        call_result.refresh_display(mfg_hardware(gpu, vendor))?;
        call_result.goto(Page::Graphics);
        assert_eq!(
            call_result.items().contains(&Item::MfgUnlocker),
            graphics,
            "{gpu} Graphics"
        );
        frame(&mut call_result)?;
        if graphics {
            assert_eq!(
                click(&mut call_result, MFG_INSTALL)?,
                Action::PickMfgUnlocker
            );
        }
        call_result.goto(Page::Tools);
        frame(&mut call_result)?;
        assert_eq!(
            !parts(&call_result, MFG_DOWNLOAD).is_empty(),
            tools,
            "{gpu} Tools"
        );
    }
    call_result.refresh_display(mfg_hardware("4090", 0x10de))?;
    call_result.install_mfg_unlocker_file(picked)?;
    call_result.goto(Page::Graphics);
    assert!(call_result.items().contains(&Item::MfgUnlocker));
    frame(&mut call_result)?;
    assert!(!parts(&call_result, MFG_REMOVE).is_empty());
    assert!(parts(&call_result, MFG_DOWNLOAD).is_empty());
    click(&mut call_result, MFG_REMOVE)?;
    assert!(!call_result.items().contains(&Item::MfgUnlocker));
    Ok(())
}

#[test]
fn mfg_manual_install_preserves_requested_values_and_refreshes_the_pipeline() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let mut call_result = mfg_graphics_fixture(root)?;
    call_result.refresh_display(mfg_hardware("3080", 0x10de))?;
    call_result.goto(Page::Graphics);
    let picked = root.join("winmm.dll");
    let rejected = root.join("wrong.dll");
    fs::write(&picked, mfg_dll())?;
    for (mult, chosen_mode) in [
        ("off", "off"),
        ("2x", "auto"),
        ("3x", "on"),
        ("4x", "auto"),
        ("6x", "on"),
    ] {
        call_result.save_now("Frame generation preferences", |config| {
            config.edit_document(|doc| {
                doc.set("graphics", "fg_backend", "fsr");
                doc.set("graphics", "fg_multiplier", mult);
                doc.set("graphics", "mfg_unlocker", chosen_mode);
            });
            Ok(())
        })?;
        assert!(
            call_result
                .install_mfg_unlocker_file(rejected.clone())
                .is_err()
        );
        assert_eq!(saved(&call_result)?.graphics.frame_generation, mult);
        assert_eq!(
            call_result.settings.get("graphics", "fg_backend"),
            Some(&VeloValue::from("fsr"))
        );
        assert!(
            !frontier::system_caps(root, &call_result.hw, &call_result.cfg).has_mfg_unlocker_dll
        );
        call_result.install_mfg_unlocker_file(picked.clone())?;
        let config = saved(&call_result)?;
        assert_eq!(
            config.document().get("graphics", "fg_backend"),
            Some(&VeloValue::from("dlss_streamline"))
        );
        assert_eq!(
            config.graphics.frame_generation,
            if mult == "off" { "2x" } else { mult }
        );
        assert_eq!(
            config.graphics.mfg_unlocker,
            if chosen_mode == "off" {
                "auto"
            } else {
                chosen_mode
            }
        );
        assert!(frontier::system_caps(root, &call_result.hw, &config).has_mfg_unlocker_dll);
        assert_eq!(call_result.pipeline.fg_backend, FgBackend::DlssStreamline);
        assert_eq!(call_result.pipeline.mfg_unlocker.effective, "on");
        assert!(
            call_result.guardrails.is_empty(),
            "{:?}",
            call_result.guardrails
        );
        call_result.remove_mfg_unlocker_file()?;
        assert_eq!(saved(&call_result)?.graphics.mfg_unlocker, "auto");
        assert!(
            !frontier::system_caps(root, &call_result.hw, &call_result.cfg).has_mfg_unlocker_dll
        );
        assert_eq!(call_result.pipeline.mfg_unlocker.effective, "off");
        assert!(
            call_result
                .guardrails
                .iter()
                .any(|lock_guard| lock_guard.id == "fg")
        );
    }
    Ok(())
}

#[test]
fn mfg_download_job_verifies_and_installs_offline_then_refreshes_settings() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Write};
    use std::sync::mpsc;
    struct Mock {
        bytes: Vec<u8>,
        resume: mpsc::Receiver<()>,
    }
    impl updater::HttpClient for Mock {
        fn get_bytes(&self, url: &str, maximum_bytes: usize) -> Result<Vec<u8>> {
            assert_eq!(url, mfg_unlocker::RELEASE.url);
            assert!(self.bytes.len() <= maximum_bytes);
            self.resume.recv_timeout(Duration::from_secs(5))?;
            Ok(self.bytes.clone())
        }
    }
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let mut call_result = mfg_graphics_fixture(root)?;
    call_result.refresh_display(mfg_hardware("2080", 0x10de))?;
    call_result.goto(Page::Graphics);
    call_result.save_now("Disable frame generation", |config| {
        config.edit_document(|document| {
            document.set("graphics", "fg_multiplier", "off");
            document.set("graphics", "mfg_unlocker", "off");
        });
        Ok(())
    })?;
    let library = mfg_dll();
    let library_sha256 = format!("{:x}", Sha256::digest(&library));
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("MFGUnlocker.dll", zip::write::SimpleFileOptions::default())?;
    zip.write_all(&library)?;
    let zip = zip.finish()?.into_inner();
    let archive_sha256 = format!("{:x}", Sha256::digest(&zip));
    let (resume, pause) = mpsc::channel();
    call_result.download_mfg_unlocker(move || {
        mfg_unlocker::MfgRelease {
            url: mfg_unlocker::RELEASE.url,
            archive_sha256: &archive_sha256,
            dll_sha256: &library_sha256,
        }
        .download(&Mock {
            bytes: zip,
            resume: pause,
        })
    })?;
    assert!(call_result.busy());
    assert!(call_result.activate(PLAY, 1, None).is_err());
    assert!(call_result.activate(MFG_INSTALL, 1, None).is_err());
    assert!(call_result.activate(MFG_DOWNLOAD, 1, None).is_err());
    assert!(!root.join("bin/mfg/MFGUnlocker.dll").exists());
    let mut close = CloseGate::default();
    assert!(!close.request(&mut call_result, Action::Quit, |_| Ok(())));
    resume.send(())?;
    assert_eq!(smoke::wait(&mut call_result)?, Action::None);
    let config = saved(&call_result)?;
    assert_eq!(config.graphics.frame_generation, "2x");
    assert_eq!(config.graphics.mfg_unlocker, "auto");
    assert_eq!(call_result.pipeline.fg_backend, FgBackend::DlssStreamline);
    assert_eq!(call_result.pipeline.mfg_unlocker.effective, "on");
    assert!(
        call_result.guardrails.is_empty(),
        "{:?}",
        call_result.guardrails
    );
    assert_eq!(fs::read(root.join("bin/mfg/MFGUnlocker.dll"))?, library);
    assert_eq!(
        fs::read(root.join("RTX40MFG-UI.ini"))?,
        b"[Overlay]\r\nFirstLaunchMenuShown=1\r\n"
    );
    assert!(close.settle(&mut call_result, |_| Ok(())));
    Ok(())
}
