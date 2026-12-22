use super::*;
use std::env;
use std::iter;
use std::thread;
pub(super) const SPEC: OutputSpec = OutputSpec::new(1280, 800, 1);
pub(super) fn fixture(root: &Path, source: Option<&Path>, art: PathBuf) -> Result<AppState> {
    fs::create_dir_all(root.join("fake-steam/userdata/42/config"))?;
    fs::create_dir_all(root.join("bin"))?;
    fs::create_dir_all(root.join("data/1234ABCD"))?;
    fs::write(root.join("title.exe"), [])?;
    fs::write(
        root.join("options.ini"),
        b"; preserved\r\nunknown = intact\r\n",
    )?;
    fs::write(
        root.join("data/1234ABCD/settings.ini"),
        b"\xef\xbb\xbf[picture]\r\n; keep me\r\ncustom_flag = 99\r\n",
    )?;
    let load_for_result = legacy::load_for(legacy::V06)?;
    if let Some(source) = source {
        let relative = discover::verify(source)?;
        ensure!(legacy::canonical(&relative.version) == legacy::V06);
        for name in load_for_result
            .index
            .files
            .keys()
            .chain(iter::once(&"bin/version.json".into()))
        {
            if name.starts_with("bin/streamline/") {
                continue;
            }
            let src = core::inside(source, Path::new(name))?;
            let target = core::inside(root, Path::new(name))?;
            fs::create_dir_all(target.parent().unwrap())?;
            fs::copy(src, target)?;
        }
        fs::copy(
            source.join("velo-launcher.exe"),
            root.join("velo-launcher.exe"),
        )?;
    } else {
        fs::write(root.join("velo-launcher.exe"), b"fixture")?;
    }
    let mut app = AppState::open(root, art, true)?;
    if source.is_none() {
        app.version = legacy::V06.to_string();
        app.release = Some(discover::Release {
            exe: root.join("bin/velo.exe"),
            stamp: Default::default(),
            image: None,
            profile_image: None,
            hash: String::new(),
            version: app.version.clone(),
            catalog: load_for_result.catalog,
            rules: load_for_result.rules,
            paths: load_for_result.plan.paths,
            console: "series-x".into(),
            legacy: true,
            is_v07: false,
            cpu_variant: "x86-64-v3".into(),
            version_info: None,
            custom_binary_bypass: false,
        });
        app.banner = None;
        app.load_config();
    }
    ensure!(
        legacy::canonical(&app.version) == legacy::V06 && app.writable() && app.game.is_some(),
        "Fixture verification failed"
    );
    Ok(app)
}
#[cfg(test)]
pub(super) fn frame(app_state: &mut AppState) -> Result<()> {
    app_state.paint(SPEC)?;
    app_state.soft_publish();
    Ok(())
}
pub(super) fn click(app_state: &mut AppState, identifier: u32) -> Result<Action> {
    let this_rect = app_state
        .hits
        .iter()
        .find(|this_hit| this_hit.node == identifier && this_hit.part != Part::Label)
        .with_context(|| format!("Missing hit {identifier} on {:?}", app_state.page))?
        .rect;
    let (x, y) = (
        this_rect.x + this_rect.w * 0.5,
        this_rect.y + this_rect.h * 0.5,
    );
    ensure!(
        app_state
            .hits
            .test(x, y, app_state.displayed, app_state.mask)
            .is_some_and(|value| value.node == identifier),
        "Covered hit {identifier}"
    );
    app_state.input(Input::Move(x, y))?;
    app_state.input(Input::Down(x, y))?;
    app_state.input(Input::Up(x, y))
}
pub(super) fn wait(app_state: &mut AppState) -> Result<Action> {
    while app_state
        .task
        .as_ref()
        .is_some_and(|this_task| !this_task.worker.is_finished())
    {
        thread::sleep(std::time::Duration::from_millis(10))
    }
    app_state.poll()
}
fn smoke(source: &Path, output: &Path) -> Result<String> {
    let specification = if env::var("VELO_SMOKE_SIZE").as_deref() == Ok("1024x680") {
        OutputSpec::new(1024, 680, 1)
    } else {
        SPEC
    };
    let temporary = tempfile::tempdir_in(output)?;
    let root = temporary.path();
    let art = env::var_os("VELO_SMOKE_ART")
        .map(PathBuf::from)
        .unwrap_or(core::state_dir()?.join("art"));
    let dropin = source.join("bin/version.json").is_file();
    let mut fixture_result = fixture(root, dropin.then_some(source), art)?;
    if env::var_os("VELO_SMOKE_ART").is_some() {
        ensure!(
            fixture_result.art.join("launcher_hero.png").is_file()
                && fixture_result.art.join("logo.png").is_file()
        );
    }
    #[cfg(windows)]
    let mut surface = crate::window::Surface::new(true)?;
    renderer_contracts()?;
    #[allow(unused_mut)]
    let mut draw = |app_state: &mut AppState, name: &str| -> Result<()> {
        app_state.paint(specification)?;
        #[cfg(windows)]
        let img = surface.draw(app_state, !name.is_empty())?;
        #[cfg(not(windows))]
        let img = {
            app_state.soft_publish();
            (!name.is_empty()).then(|| app_state.software())
        };
        ensure!(app_state.hits.stamp() == app_state.packet.stamp());
        if !name.is_empty() {
            let img = img.context("Missing frame")?;
            ensure!(
                img.rgba.as_chunks::<4>().0.iter().any(|item| item[1] > 200),
                "Blank output"
            );
            velo_ui::soft::write_png(&img, &output.join(format!("{name}.png")))?;
        }
        Ok(())
    };
    fixture_result.goto(Page::Setup(1));
    draw(&mut fixture_result, "01_firerun")?;
    if env::var_os("VELO_SMOKE_ART").is_some() {
        ensure!(
            fixture_result.custom_art && fixture_result.logo_art,
            "Art decoding failed"
        )
    }
    fixture_result.input(Input::Pad(4096))?;
    ensure!(fixture_result.page == Page::Setup(2));
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, PRESET + 3)?;
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, NEXT)?;
    fixture_result.first_steam = true;
    draw(&mut fixture_result, "08_setup_tools")?;
    fixture_result.first_steam = false;
    click(&mut fixture_result, DONE)?;
    ensure!(fixture_result.page == Page::Home && fixture_result.cfg.meta.setup_done);
    draw(&mut fixture_result, "02_home")?;
    ensure!(fixture_result.input(Input::Key(13))? == Action::Play);
    click(&mut fixture_result, PRESET + 4)?;
    ensure!(store::load_velo(root)?.graphics.frame_generation == "2x");
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, PRESET)?;
    ensure!(fixture_result.active_preset() == "ps5_pro");
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, NAV + 1)?;
    draw(&mut fixture_result, "03_graphics")?;
    fixture_result.hw.vendor = Some(0x10de);
    fixture_result.hw.gpu_arch = Some("ada".into());
    fixture_result.save_now("Experimental latency", |config| {
        config.edit_document(|document| {
            document.set("graphics", "fg_backend", "fsr");
            document.set("graphics", "fg_multiplier", "2x");
            document.set("graphics", "latency_mode", "frame_warp");
        });
        Ok(())
    })?;
    let warp_guard = fixture_result
        .guardrails
        .iter()
        .position(|lock_guard| lock_guard.id == "frame_warp")
        .context("Frame Warp conflict missing")?;
    let button = GUARD + warp_guard as u32 * 4;
    fixture_result.reveal = true;
    fixture_result.focus = button;
    draw(&mut fixture_result, "04_graphics_warp")?;
    click(&mut fixture_result, button)?;
    ensure!(
        store::load_velo(root)?.graphics.frame_generation == "off" && fixture_result.undo.is_some()
    );
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, NAV + 5)?;
    fixture_result.focus = RAW_TOGGLE;
    fixture_result.reveal = true;
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, RAW_TOGGLE)?;
    draw(&mut fixture_result, "05_graphics_advanced")?;
    click(&mut fixture_result, NAV + 2)?;
    draw(&mut fixture_result, "06_display_hdr")?;
    let rate = rows::index("frame_rate");
    fixture_result.typing = Some((rate, "165".into()));
    fixture_result.focus = ROW + rate as u32;
    fixture_result.mode = InputMode::Keyboard;
    draw(&mut fixture_result, "09_custom_cap")?;
    fixture_result.input(Input::Key(13))?;
    fixture_result.flush()?;
    ensure!(store::load_velo(root)?.display.frame_rate == 165);
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, NAV + 3)?;
    draw(&mut fixture_result, "")?;
    // Seed mock mod inventory and exercise Page::Mods (toggle + Clean Launch)
    fs::create_dir_all(root.join("bin/scripts"))?;
    fs::create_dir_all(root.join("bin/plugins"))?;
    fs::create_dir_all(root.join("bin/mods/stream"))?;
    fs::write(root.join("bin/scripts/sprint.luau"), b"print('sprint')\n")?;
    fs::write(root.join("bin/mods/stream/car.ztd"), b"RAGE9STREAM")?;
    click(&mut fixture_result, NAV + 7)?;
    ensure!(fixture_result.page == Page::Mods);
    fixture_result.until = 0.;
    draw(&mut fixture_result, "07_mods")?;
    click(&mut fixture_result, MOD_CLEAN_LAUNCH)?;
    ensure!(store::load_velo(root)?.mods.clean_launch);
    click(&mut fixture_result, MOD_CLEAN_LAUNCH)?;
    ensure!(!store::load_velo(root)?.mods.clean_launch);
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, MOD_ITEM_BASE + 1)?;
    ensure!(root.join("bin/scripts/disabled/sprint.luau").is_file());
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, NAV + 8)?;
    ensure!(fixture_result.page == Page::Tools);
    fixture_result.until = 0.;
    draw(&mut fixture_result, "08_tools")?;
    click(&mut fixture_result, STEAM)?;
    wait(&mut fixture_result)?;
    ensure!(fixture_result.installed, "VDF verification");
    let config_folder = root.join("fake-steam/userdata/42/config");
    let raw_bytes = fs::read(config_folder.join("shortcuts.vdf"))?;
    ensure!(
        steam::VdfDoc::parse(&raw_bytes)?.encode() == raw_bytes
            && raw_bytes.windows(6).any(|pair| pair == b"--play")
    );
    let grid = config_folder.join("grid");
    ensure!(fs::read_dir(&grid)?.count() == 5);
    for file in fs::read_dir(&grid)? {
        let file = file?.path();
        let dimension = image::image_dimensions(&file)?;
        let (slot, _, _, _) = core::art::SLOTS
            .iter()
            .find(|(_, _, w, h)| (*w, *h) == dimension)
            .context("Wrong Steam slot")?;
        if fixture_result.art.join(format!("{slot}.png")).is_file() {
            ensure!(
                core::read(&file, 32 << 20)?
                    == core::art::render(
                        &[fixture_result.art.clone()],
                        slot,
                        dimension.0,
                        dimension.1
                    )?
            );
        }
    }
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, REPORT)?;
    let Action::Reveal(zip) = wait(&mut fixture_result)? else {
        bail!("Missing ZIP")
    };
    let archive = zip::ZipArchive::new(fs::File::open(&zip)?)?;
    ensure!(!archive.is_empty() && fixture_result.last_report.as_ref() == Some(&zip));
    // Seed offline achievements and exercise Tools -> Achievements -> Home -> Achievements flow
    let thread_id = fixture_result.title_id();
    let mut ach_store = achievements::AchievementStore::for_title(&thread_id);
    ach_store.merge_entry(1, 100, Some(1_797_494_400), false);
    ach_store.merge_entry(2, 100, None, true);
    ach_store.merge_entry(14, 49, None, false);
    achievements::save_store(root, &thread_id, &mut ach_store)?;
    fixture_result.refresh_achievements();
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, TOOLS_ACHIEVEMENTS)?;
    ensure!(fixture_result.page == Page::Achievements);
    fixture_result.until = 0.;
    draw(&mut fixture_result, "achievements")?;
    click(&mut fixture_result, ACH_SET_PROGRESS_TOASTS)?;
    ensure!(store::load_velo(root)?.achievements.progress_toasts);
    click(&mut fixture_result, ACH_SET_PROGRESS_TOASTS)?;
    ensure!(!store::load_velo(root)?.achievements.progress_toasts);
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, BACK)?;
    ensure!(fixture_result.page == Page::Home);
    draw(&mut fixture_result, "")?;
    click(&mut fixture_result, HOME_ACHIEVEMENTS_PILL)?;
    ensure!(fixture_result.page == Page::Achievements);
    fixture_result.crash = Some(preflight::decode_crash(0x887A0005_u32 as i32, root));
    fixture_result.goto(Page::Crash);
    draw(&mut fixture_result, "10_crash")?;
    if dropin {
        discover::verify(root)?;
    }
    #[cfg(windows)]
    let renderer = surface.name();
    #[cfg(not(windows))]
    let renderer = "soft";
    let result = format!(
        "PASS renderer={renderer} release={} verified_dropin={dropin} art={} logo={} frames={} presets=high-end,ps5-pro warp=fixed custom_cap=165 VDF={} slots=5 ZIP={} entries={} crash=0x887A0005 renderer_contracts=ok",
        fixture_result.version,
        fixture_result.custom_art,
        fixture_result.logo_art,
        fixture_result.seq,
        raw_bytes.len(),
        zip.metadata()?.len(),
        archive.len()
    );
    drop(archive);
    drop(fixture_result);
    let location = root.to_owned();
    temporary.close()?;
    ensure!(!location.exists());
    Ok(result)
}
pub fn run(source: &Path, file_path: &Path) -> Result<()> {
    core::clean(file_path)?;
    fs::create_dir_all(file_path)?;
    let result = smoke(source, file_path);
    let notice = match &result {
        Ok(this_result) => this_result.clone(),
        Err(error) => format!("FAIL {error:#}"),
    };
    core::atomic(&file_path.join("smoke.txt"), notice.as_bytes())?;
    println!("{notice}");
    result.map(|_| ())
}
#[cfg_attr(test, test)]
fn renderer_contracts() -> Result<()> {
    use velo_ui::{
        primitives::{PacketError, SLOT_ALL},
        views::{HUD_ALPHA, Scene, SceneState, build},
    };
    use velo_ui_d3d12::{
        constants::ResolveConstants,
        frame::FrameCore,
        ring::{TOTAL_BYTES, signal_after_execute},
    };
    let mut contents = TextSystem::new();
    let spec = OutputSpec::new(1920, 1080, 1);
    let mut p = FramePacket::with_capacity();
    build(
        Scene::LauncherGraphics,
        &mut p,
        &mut contents,
        spec,
        1,
        &SceneState::default(),
    )
    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    ensure!(
        p.hits()
            .test(1159., 792., p.stamp(), SLOT_ALL)
            .is_some_and(|value| value.part == Part::StepLeft)
    );
    let mut core = FrameCore::new(spec);
    let mut ring = vec![0; TOTAL_BYTES];
    ensure!(core.begin(&p, 0, u64::MAX, &mut []).is_ok());
    ensure!(
        core.uploaded(p.atlas_generation(), p.atlas_revision() - 1)
            .is_ok()
    );
    ensure!(core.begin(&p, SLOT_ALL, 0, &mut ring) == Ok(None));
    ensure!(
        core.uploaded(p.atlas_generation(), p.atlas_revision())
            .is_ok()
    );
    ensure!(matches!(
        core.begin(&p, SLOT_ALL, 0, &mut ring),
        Ok(Some(_))
    ));
    let mut attempts = 0;
    signal_after_execute(
        || {
            attempts += 1;
            attempts == 2
        },
        || {
            ensure!(core.has_pending());
            Ok::<_, anyhow::Error>(())
        },
        || anyhow::anyhow!("Device lost"),
    )?;
    ensure!(core.commit(1).is_ok() && core.displayed_hits().unwrap().0.stamp() == p.stamp());
    let mut broken = FramePacket::with_capacity();
    broken.reset(spec, 2);
    let mut painter = Painter::new(&mut broken, &mut contents);
    painter.begin_slot(SLOT_MIDDLE);
    painter.glass(
        Rect::new(2., 2., 40., 40.),
        vd::GLASS_TINT_SHEET,
        [4.; 4],
        0.,
    );
    ensure!(
        broken
            .push_quad(
                *p.quads()
                    .iter()
                    .find(|item| item.kind() == velo_ui::primitives::Kind::Glass)
                    .context("glass")?
            )
            .is_ok()
    );
    broken.finish();
    ensure!(matches!(
        broken.validate(spec),
        Err(PacketError::GlassOutside { .. })
    ));
    let resolve_constants = ResolveConstants {
        mode: 0,
        paper_white_nits: 200.,
        origin: [u32::MAX, 1],
        size: [4, 4],
        pad: [0; 2],
    };
    ensure!(!resolve_constants.fits([[4, 4], [16, 16], [16, 16]]));
    ensure!(
        HUD_ALPHA == 255
            && (vd::TEXT_SECONDARY.relative_luminance() + 0.05)
                / (vd::SURFACE_VOID.relative_luminance() + 0.05)
                >= 4.5
    );
    Ok(())
}
#[test]
fn smoke_exercises_all_destinations() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let output = folder.path().join("frames");
    run(folder.path(), &output)?;
    ensure!(
        output.join("achievements.png").is_file(),
        "Missing achievements.png"
    );
    ensure!(fs::read_dir(&output)?.count() == 13);
    Ok(())
}
/// Writes one PNG per page to `VELO_GALLERY` for looking the interface over.
#[test]
#[ignore = "writes screenshots; set VELO_GALLERY to a folder and run on request"]
fn gallery() -> Result<()> {
    let path_buffer = PathBuf::from(env::var_os("VELO_GALLERY").context("VELO_GALLERY")?);
    fs::create_dir_all(&path_buffer)?;
    let folder = tempfile::tempdir()?;
    let game = folder.path().join("Sample Game");
    fs::create_dir_all(&game)?;
    let mut fixture_result = fixture(&game, None, game.join("art"))?;
    fs::create_dir_all(game.join("bin/scripts"))?;
    fs::create_dir_all(game.join("bin/mods/stream"))?;
    fs::write(game.join("bin/scripts/sprint.luau"), b"print('sprint')\n")?;
    fs::write(game.join("bin/mods/stream/car.ztd"), b"STREAM")?;
    fixture_result.refresh_mods();
    let title = fixture_result.title_id();
    let mut store = achievements::AchievementStore::for_title(&title);
    store.merge_entry(1, 100, Some(1_797_494_400), false);
    store.merge_entry(14, 49, None, false);
    achievements::save_store(&game, &title, &mut store)?;
    fixture_result.refresh_achievements();
    let check = |contents: &str, severity, title: &str, detail: &str| preflight::HealthCheck {
        id: contents.into(),
        severity,
        title: title.into(),
        detail: detail.into(),
        action: None,
    };
    use preflight::HealthSeverity::{Ok as Fine, Tip, Warning};
    fixture_result.health = Some(preflight::HealthReport {
        checks: vec![
            check(
                "gpu",
                Fine,
                "Graphics driver",
                "Driver supports every feature.",
            ),
            check(
                "system.pagefile",
                Warning,
                "Pagefile is small",
                "Set at least 16 GB so loading does not run out of memory.",
            ),
            check(
                "windows.power_plan",
                Tip,
                "Power plan is Balanced",
                "High performance keeps frame times steadier.",
            ),
            check("disk", Fine, "Free disk space", "240 GB free."),
        ],
        ..Default::default()
    });
    let pages = [
        ("setup_1", Page::Setup(1)),
        ("setup_2", Page::Setup(2)),
        ("setup_3", Page::Setup(3)),
        ("home", Page::Home),
        ("graphics", Page::Graphics),
        ("display", Page::Display),
        ("controls", Page::Controls),
        ("overlay", Page::Overlay),
        ("experimental", Page::Experimental),
        ("prelaunch", Page::PreLaunch),
        ("mods", Page::Mods),
        ("tools", Page::Tools),
        ("achievements", Page::Achievements),
        ("shader", Page::Shader),
        ("saves", Page::Saves),
        ("snapshots", Page::Snapshots),
        ("launching", Page::Launching),
        ("crash", Page::Crash),
    ];
    fixture_result.crash = Some(preflight::decode_crash(0x887A0005_u32 as i32, &game));
    let (w, h) = match env::var("VELO_SMOKE_SIZE").as_deref() {
        Ok("1024x680") => (1024, 680),
        Ok("1920x1080") => (1920, 1080),
        _ => (1280, 800),
    };
    for (name, page) in pages {
        fixture_result.goto(page);
        fixture_result.until = 0.;
        fixture_result.paint(OutputSpec::new(w, h, 1))?;
        fixture_result.soft_publish();
        velo_ui::soft::write_png(
            &fixture_result.software(),
            &path_buffer.join(format!("{name}_{w}.png")),
        )?;
    }
    Ok(())
}

#[test]
fn idle_title_fixture() {
    if env::var_os("VELO_IDLE_FIXTURE").is_some() {
        std::io::stdin().read_line(&mut String::new()).unwrap();
    }
}

#[test]
fn mods_page_smoke_1280_and_1024_has_zero_covered_hits() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut fixture_result = fixture(root, None, root.join("art"))?;
    fs::create_dir_all(root.join("bin/scripts"))?;
    fs::create_dir_all(root.join("bin/plugins"))?;
    fs::create_dir_all(root.join("bin/mods/stream"))?;
    fs::write(root.join("bin/scripts/nofilter.luau"), b"print('ok')\n")?;
    fs::write(root.join("bin/mods/stream/custom.ztd"), b"STREAM")?;
    fixture_result.goto(Page::Mods);
    for (w, h) in [(1280, 800), (1024, 680)] {
        let specification = OutputSpec::new(w, h, 1);
        fixture_result.paint(specification)?;
        fixture_result.soft_publish();
        let hits: Vec<_> = fixture_result
            .hits
            .iter()
            .filter(|hit| hit.part != Part::Label && hit.slot & fixture_result.mask != 0)
            .copied()
            .collect();
        ensure!(!hits.is_empty(), "No hits on Page::Mods at {w}x{h}");
        for hit in hits {
            let cx = hit.rect.x + hit.rect.w * 0.5;
            let cy = hit.rect.y + hit.rect.h * 0.5;
            ensure!(
                hit.clip.contains(cx, cy),
                "Clipped hit {} ({:?}) at {w}x{h}",
                hit.node,
                hit.part
            );
            let actual =
                fixture_result
                    .hits
                    .test(cx, cy, fixture_result.displayed, fixture_result.mask);
            ensure!(
                actual.is_some_and(
                    |this_actual| this_actual.node == hit.node && this_actual.part == hit.part
                ),
                "Covered or overlapping hit {} ({:?}) at {w}x{h}: got {:?}",
                hit.node,
                hit.part,
                actual
            );
        }
    }
    // Now also verify active VISE state (Master toggle, Trainer Menu toggle, Rollback, Conflicts)
    fixture_result.mod_inv.vise = mods::ViseStatus::Active {
        version: "0.8.0".into(),
    };
    fixture_result.mod_inv.vise_menu_enabled = Some(true);
    fixture_result.mod_inv.vise_rollback_version = Some("0.7.1".into());
    fixture_result.mod_inv.conflicts.push(mods::ModConflict {
        id: "mods.vise_mnk_collision".into(),
        kind: mods::ConflictKind::ViseMnkCollision,
        severity: mods::ConflictSeverity::Warning,
        title: "vise-mnk.asi conflicts with Velo KB&M".into(),
        detail: "Disable vise-mnk.asi to avoid double input.".into(),
        fix_label: Some("Disable vise-mnk.asi".into()),
        fix: Some(mods::ConflictFix::DisableViseMnk),
        related_mod_id: None,
    });
    for (w, h) in [(1280, 800), (1024, 680)] {
        let specification = OutputSpec::new(w, h, 1);
        fixture_result.paint(specification)?;
        fixture_result.soft_publish();
        for hit in fixture_result
            .hits
            .iter()
            .filter(|hit| hit.part != Part::Label && hit.slot & fixture_result.mask != 0)
        {
            let cx = hit.rect.x + hit.rect.w * 0.5;
            let cy = hit.rect.y + hit.rect.h * 0.5;
            ensure!(
                hit.clip.contains(cx, cy),
                "Clipped hit {} at {w}x{h}",
                hit.node
            );
            let actual =
                fixture_result
                    .hits
                    .test(cx, cy, fixture_result.displayed, fixture_result.mask);
            ensure!(
                actual.is_some_and(
                    |this_actual| this_actual.node == hit.node && this_actual.part == hit.part
                ),
                "Covered hit {} ({:?}) at {w}x{h}: got {:?}",
                hit.node,
                hit.part,
                actual
            );
        }
    }
    Ok(())
}

#[test]
fn achievements_page_smoke_1280_and_1024_has_zero_covered_hits() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let root = folder.path();
    let mut fixture_result = fixture(root, None, root.join("art"))?;
    let thread_id = fixture_result.title_id();

    let mut current_state = achievements::AchievementStore::for_title(&thread_id);
    current_state.merge_entry(1, 100, Some(1_797_494_400), false);
    current_state.merge_entry(2, 100, None, true);
    current_state.merge_entry(14, 49, None, false);
    current_state.merge_entry(41, 65, None, false);
    achievements::save_store(root, &thread_id, &mut current_state)?;

    // Also add an external achievement DLL so the Auto-yield status badge renders
    fs::create_dir_all(root.join("mods"))?;
    let mut pe = vec![0u8; 0x200];
    pe[0] = b'M';
    pe[1] = b'Z';
    pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
    pe[0x96..0x98].copy_from_slice(&0x2000u16.to_le_bytes());
    fs::write(root.join("mods/Achievements.dll"), &pe)?;

    fixture_result.refresh_mods();
    fixture_result.refresh_achievements();
    assert!(achievements::detect_external_achievement_mod(&fixture_result.mod_inv).is_some());

    let verify_hits =
        |app: &mut AppState, w: u32, number: u32, png_path: Option<&Path>| -> Result<()> {
            let specification = OutputSpec::new(w, number, 1);
            app.paint(specification)?;
            app.soft_publish();
            if let Some(output) = png_path {
                let img = app.software();
                ensure!(img.width == w && img.height == number);
                image::RgbaImage::from_raw(img.width, img.height, img.rgba)
                    .context("software image")?
                    .save(output)?;
            }
            let hits: Vec<_> = app
                .hits
                .iter()
                .filter(|hit| hit.part != Part::Label && hit.slot & app.mask != 0)
                .copied()
                .collect();
            ensure!(
                !hits.is_empty(),
                "No hits on {:?} at {w}x{number}",
                app.page
            );
            for hit in hits {
                let cx = hit.rect.x + hit.rect.w * 0.5;
                let cy = hit.rect.y + hit.rect.h * 0.5;
                ensure!(
                    hit.clip.contains(cx, cy),
                    "Clipped hit {} ({:?}) on {:?} at {w}x{number}",
                    hit.node,
                    hit.part,
                    app.page
                );
                let actual = app.hits.test(cx, cy, app.displayed, app.mask);
                ensure!(
                    actual
                        .is_some_and(|this_actual| this_actual.node == hit.node
                            && this_actual.part == hit.part),
                    "Covered or overlapping hit {} ({:?}) on {:?} at {w}x{number}: got {:?}",
                    hit.node,
                    hit.part,
                    app.page,
                    actual
                );
            }
            Ok(())
        };

    // Verify Home Trophy pill & Tools Achievements button at both 1280x800 and 1024x680
    for page in [Page::Home, Page::Tools] {
        fixture_result.goto(page);
        for (w, h) in [(1280, 800), (1024, 680)] {
            verify_hits(&mut fixture_result, w, h, None)?;
        }
    }

    // Verify Page::Achievements at 1280x800 & 1024x680 (and render achievements.png)
    let png_folder = tempfile::tempdir()?;
    fixture_result.goto(Page::Achievements);
    for (w, h) in [(1280, 800), (1024, 680)] {
        let out_png = png_folder.path().join(format!("{w}x{h}_achievements.png"));
        verify_hits(&mut fixture_result, w, h, Some(&out_png))?;
        ensure!(out_png.is_file() && fs::metadata(&out_png)?.len() > 1024);
    }

    // Verify scrolled mid-list, revealed secrets, Locked filter, and armed Reset confirm
    fixture_result.scroll = 265.;
    fixture_result.cfg.achievements.hide_secrets = false;
    fixture_result.ach_reset_arm = Some(Instant::now() + Duration::from_secs(5));
    for (w, h) in [(1280, 800), (1024, 680)] {
        verify_hits(&mut fixture_result, w, h, None)?;
    }
    fixture_result.ach_filter = AchievementFilter::Unlocked;
    fixture_result.scroll = 0.;
    for (w, h) in [(1280, 800), (1024, 680)] {
        verify_hits(&mut fixture_result, w, h, None)?;
    }
    Ok(())
}
