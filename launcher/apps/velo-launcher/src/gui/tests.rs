#[path = "combinatorial_tests.rs"]
mod combinatorial_tests;

use super::*;
use smoke::{click, fixture, frame};
use std::sync::{Mutex, atomic::AtomicBool};
use std::thread;
use velo_settings::Map;
use velo_settings_core::toml::VeloDoc;

fn app(folder: &Path) -> Result<AppState> {
    let mut fixture_result = fixture(folder, None, folder.join("art"))?;
    fixture_result.save_now("Setup complete", |c| {
        c.meta.setup_done = true;
        Ok(())
    })?;
    fixture_result.goto(Page::Home);
    fixture_result.until = 0.;
    frame(&mut fixture_result)?;
    Ok(fixture_result)
}

#[test]
fn first_person_fov_row_is_marked_experimental() {
    assert_eq!(
        ROWS[key("first_person_fov")].title,
        "First-person FOV (Experimental)"
    );
}

fn key(name: &str) -> usize {
    rows::index(name)
}

fn row_id(name: &str) -> u32 {
    ROW + key(name) as u32
}

fn show(app_state: &mut AppState, name: &str) -> Result<()> {
    app_state.focus = row_id(name);
    app_state.reveal = true;
    frame(app_state)?;
    frame(app_state)
}

fn parts(app_state: &AppState, identifier: u32) -> Vec<Part> {
    app_state
        .hits
        .iter()
        .filter(|hit| hit.node == identifier)
        .map(|hit| hit.part)
        .collect()
}

fn saved(app_state: &AppState) -> Result<VeloConfig> {
    store::load_velo(&app_state.root)
}

fn pixel(app_state: &AppState, x: f32, y: f32) -> [u8; 4] {
    let picture = app_state.software();
    let i = ((y as u32 * picture.width + x as u32) * 4) as usize;
    [
        picture.rgba[i],
        picture.rgba[i + 1],
        picture.rgba[i + 2],
        picture.rgba[i + 3],
    ]
}

fn tab_active(app_state: &AppState, number: usize) -> bool {
    // The rail marks the open page with a white bar at the tab's left edge.
    let r = shell::tab_rects(0., 0.)[number];
    let [red, green, blue, _] = pixel(app_state, r.x + 2., r.y + r.h * 0.5);
    red.min(green).min(blue) > 200
}

struct Fake {
    code: Arc<Mutex<Option<i32>>>,
    killed: Arc<AtomicBool>,
}

impl GameProcess for Fake {
    fn try_wait(&mut self) -> Result<Option<i32>> {
        Ok(*self.code.lock().unwrap())
    }
    fn kill(&mut self) -> Result<()> {
        self.killed.store(true, Ordering::SeqCst);
        *self.code.lock().unwrap() = Some(1);
        Ok(())
    }
}

fn launch(app_state: &mut AppState) -> (Arc<Mutex<Option<i32>>>, Arc<AtomicBool>) {
    let code = Arc::new(Mutex::new(None));
    let killed = Arc::new(AtomicBool::new(false));
    app_state.begin_launch(Box::new(Fake {
        code: code.clone(),
        killed: killed.clone(),
    }));
    (code, killed)
}

fn poll_now(app_state: &mut AppState) -> Result<Action> {
    if let Some(this_launch) = &mut app_state.launch {
        this_launch.next_read = Instant::now();
    }
    app_state.poll()
}

fn finish_task(app_state: &mut AppState) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while app_state.busy() {
        ensure!(Instant::now() < deadline, "Task did not finish");
        poll_now(app_state)?;
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn files_under(folder: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut located = Vec::new();
    let mut waiting = vec![folder.to_path_buf()];
    while let Some(current) = waiting.pop() {
        for record in fs::read_dir(&current)? {
            let file_path = record?.path();
            if file_path.is_dir() {
                waiting.push(file_path);
            } else {
                located.push((
                    file_path.strip_prefix(folder)?.to_path_buf(),
                    fs::read(&file_path)?,
                ));
            }
        }
    }
    located.sort();
    Ok(located)
}

#[test]
fn save_import_before_a_game_folder_infers_the_title_or_asks_for_the_game() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path().join("install");
    fs::create_dir_all(&root)?;
    let mut app_result = app(&root)?;
    fs::remove_dir_all(root.join("data"))?;
    assert_eq!(app_result.title_id(), "00000000");

    let loose = tempdir_result.path().join("loose");
    fs::create_dir_all(&loose)?;
    fs::write(loose.join("slot1.sav"), b"loose")?;
    let rejected = app_result.import_saves_from(loose).unwrap_err();
    assert_eq!(
        format!("{rejected:#}"),
        "Select your game folder first, then import saves"
    );
    assert!(!app_result.busy());
    assert!(!root.join("data").exists());

    let previous = tempdir_result.path().join("Velo-v0.6.3");
    let slot = previous.join("data/1234abcd/saves/0009000000000001");
    fs::create_dir_all(&slot)?;
    fs::write(slot.join("slot1.sav"), b"old-install")?;
    app_result.import_saves_from(previous)?;
    finish_task(&mut app_result)?;
    assert_eq!(
        files_under(&root.join("data"))?,
        [(
            PathBuf::from("1234ABCD/saves/0009000000000001/slot1.sav"),
            b"old-install".to_vec()
        )]
    );
    assert_eq!(app_result.title_id(), "1234ABCD");
    Ok(())
}

fn write_logs(root: &Path, name: &str, content: &str) -> Result<()> {
    fs::create_dir_all(root.join("logs"))?;
    fs::write(root.join("logs").join(name), content)?;
    Ok(())
}

#[test]
fn settings_tabs_and_tools_highlight_on_each_view() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    assert_eq!(TABS.len(), 9);
    for index in 0..9 {
        assert!(
            !parts(&app_result, NAV + index).is_empty(),
            "tab {index} missing"
        );
    }
    assert!(parts(&app_result, NAV + 9).is_empty());
    assert!(
        tab_active(&app_result, 0) && !tab_active(&app_result, 7) && !tab_active(&app_result, 8)
    );
    click(&mut app_result, NAV + 7)?;
    assert_eq!(app_result.page, Page::Mods);
    frame(&mut app_result)?;
    assert!(tab_active(&app_result, 7) && !tab_active(&app_result, 8));
    for (identifier, page) in [
        (NAV + 8, Page::Tools),
        (SHADERS, Page::Shader),
        (BACK, Page::Tools),
        (SAVES, Page::Saves),
        (BACK, Page::Tools),
        (HISTORY, Page::Snapshots),
        (BACK, Page::Tools),
    ] {
        click(&mut app_result, identifier)?;
        assert_eq!(app_result.page, page);
        frame(&mut app_result)?;
        assert!(tab_active(&app_result, 8), "Tools tab dark on {page:?}");
        assert!(
            !tab_active(&app_result, 0)
                && !tab_active(&app_result, 1)
                && !tab_active(&app_result, 7)
        );
    }
    for (index, page) in PAGES.iter().enumerate() {
        click(&mut app_result, NAV + index as u32)?;
        assert_eq!(app_result.page, *page);
        frame(&mut app_result)?;
        assert!(tab_active(&app_result, index));
    }
    Ok(())
}

const HASH_A: &str = "370024dc8f908449370c7dc41b9eb4fa7d3202002e6cbc29071bcbb5be347ecc";
const HASH_B: &str = "b1946ac92492d2347c6235b4d2611184b1946ac92492d2347c6235b4d2611184";

fn ship(app_state: &mut AppState, version: &str, epoch: Option<&str>, digest: Option<&str>) {
    let this_release = app_state.release.as_mut().unwrap();
    this_release.is_v07 = true;
    this_release.version = version.into();
    this_release.version_info = Some(discover::VersionManifest {
        version: version.into(),
        cache_epoch: epoch.map(Into::into),
        shader_hash: digest.map(Into::into),
        ..Default::default()
    });
    app_state.load_config();
    app_state.until = 0.;
}

fn notices(app_state: &AppState) -> Vec<String> {
    app_state
        .banners()
        .into_iter()
        .filter(|item| {
            item.buttons
                .iter()
                .any(|(identifier, _)| *identifier == UPDATE_DISMISS)
        })
        .map(|item| item.text)
        .collect()
}

fn pack(folder: &Path) -> Result<()> {
    fs::create_dir_all(folder)?;
    Ok(fs::write(folder.join("pack.data"), b"cached")?)
}

#[test]
fn same_cache_epoch_or_shader_hash_keeps_the_cache_and_says_so_once() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let cache = app_result
        .local_app_data
        .as_ref()
        .unwrap()
        .join("velo/cache-v07");
    ship(&mut app_result, "v0.7.0", Some("v070-a"), Some(HASH_A));
    assert!(notices(&app_result).is_empty() && app_result.writable() && !app_result.external);
    let metadata = saved(&app_result)?.meta;
    assert_eq!(
        (
            metadata.cache_epoch.as_str(),
            metadata.shader_hash.as_str(),
            metadata.last_version.as_str()
        ),
        ("v070-a", HASH_A, "v0.7.0")
    );
    assert_eq!(
        (
            metadata.cache_slot.as_str(),
            metadata.old_cache_dir.as_str()
        ),
        ("", "")
    );
    assert_eq!(app_result.cache_dir(), cache);
    pack(&cache)?;

    ship(&mut app_result, "v0.7.0", Some("v070-a"), Some(HASH_A));
    assert!(notices(&app_result).is_empty());

    ship(&mut app_result, "v0.7.1", Some("v070-a"), Some(HASH_B));
    let retained =
        "Updated to v0.7.1 — saves, settings, and shader cache kept (no recompile needed).";
    assert_eq!(notices(&app_result), [retained]);
    assert!(app_result.writable() && app_result.cache_dir() == cache);
    assert_eq!(saved(&app_result)?.meta.last_version, "v0.7.0");
    app_result.load_config();
    app_result.until = 0.;
    assert_eq!(notices(&app_result), [retained]);
    frame(&mut app_result)?;
    click(&mut app_result, UPDATE_DISMISS)?;
    assert!(notices(&app_result).is_empty() && !app_result.external);
    let metadata = saved(&app_result)?.meta;
    assert_eq!(
        (
            metadata.cache_epoch.as_str(),
            metadata.shader_hash.as_str(),
            metadata.last_version.as_str()
        ),
        ("v070-a", HASH_B, "v0.7.1")
    );
    app_result.load_config();
    assert!(notices(&app_result).is_empty());

    ship(&mut app_result, "v0.7.2", Some("v070-b"), Some(HASH_B));
    assert_eq!(
        notices(&app_result),
        ["Updated to v0.7.2 — saves, settings, and shader cache kept (no recompile needed)."]
    );
    assert_eq!(app_result.cache_dir(), cache);
    frame(&mut app_result)?;
    click(&mut app_result, UPDATE_DISMISS)?;
    let metadata = saved(&app_result)?.meta;
    assert_eq!(
        (metadata.cache_epoch.as_str(), metadata.cache_slot.as_str()),
        ("v070-b", "")
    );
    assert!(cache.join("pack.data").is_file() && app_result.old_cache().is_none());
    Ok(())
}

#[test]
fn memory_and_prewarm_rows_persist_all_engine_choices() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app = app(tempdir_result.path())?;
    for memory in ["on", "auto", "off"] {
        for tier in ["full", "fast", "off"] {
            app.save_now("Memory and shader prewarm", |config| {
                ROWS[key("low_memory")].set(config, memory);
                ROWS[key("prewarm_tier")].set(config, tier);
                Ok(())
            })?;
            let config = saved(&app)?;
            assert_eq!(config.graphics.low_memory, memory);
            assert_eq!(config.graphics.prewarm_tier, tier);
        }
    }
    Ok(())
}

#[test]
fn new_cache_epoch_rotates_the_default_cache_and_offers_one_click_cleanup() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let managed = app_result.local_app_data.as_ref().unwrap().join("velo");
    let previous = managed.join("cache-v07");
    let renewed = managed.join("cache-v070-b");
    ship(&mut app_result, "v0.7.0", Some("v070-a"), Some(HASH_A));
    pack(&previous)?;
    assert_eq!(app_result.cache_dir(), previous);

    ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
    let rotated = "New shader version (v070-b) — started a fresh shader cache; old cache can be cleaned up in Tools.";
    assert_eq!(notices(&app_result), [rotated]);
    assert!(app_result.writable() && !app_result.external);
    assert_eq!(app_result.cache_dir(), renewed);
    assert_eq!(app_result.old_cache(), Some(previous.clone()));
    let metadata = saved(&app_result)?.meta;
    assert_eq!(
        (
            metadata.cache_slot.as_str(),
            Path::new(&metadata.old_cache_dir),
            metadata.cache_epoch.as_str()
        ),
        ("v070-b", previous.as_path(), "v070-a")
    );
    assert_eq!(
        frontier::resolved_cache_dir(
            &app_result.root,
            &saved(&app_result)?,
            app_result.local_app_data.as_deref()
        ),
        renewed
    );
    app_result.load_config();
    app_result.until = 0.;
    assert_eq!(notices(&app_result), [rotated]);
    assert_eq!(app_result.cache_dir(), renewed);
    pack(&renewed)?;
    frame(&mut app_result)?;
    click(&mut app_result, UPDATE_DISMISS)?;
    assert!(notices(&app_result).is_empty());
    let metadata = saved(&app_result)?.meta;
    assert_eq!(
        (
            metadata.cache_epoch.as_str(),
            metadata.last_version.as_str(),
            metadata.cache_slot.as_str()
        ),
        ("v070-b", "v0.7.1", "v070-b")
    );
    app_result.load_config();
    app_result.until = 0.;
    assert!(notices(&app_result).is_empty() && app_result.cache_dir() == renewed);
    finish_carry(&mut app_result)?;

    frame(&mut app_result)?;
    click(&mut app_result, NAV + 8)?;
    frame(&mut app_result)?;
    click(&mut app_result, SHADERS)?;
    frame(&mut app_result)?;
    click(&mut app_result, OLD_CACHE)?;
    smoke::wait(&mut app_result)?;
    assert!(!previous.exists(), "old cache left behind");
    assert!(renewed.join("pack.data").is_file(), "active cache touched");
    assert!(
        saved(&app_result)?.meta.old_cache_dir.is_empty()
            && app_result.old_cache().is_none()
            && !app_result.external
    );
    frame(&mut app_result)?;
    assert!(parts(&app_result, OLD_CACHE).is_empty());
    Ok(())
}

fn rotated_slot_with_a_catalog_to_carry(
    app_state: &mut AppState,
) -> Result<(PathBuf, PathBuf, Vec<u8>)> {
    let managed = app_state.local_app_data.as_ref().unwrap().join("velo");
    let previous = managed.join("cache-v07");
    ship(app_state, "v0.7.0", Some("v070-a"), Some(HASH_A));
    pack(&previous)?;
    fs::create_dir_all(previous.join("pipelines"))?;
    let catalog = vec![0x5a; 3 << 20];
    for name in ["created-pipelines.bin", "created-shaders.bin"] {
        fs::write(previous.join("pipelines").join(name), &catalog)?;
    }
    Ok((previous, managed.join("cache-v070-b"), catalog))
}

fn slot_lock(slot: &Path) -> Result<fs::File> {
    let name = slot.file_name().unwrap().to_str().unwrap();
    Ok(fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(slot.with_file_name(format!(".{name}.catalog.lock")))?)
}

fn finish_carry(app_state: &mut AppState) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    while app_state.carry_status().is_some() {
        ensure!(Instant::now() < deadline, "carry never finished");
        app_state.poll()?;
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn carried(slot: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = match fs::read_dir(slot.join("pipelines")) {
        Ok(entries) => entries
            .map(|record| Ok(record?.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_>>()?,
        Err(_) => Vec::new(),
    };
    names.sort();
    Ok(names)
}

#[test]
fn rotation_carries_the_pipeline_catalog_in_the_background_and_reports_it() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (previous, renewed, catalog) = rotated_slot_with_a_catalog_to_carry(&mut app_result)?;
    assert!(app_result.carry_status().is_none() && !app_result.finishing());

    ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
    assert_eq!(saved(&app_result)?.meta.cache_slot, "v070-b");
    assert_eq!(app_result.cache_dir(), renewed);
    let status = app_result.carry_status().context("carry not reported")?;
    assert!(
        status.starts_with("Carrying compiled pipelines"),
        "{status}"
    );
    assert!(app_result.polling() && !app_result.busy());
    assert!(app_result.banners().iter().any(|item| item.text == status));
    for tool in [OLD_CACHE, CACHE_CLEAR] {
        assert_eq!(
            app_result.activate(tool, 1, None).unwrap_err().to_string(),
            "Wait for the shader cache carry-over to finish"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while !app_result
        .carry_status()
        .is_some_and(|status| status.ends_with('%'))
    {
        ensure!(Instant::now() < deadline, "the carry never took the slot");
        thread::sleep(Duration::from_millis(5));
    }
    let lock = slot_lock(&renewed)?;
    assert!(
        lock.try_lock().is_err(),
        "the rotated slot was saved without its carry holding the slot"
    );

    finish_carry(&mut app_result)?;
    assert!(
        app_result
            .banners()
            .iter()
            .all(|item| !item.text.starts_with("Carrying"))
    );
    lock.try_lock()
        .map_err(|_| anyhow::anyhow!("the finished carry kept the slot"))?;
    for name in ["created-pipelines.bin", "created-shaders.bin"] {
        assert_eq!(fs::read(renewed.join("pipelines").join(name))?, catalog);
        assert_eq!(fs::read(previous.join("pipelines").join(name))?, catalog);
    }
    assert_eq!(fs::read_dir(renewed.join("pipelines"))?.count(), 2);
    Ok(())
}

#[test]
fn a_carry_that_could_not_take_the_slot_runs_on_the_next_open() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (_, renewed, catalog) = rotated_slot_with_a_catalog_to_carry(&mut app_result)?;
    let playing = slot_lock(&renewed)?;
    playing.lock()?;

    ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
    assert_eq!(saved(&app_result)?.meta.cache_slot, "v070-b");
    finish_carry(&mut app_result)?;
    assert_eq!(carried(&renewed)?, [String::new(); 0]);
    drop(app_result);

    let mut reopened = fixture(
        tempdir_result.path(),
        None,
        tempdir_result.path().join("art"),
    )?;
    ship(&mut reopened, "v0.7.1", Some("v070-b"), Some(HASH_B));
    finish_carry(&mut reopened)?;
    assert_eq!(
        carried(&renewed)?,
        [String::new(); 0],
        "a carry ran under a running game"
    );
    drop(reopened);
    playing.unlock()?;

    let mut reopened = fixture(
        tempdir_result.path(),
        None,
        tempdir_result.path().join("art"),
    )?;
    ship(&mut reopened, "v0.7.1", Some("v070-b"), Some(HASH_B));
    assert!(reopened.carry_status().is_some());
    finish_carry(&mut reopened)?;
    for name in ["created-pipelines.bin", "created-shaders.bin"] {
        assert_eq!(fs::read(renewed.join("pipelines").join(name))?, catalog);
    }

    let playing = slot_lock(&renewed)?;
    playing.lock()?;
    let mut settled = fixture(
        tempdir_result.path(),
        None,
        tempdir_result.path().join("art"),
    )?;
    ship(&mut settled, "v0.7.1", Some("v070-b"), Some(HASH_B));
    finish_carry(&mut settled)?;
    playing.unlock()?;
    for name in ["created-pipelines.bin", "created-shaders.bin"] {
        assert_eq!(fs::read(renewed.join("pipelines").join(name))?, catalog);
    }
    assert_eq!(carried(&renewed)?.len(), 2);
    Ok(())
}

#[test]
fn quitting_stops_the_carry_at_once_and_the_next_open_finishes_it() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (_, renewed, catalog) = rotated_slot_with_a_catalog_to_carry(&mut app_result)?;
    ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
    assert!(app_result.carry_status().is_some());

    app_result.prepare_close();
    assert!(app_result.carry_status().is_none() && !app_result.finishing());
    let published = |slot: &Path| -> Result<Vec<String>> {
        Ok(carried(slot)?
            .into_iter()
            .filter(|name| !name.ends_with(".carrying"))
            .collect())
    };
    let at_quit = published(&renewed)?;
    slot_lock(&renewed)?
        .try_lock()
        .map_err(|_| anyhow::anyhow!("quitting kept the slot"))?;
    drop(app_result);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        published(&renewed)?,
        at_quit,
        "a stopped carry published after the launcher quit"
    );

    let mut reopened = fixture(
        tempdir_result.path(),
        None,
        tempdir_result.path().join("art"),
    )?;
    ship(&mut reopened, "v0.7.1", Some("v070-b"), Some(HASH_B));
    finish_carry(&mut reopened)?;
    for name in ["created-pipelines.bin", "created-shaders.bin"] {
        assert_eq!(fs::read(renewed.join("pipelines").join(name))?, catalog);
    }
    assert_eq!(carried(&renewed)?.len(), 2);
    Ok(())
}

#[test]
fn quitting_keeps_a_stalled_carry_and_its_slot_until_the_worker_exits() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (_, renewed, _) = rotated_slot_with_a_catalog_to_carry(&mut app_result)?;
    let playing = slot_lock(&renewed)?;
    playing.lock()?;
    ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
    finish_carry(&mut app_result)?;
    playing.unlock()?;
    let carry = frontier::CatalogCarry::pending(
        &app_result.root,
        &app_result.cfg,
        app_result.local_app_data.as_deref(),
    )
    .context("carry still pending")?;
    let (task, resume) = frontier::CarryJob::stalled(carry, Duration::from_secs(60))?;
    app_result.carry_job = Some(task);

    app_result.prepare_close();
    assert!(
        app_result.carry_status().is_some(),
        "quitting dropped a carry whose worker still owns the slot"
    );
    for tool in [OLD_CACHE, CACHE_CLEAR] {
        assert_eq!(
            app_result.activate(tool, 1, None).unwrap_err().to_string(),
            "Wait for the shader cache carry-over to finish"
        );
    }
    assert!(
        slot_lock(&renewed)?.try_lock().is_err(),
        "the slot was free while the stopped carry still ran"
    );

    resume.send(())?;
    finish_carry(&mut app_result)?;
    assert_eq!(carried(&renewed)?, [String::new(); 0]);
    slot_lock(&renewed)?
        .try_lock()
        .map_err(|_| anyhow::anyhow!("the finished carry kept the slot"))?;
    Ok(())
}

#[test]
fn quit_and_restart_wait_for_a_stalled_carry_to_release_the_slot() -> Result<()> {
    for restart in [false, true] {
        let tempdir_result = tempfile::tempdir()?;
        let mut app_result = app(tempdir_result.path())?;
        let (_, renewed, _) = rotated_slot_with_a_catalog_to_carry(&mut app_result)?;
        let playing = slot_lock(&renewed)?;
        playing.lock()?;
        ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
        finish_carry(&mut app_result)?;
        playing.unlock()?;
        let carry = frontier::CatalogCarry::pending(
            &app_result.root,
            &app_result.cfg,
            app_result.local_app_data.as_deref(),
        )
        .context("carry still pending")?;
        let (task, resume) = frontier::CarryJob::stalled(carry, Duration::from_secs(60))?;
        app_result.carry_job = Some(task);

        let executable = tempdir_result.path().join("velo-launcher.exe");
        let act = if restart {
            Action::Restart(executable.clone())
        } else {
            Action::Quit
        };
        let relaunched = std::cell::RefCell::new(Vec::new());
        let relaunch = |executable: &Path| -> Result<()> {
            let free = slot_lock(&renewed)?.try_lock().is_ok();
            relaunched.borrow_mut().push((executable.to_owned(), free));
            Ok(())
        };
        let mut gate = CloseGate::default();
        assert!(
            !gate.request(&mut app_result, act, relaunch),
            "the window closed while a stalled carry owned the slot"
        );
        assert!(gate.closing() && app_result.finishing());
        assert!(!gate.settle(&mut app_result, relaunch));
        assert!(
            relaunched.borrow().is_empty(),
            "the replacement started before the carry settled"
        );
        assert!(slot_lock(&renewed)?.try_lock().is_err());

        resume.send(())?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            app_result.poll()?;
            if gate.settle(&mut app_result, relaunch) {
                break;
            }
            ensure!(Instant::now() < deadline, "the window never closed");
            thread::sleep(Duration::from_millis(10));
        }
        let expected = if restart {
            vec![(executable, true)]
        } else {
            vec![]
        };
        assert_eq!(*relaunched.borrow(), expected);
    }
    Ok(())
}

#[test]
fn an_idle_window_closes_at_once_and_a_failed_restart_keeps_it_open() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let executable = tempdir_result.path().join("velo-launcher.exe");

    let mut gate = CloseGate::default();
    assert!(!gate.request(
        &mut app_result,
        Action::Restart(executable.clone()),
        |executable| { bail!("Updated launcher missing at {}", executable.display()) }
    ));
    assert!(!gate.closing());

    let mut spawned = None;
    assert!(CloseGate::default().request(
        &mut app_result,
        Action::Restart(executable.clone()),
        |executable| {
            spawned = Some(executable.to_owned());
            Ok(())
        }
    ));
    assert_eq!(spawned, Some(executable));
    assert!(
        CloseGate::default().request(&mut app_result, Action::Quit, |_| bail!("Quit relaunched"))
    );
    Ok(())
}

#[test]
fn clearing_the_cache_never_brings_back_a_carried_legacy_catalog() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let legacy = app_result
        .local_app_data
        .as_ref()
        .unwrap()
        .join("velo-epoch3-frontier/cache-v06");
    pack(&legacy)?;
    fs::create_dir_all(legacy.join("pipelines"))?;
    for name in ["created-pipelines.bin", "created-shaders.bin"] {
        fs::write(legacy.join("pipelines").join(name), b"v06 catalog")?;
    }
    ship(&mut app_result, "v0.7.0", Some("v070-a"), Some(HASH_A));
    assert_eq!(app_result.cache_dir(), legacy);
    ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
    finish_carry(&mut app_result)?;
    let renewed = app_result.cache_dir();
    assert_ne!(renewed, legacy);
    assert_eq!(carried(&renewed)?.len(), 2);
    assert!(
        app_result.old_cache().is_none(),
        "a v06 cache was offered for deletion"
    );

    app_result.activate(CACHE_CLEAR, 1, None)?;
    smoke::wait(&mut app_result)?;
    assert_eq!(carried(&renewed)?, [String::new(); 0]);
    assert!(saved(&app_result)?.meta.old_cache_dir.is_empty());
    drop(app_result);

    let mut reopened = fixture(
        tempdir_result.path(),
        None,
        tempdir_result.path().join("art"),
    )?;
    ship(&mut reopened, "v0.7.1", Some("v070-b"), Some(HASH_B));
    finish_carry(&mut reopened)?;
    assert_eq!(
        carried(&renewed)?,
        [String::new(); 0],
        "a cleared cache got the legacy catalog back"
    );
    assert!(legacy.join("pipelines/created-shaders.bin").is_file());
    Ok(())
}

#[test]
fn new_cache_epoch_never_moves_a_custom_cache_folder() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let custom = app_result.root.join("my shaders");
    fs::create_dir_all(&custom)?;
    ship(&mut app_result, "v0.7.0", Some("v070-a"), Some(HASH_A));
    app_result.choose_cache_dir(custom.clone())?;
    app_result.until = 0.;
    ship(&mut app_result, "v0.7.1", Some("v070-b"), Some(HASH_B));
    assert_eq!(
        notices(&app_result),
        [
            "New shader version (v070-b) — custom shader cache folder kept; shaders recompile on next launch."
        ]
    );
    assert_eq!(app_result.cache_dir(), custom);
    assert_eq!(saved(&app_result)?.meta.cache_dir, custom.to_str().unwrap());
    assert!(app_result.old_cache().is_none());
    frame(&mut app_result)?;
    click(&mut app_result, UPDATE_DISMISS)?;
    assert_eq!(saved(&app_result)?.meta.cache_dir, custom.to_str().unwrap());
    app_result.save_now("Default cache", |c| {
        c.meta.cache_dir.clear();
        Ok(())
    })?;
    assert_eq!(
        app_result.cache_dir(),
        app_result
            .local_app_data
            .as_ref()
            .unwrap()
            .join("velo/cache-v070-b")
    );
    Ok(())
}

#[test]
fn old_cache_cleanup_refuses_paths_the_launcher_does_not_own() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    ship(&mut app_result, "v0.7.0", Some("v070-a"), Some(HASH_A));
    let active = app_result.cache_dir();
    pack(&active)?;
    let outside = tempfile::tempdir()?;
    pack(&outside.path().join("cache-v07"))?;
    pack(&app_result.root.join("cache-v06"))?;
    pack(&app_result.root.join("saves"))?;
    pack(&app_result.root.join("nested/cache-v07"))?;
    for target in [
        active.clone(),
        outside.path().join("cache-v07"),
        app_result.root.join("cache-v06"),
        app_result.root.join("saves"),
        app_result.root.join("nested/cache-v07"),
        app_result.root.clone(),
    ] {
        let contents = target.to_str().unwrap().to_owned();
        app_result.save_now("Hand edit", |c| {
            c.meta.old_cache_dir = contents;
            Ok(())
        })?;
        assert!(
            app_result.old_cache().is_none(),
            "{} offered for deletion",
            target.display()
        );
        assert!(app_result.activate(OLD_CACHE, 0, None).is_err());
        assert!(target.join("pack.data").is_file() || target == app_result.root);
    }
    Ok(())
}

#[test]
fn dlc_dualsense_vodka_and_hdr_steps() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    click(&mut app_result, NAV + 6)?;
    frame(&mut app_result)?;
    for name in ["ultimate_edition", "vice_city_pack"] {
        show(&mut app_result, name)?;
        click(&mut app_result, row_id(name))?;
    }
    app_result.flush()?;
    let saved_result = saved(&app_result)?;
    assert!(saved_result.addons.ultimate_edition && saved_result.addons.vice_city_pack);
    click(&mut app_result, NAV + 3)?;
    frame(&mut app_result)?;
    show(&mut app_result, "preset")?;
    app_result.activate(row_id("preset"), 1, None)?;
    app_result.activate(row_id("preset"), 1, None)?;
    show(&mut app_result, "ds_speaker")?;
    let speaker = app_result.cfg.controls.ds_speaker;
    click(&mut app_result, row_id("ds_speaker"))?;
    app_result.flush()?;
    let saved_result = saved(&app_result)?;
    assert_eq!(saved_result.controls.preset, "vodka");
    assert_eq!(
        saved_result
            .controls
            .bindings
            .get("enter_vehicle")
            .map(String::as_str),
        Some("F")
    );
    assert_eq!(
        saved_result
            .controls
            .bindings
            .get("jump")
            .map(String::as_str),
        Some("E")
    );
    assert_eq!(
        saved_result
            .controls
            .bindings
            .get("partial_trigger")
            .map(String::as_str),
        Some("ALT")
    );
    assert_eq!(saved_result.controls.ds_speaker, !speaker);
    click(&mut app_result, NAV + 2)?;
    app_result.save_now("HDR off", |c| {
        c.display.hdr = false;
        Ok(())
    })?;
    show(&mut app_result, "hdr_peak_nits")?;
    assert!(parts(&app_result, row_id("hdr_peak_nits")).contains(&Part::SliderTrack));
    show(&mut app_result, "hdr_brightness")?;
    assert_eq!(app_result.value_label(key("hdr_brightness")), "1.00×");
    app_result.activate(row_id("hdr_brightness"), 1, None)?;
    assert_eq!(app_result.value_label(key("hdr_brightness")), "1.05×");
    Ok(())
}

struct CountingHttp(Arc<AtomicUsize>);

impl updater::HttpClient for CountingHttp {
    fn get_bytes(&self, _url: &str, _max_bytes: usize) -> Result<Vec<u8>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        bail!("offline")
    }
}

#[test]
fn recomplauncher_suppresses_the_startup_update_check() -> Result<()> {
    use std::ffi::OsStr;
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let calls = Arc::new(AtomicUsize::new(0));
    app_result.http = Arc::new(CountingHttp(calls.clone()));
    app_result.smoke = false;
    assert!(
        app_result.cfg.ui.check_updates
            && app_result.release.is_some()
            && app_result.update_job.is_none()
    );
    app_result.passive_update_check(Some(OsStr::new("1")));
    assert!(app_result.update_job.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    for allowed in [Some(OsStr::new("0")), None] {
        app_result.passive_update_check(allowed);
        let task = app_result
            .update_job
            .take()
            .context("update check did not start")?;
        assert!(task.join().unwrap().is_err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    Ok(())
}

#[test]
fn wheel_scrolls_without_leaving_pointer_mode() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    click(&mut app_result, NAV + 1)?;
    frame(&mut app_result)?;
    assert!(app_result.scroll_max > 132.);
    app_result.input(Input::Move(600., 300.))?;
    let focus = app_result.focus;
    app_result.input(Input::Wheel(-1.))?;
    assert_eq!(app_result.mode, InputMode::Pointer);
    assert_eq!(app_result.scroll, 132.);
    assert_eq!(app_result.focus, focus);
    app_result.input(Input::Wheel(3.))?;
    assert_eq!(app_result.scroll, 0.);
    assert_eq!(app_result.mode, InputMode::Pointer);
    Ok(())
}

#[test]
fn focus_reloads_external_edits_or_asks() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let outside = |heatwave: bool| -> Result<()> {
        let mut velo = store::load_velo(tempdir_result.path())?;
        velo.graphics.heatwave = heatwave;
        velo.ui.hud_specs = !velo.ui.hud_specs;
        store::save_velo(tempdir_result.path(), &velo, "outside")?;
        Ok(())
    };
    let outside_vignette = |vignette: bool, heatwave: bool| -> Result<()> {
        let mut velo = store::load_velo(tempdir_result.path())?;
        velo.graphics.vignette = vignette;
        velo.graphics.heatwave = heatwave;
        store::save_velo(tempdir_result.path(), &velo, "outside conflict")?;
        Ok(())
    };
    // 1. Idle external edit reloads cleanly.
    let earlier = app_result.cfg.graphics.heatwave;
    outside(!earlier)?;
    app_result.check_external();
    assert_eq!(app_result.cfg.graphics.heatwave, !earlier);
    assert!(!app_result.external);

    // 2. Non-conflicting external edit rebases cleanly without forcing discard/overwrite.
    app_result.edit("Vignette", |c| c.graphics.vignette = !c.graphics.vignette)?;
    let mine = app_result.cfg.graphics.vignette;
    outside(earlier)?;
    app_result.check_external();
    assert!(
        !app_result.external,
        "non-conflicting external edit must rebase cleanly"
    );
    assert_eq!(app_result.cfg.graphics.vignette, mine);
    assert_eq!(app_result.cfg.graphics.heatwave, earlier);
    app_result.flush()?;
    let merged = saved(&app_result)?;
    assert_eq!(merged.graphics.vignette, mine);
    assert_eq!(merged.graphics.heatwave, earlier);

    // 3. Conflicting external edit on the SAME key still shows Reload / Keep mine banner.
    app_result.edit("Frame rate", |c| c.display.frame_rate = 120)?;
    let mut disk = store::load_velo(tempdir_result.path())?;
    disk.display.frame_rate = 90;
    store::save_velo(tempdir_result.path(), &disk, "outside conflict")?;
    app_result.check_external();
    assert!(
        app_result.external
            && app_result.banners().iter().any(|item| item
                .buttons
                .iter()
                .any(|(identifier, _)| *identifier == EXT_RELOAD))
    );
    assert!(app_result.flush().is_err());
    app_result.activate(EXT_KEEP, 1, None)?;
    assert!(!app_result.external);
    assert_eq!(saved(&app_result)?.display.frame_rate, 120);

    app_result.edit("Frame rate", |c| c.display.frame_rate = 144)?;
    outside_vignette(!mine, !earlier)?;
    let mut disk = store::load_velo(tempdir_result.path())?;
    disk.display.frame_rate = 60;
    store::save_velo(tempdir_result.path(), &disk, "outside conflict 2")?;
    app_result.check_external();
    assert!(app_result.external);
    frame(&mut app_result)?;
    click(&mut app_result, EXT_RELOAD)?;
    assert!(!app_result.external && app_result.pending.is_none());
    assert_eq!(app_result.cfg.display.frame_rate, 60);
    assert_eq!(app_result.cfg.graphics.vignette, !mine);
    assert_eq!(app_result.cfg.graphics.heatwave, !earlier);
    Ok(())
}

#[test]
fn typed_values_commit_on_blur_tab_switch_and_play() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    click(&mut app_result, NAV + 2)?;
    frame(&mut app_result)?;
    let rate = key("frame_rate");
    app_result.typing = Some((rate, "144".into()));
    click(&mut app_result, NAV + 3)?;
    app_result.flush()?;
    assert_eq!(saved(&app_result)?.display.frame_rate, 144);
    app_result.typing = Some((rate, "0".into()));
    app_result.goto(Page::Home);
    assert_eq!(app_result.cfg.display.frame_rate, 0);
    frame(&mut app_result)?;
    click(&mut app_result, NAV + 1)?;
    app_result.typing = Some((key("extra_ids"), "ABCD1234,WXYZ9876".into()));
    frame(&mut app_result)?;
    click(&mut app_result, NAV + 0)?;
    frame(&mut app_result)?;
    app_result.typing = Some((rate, "200".into()));
    assert_eq!(click(&mut app_result, PLAY)?, Action::Play);
    let saved_result = saved(&app_result)?;
    assert_eq!(saved_result.display.frame_rate, 200);
    assert_eq!(saved_result.addons.extra_ids, vec!["ABCD1234", "WXYZ9876"]);
    Ok(())
}

#[test]
fn close_flush_logs_and_never_traps() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.edit("Vignette", |c| c.graphics.vignette = !c.graphics.vignette)?;
    let mut velo = store::load_velo(tempdir_result.path())?;
    velo.ui.hud_specs = !velo.ui.hud_specs;
    store::save_velo(tempdir_result.path(), &velo, "outside")?;
    app_result.prepare_close();
    assert!(app_result.save_error.is_some());
    assert!(
        fs::read_to_string(tempdir_result.path().join("logs/launcher.log"))
            .is_ok_and(|to_string| to_string.contains("Close: unsaved changes dropped"))
    );
    Ok(())
}

#[test]
fn launching_hides_on_window_ready_and_restores_on_exit() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (code, _) = launch(&mut app_result);
    assert_eq!(app_result.page, Page::Launching);
    frame(&mut app_result)?;
    assert!(parts(&app_result, NAV).is_empty() && !parts(&app_result, CANCEL).is_empty());
    assert!(
        app_result
            .edit("Blocked", |c| c.graphics.vignette = false)
            .is_err()
    );
    write_logs(
        tempdir_result.path(),
        "prewarm-progress.json",
        r#"{"phase":"compiling_shaders","done":5,"total":10,"message":"Pipelines"}"#,
    )?;
    assert_eq!(poll_now(&mut app_result)?, Action::None);
    let this_launch = app_result.launch.as_ref().unwrap();
    assert_eq!(this_launch.fraction(), Some(0.5));
    assert_eq!(this_launch.phase(), "Compiling shaders");
    frame(&mut app_result)?;
    write_logs(
        tempdir_result.path(),
        "prewarm-progress.json",
        r#"{"phase":"window_ready","done":10,"total":10}"#,
    )?;
    assert_eq!(poll_now(&mut app_result)?, Action::Hide);
    assert_eq!(poll_now(&mut app_result)?, Action::None);
    let mut velo = store::load_velo(tempdir_result.path())?;
    velo.graphics.heatwave = !app_result.cfg.graphics.heatwave;
    store::save_velo(tempdir_result.path(), &velo, "in game")?;
    *code.lock().unwrap() = Some(0);
    assert_eq!(poll_now(&mut app_result)?, Action::Restore);
    assert_eq!(app_result.page, Page::Home);
    assert!(app_result.launch.is_none());
    assert_eq!(app_result.cfg.graphics.heatwave, velo.graphics.heatwave);
    assert!(!app_result.external);
    Ok(())
}

#[test]
fn cancel_stops_the_supervisor() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (_, killed) = launch(&mut app_result);
    frame(&mut app_result)?;
    click(&mut app_result, CANCEL)?;
    assert!(killed.load(Ordering::SeqCst));
    assert_eq!(poll_now(&mut app_result)?, Action::Restore);
    assert_eq!(app_result.page, Page::Home);
    assert!(app_result.crash.is_none() && app_result.launch_error.is_none());
    Ok(())
}

#[test]
fn crash_page_decodes_device_removed_with_hashes() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (code, _) = launch(&mut app_result);
    let exit = 0x887A0005_u32 as i32;
    write_logs(
        tempdir_result.path(),
        "session.json",
        &format!(
            r#"{{"start":{},"exit_code":{exit},"pending":false}}"#,
            unix_now()
        ),
    )?;
    write_logs(
        tempdir_result.path(),
        "pipelines-in-flight.txt",
        "0123456789abcdef\nfedcba9876543210\n",
    )?;
    *code.lock().unwrap() = Some(exit);
    assert_eq!(poll_now(&mut app_result)?, Action::Restore);
    assert_eq!(app_result.page, Page::Crash);
    let diagnostics = app_result.crash.clone().unwrap();
    assert_eq!(diagnostics.code_hex, "0x887A0005");
    assert_eq!(diagnostics.faulting_pipelines.len(), 2);
    let fixes = app_result.crash_fixes();
    assert_eq!(
        fixes.iter().map(Fix::label).collect::<Vec<_>>(),
        [
            "Fix NVIDIA Shader Heap",
            "Skip Faulting Shader(s)",
            "Switch to x86-64-v3",
            "Clear Shader Cache",
            "Restore Last Working Settings",
            "Create Bug Report Zip",
            "Dismiss"
        ]
    );
    assert!(fixes[0].recommended(&diagnostics) && fixes[1].recommended(&diagnostics));
    assert!(!fixes[2].recommended(&diagnostics));
    frame(&mut app_result)?;
    for index in 0..fixes.len() as u32 {
        assert!(!parts(&app_result, CRASH + index).is_empty());
    }
    click(&mut app_result, CRASH + 1)?;
    assert!(
        app_result.message.contains("2 shader pipeline"),
        "{}",
        app_result.message
    );
    frame(&mut app_result)?;
    click(&mut app_result, CRASH + 6)?;
    assert_eq!(app_result.page, Page::Home);
    Ok(())
}

#[test]
fn crash_page_offers_v3_for_illegal_instruction() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let (code, _) = launch(&mut app_result);
    let exit = 0xC000001D_u32 as i32;
    write_logs(
        tempdir_result.path(),
        "session.json",
        &format!(
            r#"{{"start":{},"exit_code":{exit},"pending":false}}"#,
            unix_now()
        ),
    )?;
    *code.lock().unwrap() = Some(exit);
    poll_now(&mut app_result)?;
    assert_eq!(app_result.page, Page::Crash);
    let diagnostics = app_result.crash.clone().unwrap();
    let fixes = app_result.crash_fixes();
    assert!(!fixes.iter().any(|f| matches!(f, Fix::Skip(_))));
    let v3 = fixes.iter().position(|fix| *fix == Fix::V3).unwrap();
    assert!(fixes[v3].recommended(&diagnostics) && !fixes[0].recommended(&diagnostics));
    frame(&mut app_result)?;
    click(&mut app_result, CRASH + v3 as u32)?;
    assert!(app_result.message.contains("x86-64-v3"));
    app_result.input(Input::Key(27))?;
    assert_eq!(app_result.page, Page::Home);
    Ok(())
}

#[test]
fn launcher_failure_without_receipt_shows_banner() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    write_logs(
        tempdir_result.path(),
        "session.json",
        r#"{"start":1,"exit_code":1,"pending":false}"#,
    )?;
    write_logs(
        tempdir_result.path(),
        "play.log.err",
        "old\nCould not start the game: Select target executable\n\n",
    )?;
    let (code, _) = launch(&mut app_result);
    *code.lock().unwrap() = Some(1);
    poll_now(&mut app_result)?;
    assert_eq!(app_result.page, Page::Home);
    assert!(app_result.crash.is_none());
    let reason = app_result.launch_error.clone().unwrap();
    assert_eq!(reason, "Could not start the game: Select target executable");
    frame(&mut app_result)?;
    click(&mut app_result, LAUNCH_DISMISS)?;
    assert!(app_result.launch_error.is_none());
    Ok(())
}

#[test]
fn migration_tree_and_quarantine_banners() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.save_now("Tree", |c| {
        c.graphics.tree_tessellation_enabled = true;
        Ok(())
    })?;
    app_result.migration = Some(migrate::MigrationReport {
        migrated: true,
        tree_tess_carryover: true,
        ..Default::default()
    });
    frame(&mut app_result)?;
    let texts: Vec<_> = app_result
        .banners()
        .iter()
        .flat_map(|item| item.buttons.iter().map(|(_, t)| *t))
        .collect();
    assert!(texts.contains(&"Reset tree_tessellation_enabled to Off"));
    click(&mut app_result, TREE_FIX)?;
    assert!(!saved(&app_result)?.graphics.tree_tessellation_enabled);
    frame(&mut app_result)?;
    click(&mut app_result, MIG_DISMISS)?;
    assert!(app_result.banners().is_empty());
    let sr = tempdir_result.path().join("bin/shader-replace");
    fs::create_dir_all(&sr)?;
    fs::write(sr.join("b1.dxil"), b"old")?;
    let release = app_result.release.as_mut().unwrap();
    release.is_v07 = true;
    release.version = "v0.7.0-ux-preview".into();
    fs::write(
        sr.join("MANIFEST.json"),
        r#"{"release":"v0.7.0-ux-preview","version":"v0.7.0-ux-preview","compat_version":"v0.7.0","files":{"b1.dxil":"fixture"}}"#,
    )?;
    app_result.load_config();
    assert!(app_result.quarantine.is_none() && sr.join("b1.dxil").is_file());
    fs::write(
        sr.join("MANIFEST.json"),
        r#"{"release":"v0.6.3","files":{"b1.dxil":"fixture"}}"#,
    )?;
    app_result.load_config();
    assert_eq!(app_result.page, Page::Home);
    let notice = app_result.quarantine.clone().context("quarantine banner")?;
    assert!(!sr.join("b1.dxil").exists());
    let banner = &app_result.banners()[0];
    assert!(
        banner
            .text
            .contains(&notice.quarantined_to.display().to_string())
    );
    app_result.until = 0.;
    frame(&mut app_result)?;
    click(&mut app_result, QUAR_RESTORE)?;
    assert!(sr.join("b1.dxil").is_file() && app_result.quarantine.is_none());
    Ok(())
}

#[test]
fn update_banner_offers_preserving_update_or_download() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.version = "v0.7.0".into();
    app_result.update = Some(updater::ReleaseInfo {
        tag: "v0.7.1".into(),
        version: "0.7.1".into(),
        notes: "- Auto-updater with SHA-256 verification".into(),
        prerelease: false,
        html_url: None,
        asset_name: None,
        asset_url: None,
        asset_sha256: None,
        asset_parts: vec![],
        checksums_url: None,
        total_bytes: None,
        source: Some("github".into()),
    });
    frame(&mut app_result)?;
    assert_eq!(
        click(&mut app_result, UPDATE_OPEN)?,
        Action::Draft(format!("{RELEASES}/tag/v0.7.1"))
    );
    assert!(app_result.banners().iter().any(|item| {
        item.text.contains("v0.7.0 → v0.7.1 available")
            && item.text.contains("Auto-updater")
            && item.buttons == vec![(UPDATE_OPEN, "Release Notes"), (UPDATE_LATER, "Later")]
    }));

    app_result.update.as_mut().unwrap().asset_url = Some("https://example.invalid/velo.zip".into());
    frame(&mut app_result)?;
    assert!(app_result.banners().iter().any(|item| {
        item.buttons
            == vec![
                (UPDATE_APPLY, "Update & Restart"),
                (UPDATE_OPEN, "Release Notes"),
                (UPDATE_LATER, "Later"),
            ]
    }));

    // Clicking Later hides the Home banner for this session.
    click(&mut app_result, UPDATE_LATER)?;
    frame(&mut app_result)?;
    assert!(!app_result.banners().iter().any(|item| {
        item.buttons
            .iter()
            .any(|(identifier, _)| *identifier == UPDATE_APPLY)
    }));
    Ok(())
}

#[test]
fn setup_lists_titles_and_recommends_for_vram() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut fixture_result = fixture(
        tempdir_result.path(),
        None,
        tempdir_result.path().join("art"),
    )?;
    fixture_result.goto(Page::Setup(1));
    fixture_result.hw.dedicated_mib = Some(8 * 1024);
    frame(&mut fixture_result)?;
    assert!(!parts(&fixture_result, BROWSE).is_empty());
    click(&mut fixture_result, NEXT)?;
    assert_eq!(fixture_result.page, Page::Setup(2));
    assert_eq!(
        fixture_result.focus,
        PRESET + fixture_result.recommended() as u32
    );
    frame(&mut fixture_result)?;
    click(&mut fixture_result, NEXT)?;
    assert_eq!(fixture_result.page, Page::Setup(3));
    assert_eq!(
        fixture_result.selected(),
        Some(fixture_result.recommended())
    );
    frame(&mut fixture_result)?;
    click(&mut fixture_result, DONE)?;
    assert!(saved(&fixture_result)?.meta.setup_done && fixture_result.page == Page::Home);
    Ok(())
}

#[test]
fn tools_open_files_and_folders() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut a = app(tempdir_result.path())?;
    click(&mut a, NAV + 8)?;
    frame(&mut a)?;
    let Action::Open(file_path) = click(&mut a, VELO_FILE)? else {
        bail!("velo.toml not opened")
    };
    assert!(file_path.ends_with("velo.toml") && file_path.is_file());
    assert!(matches!(click(&mut a, LOGS)?, Action::Open(p) if p.ends_with("logs")));
    assert!(matches!(click(&mut a, DISCORD)?, Action::Draft(url) if url == DISCORD_INVITE));
    click(&mut a, SHADERS)?;
    frame(&mut a)?;
    let Action::Open(cache) = click(&mut a, CACHE_OPEN)? else {
        bail!("cache folder not opened")
    };
    assert_eq!(cache, a.cache_dir());
    Ok(())
}

#[test]
fn snapshots_show_time_and_summary_not_ids() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.preset(0)?;
    app_result.preset(4)?;
    click(&mut app_result, NAV + 8)?;
    frame(&mut app_result)?;
    click(&mut app_result, HISTORY)?;
    assert!(!app_result.snapshots.is_empty());
    frame(&mut app_result)?;
    let snapshot = app_result.snapshots[0].clone();
    assert!(!snapshot.display_time.is_empty() && !snapshot.display_time.contains(&snapshot.id));
    click(&mut app_result, RESTORE)?;
    assert!(app_result.message.contains("restored"));
    Ok(())
}

fn on_graphics(folder: &Path) -> Result<AppState> {
    let mut app_result = app(folder)?;
    click(&mut app_result, NAV + 1)?;
    frame(&mut app_result)?;
    Ok(app_result)
}

fn first_row_rect(app_state: &AppState) -> Result<(u32, Rect)> {
    let identifier = app_state.first_row();
    let this_rect = app_state
        .hits
        .iter()
        .find(|hit| hit.node == identifier && hit.part != Part::Label)
        .context("first row hit")?
        .rect;
    Ok((identifier, this_rect))
}

#[test]
fn disabled_row_click_only_focuses_and_stale_frame_is_rejected() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.save_now("HDR override", |c| {
        c.overrides
            .insert("VELO_HDR_PAPER_WHITE".into(), "203".into());
        Ok(())
    })?;
    click(&mut app_result, NAV + 2)?;
    let name = "hdr_paper_white";
    show(&mut app_result, name)?;
    let identifier = row_id(name);
    let this_rect = app_result
        .hits
        .iter()
        .find(|hit| hit.node == identifier && hit.part == Part::Label)
        .context("dimmed row label")?
        .rect;
    let (x, y) = (
        this_rect.x + this_rect.w / 2.,
        this_rect.y + this_rect.h / 2.,
    );
    let raw_bytes = fs::read(tempdir_result.path().join("velo.toml"))?;
    let snapshots = store::snapshots(tempdir_result.path())?;
    let value = ROWS[key(name)].get(&app_result.cfg);
    app_result.input(Input::Down(x, y))?;
    app_result.input(Input::Up(x, y))?;
    assert_eq!(app_result.focus, identifier);
    assert_eq!(ROWS[key(name)].get(&app_result.cfg), value);
    assert!(app_result.pending.is_none());
    assert_eq!(
        fs::read(tempdir_result.path().join("velo.toml"))?,
        raw_bytes
    );
    assert_eq!(store::snapshots(tempdir_result.path())?, snapshots);
    app_result.focus = NAV;
    app_result.hits.restamp(Default::default());
    app_result.input(Input::Move(x + 1., y))?;
    assert_eq!(app_result.focus, NAV);
    Ok(())
}

#[test]
fn stationary_mouse_does_not_steal_focus() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut on_graphics_result = on_graphics(tempdir_result.path())?;
    let (_, r) = first_row_rect(&on_graphics_result)?;
    let still = Input::Move(r.x + 3., r.y + 3.);
    on_graphics_result.input(still.clone())?;
    for input in [Input::Key(40), Input::Pad(2)] {
        on_graphics_result.input(input)?;
        let previous = (
            on_graphics_result.mode,
            on_graphics_result.focus,
            on_graphics_result.hover,
        );
        assert_ne!(on_graphics_result.mode, InputMode::Pointer);
        on_graphics_result.input(still.clone())?;
        assert_eq!(
            previous,
            (
                on_graphics_result.mode,
                on_graphics_result.focus,
                on_graphics_result.hover
            )
        );
    }
    Ok(())
}

#[test]
fn first_move_after_leave_preserves_keyboard_and_pad() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut on_graphics_result = on_graphics(tempdir_result.path())?;
    let (identifier, r) = first_row_rect(&on_graphics_result)?;
    let (x, y) = (r.x + 5., r.y + 5.);
    for input in [Input::Pad(2), Input::Key(40)] {
        on_graphics_result.clear_pointer(true);
        on_graphics_result.input(input.clone())?;
        let earlier = (
            on_graphics_result.mode,
            on_graphics_result.focus,
            on_graphics_result.hover,
        );
        on_graphics_result.input(Input::Move(x, y))?;
        assert_eq!(on_graphics_result.pointer, Some((x, y)));
        assert_eq!(
            (
                on_graphics_result.mode,
                on_graphics_result.focus,
                on_graphics_result.hover
            ),
            earlier
        );
        on_graphics_result.input(Input::Move(x + 1., y))?;
        assert_eq!(
            (on_graphics_result.mode, on_graphics_result.focus),
            (InputMode::Pointer, identifier)
        );
        on_graphics_result.clear_pointer(true);
        on_graphics_result.input(input)?;
        on_graphics_result.input(Input::Down(x, y))?;
        assert_eq!(on_graphics_result.mode, InputMode::Pointer);
        on_graphics_result.input(Input::Up(x, y))?;
        frame(&mut on_graphics_result)?;
    }
    Ok(())
}

#[test]
fn fork_without_release_is_read_only() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_state = AppState::open(
        tempdir_result.path(),
        tempdir_result.path().join("art"),
        true,
    )?;
    frame(&mut app_state)?;
    assert!(!app_state.writable());
    assert!(
        !app_state
            .hits
            .iter()
            .any(|hit| (PRESET..NAV).contains(&hit.node))
    );
    assert!(app_state.preset(3).is_err());
    assert!(!tempdir_result.path().join("velo.toml").exists());
    Ok(())
}

#[test]
fn coalesced_edits_write_one_snapshot_and_undo_restores_it() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut on_graphics_result = on_graphics(tempdir_result.path())?;
    let earlier = fs::read(tempdir_result.path().join("velo.toml"))?;
    let total = store::snapshots(tempdir_result.path())?.len();
    show(&mut on_graphics_result, "ray_reconstruction")?;
    let identifier = row_id("ray_reconstruction");
    for _ in 0..3 {
        click(&mut on_graphics_result, identifier)?;
        frame(&mut on_graphics_result)?;
    }
    assert_eq!(store::snapshots(tempdir_result.path())?.len(), total);
    on_graphics_result.pending = Some(Instant::now());
    on_graphics_result.poll()?;
    assert_eq!(store::snapshots(tempdir_result.path())?.len(), total + 1);
    assert_ne!(fs::read(tempdir_result.path().join("velo.toml"))?, earlier);
    on_graphics_result.activate(UNDO, 1, None)?;
    assert_eq!(fs::read(tempdir_result.path().join("velo.toml"))?, earlier);
    Ok(())
}

#[test]
fn probe_failure_and_steam_consent_never_block_play() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut fixture_result = fixture(
        tempdir_result.path(),
        None,
        tempdir_result.path().join("art"),
    )?;
    fixture_result.probe = Some(thread::spawn(|| bail!("Driver unavailable")));
    assert!(!fixture_result.busy());
    fixture_result.first_steam = false;
    fixture_result.goto(Page::Setup(3));
    assert_eq!(fixture_result.activate(PLAY, 1, None)?, Action::Play);
    while !fixture_result.probe.as_ref().unwrap().is_finished() {
        thread::yield_now()
    }
    fixture_result.poll()?;
    assert!(fixture_result.heap_status.contains("Driver unavailable"));
    assert!(!fixture_result.close_steam);
    fixture_result.activate(CONSENT, 1, None)?;
    assert!(fixture_result.close_steam);
    fixture_result.steam.clear();
    fixture_result.first_steam = true;
    fixture_result.goto(Page::Setup(3));
    fixture_result.activate(PLAY, 1, None)?;
    assert!(
        fixture_result.message.contains("Tools")
            && !fixture_result.first_steam
            && !fixture_result.close_steam
    );
    Ok(())
}

#[test]
fn setup_saves_resolvable_folder_or_exact_exe() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let mut fixture_result = fixture(root, None, root.join("art"))?;
    let folder = root.join("title");
    fs::create_dir(&folder)?;
    let executable = folder.join("selected.exe");
    fs::write(&executable, [])?;
    for chosen_mode in ["single", "ambiguous", "manifest"] {
        if chosen_mode == "ambiguous" {
            fs::write(folder.join("helper.exe"), [])?;
        }
        if chosen_mode == "manifest" {
            fs::write(
                folder.join("MicrosoftGame.config"),
                r#"<Game><Executable Name="selected.exe"/></Game>"#,
            )?;
        }
        let expected = if chosen_mode == "ambiguous" {
            &executable
        } else {
            &folder
        };
        fixture_result.goto(Page::Setup(1));
        fixture_result.choose(executable.clone())?;
        assert_eq!(
            PathBuf::from(saved(&fixture_result)?.meta.game_dir),
            *expected,
            "{chosen_mode}"
        );
        assert_eq!(
            fixture_result.game.as_ref(),
            Some(&executable),
            "{chosen_mode}"
        );
        fixture_result.activate(NEXT, 1, None)?;
        assert_eq!(fixture_result.page, Page::Setup(2));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn open_velo_rejects_links() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let real = tempdir_result.path().join("elsewhere.toml");
    fs::rename(tempdir_result.path().join("velo.toml"), &real)?;
    std::os::unix::fs::symlink(&real, tempdir_result.path().join("velo.toml"))?;
    app_result.goto(Page::Tools);
    assert!(app_result.activate(VELO_FILE, 1, None).is_err());
    Ok(())
}

#[test]
fn developer_mode_probe_is_read_only() {
    let chosen_mode = developer_mode();
    assert_eq!(chosen_mode, developer_mode());
    #[cfg(not(windows))]
    assert_eq!(chosen_mode, None);
}

#[test]
#[ignore = "requires verified runtime in VELO_V06_ROOT"]
fn verified_runtime_edits_and_preflight() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path();
    let source = PathBuf::from(std::env::var_os("VELO_V06_ROOT").context("v0.6.0 root")?);
    drop(fixture(root, Some(&source), root.join("art"))?);
    let mut app_state = AppState::open(root, root.join("art"), false)?;
    assert!(app_state.writable() && !app_state.smoke);
    app_state.goto(Page::Display);
    frame(&mut app_state)?;
    let slider = key("hdr_paper_white");
    app_state.save_now("HDR on", |c| {
        c.display.hdr = true;
        Ok(())
    })?;
    for _ in 0..10 {
        app_state.activate(ROW + slider as u32, 1, None)?;
    }
    app_state.flush()?;
    app_state.preflight()?;
    let lock = core::lock(root, ".launcher-start.lock")?;
    assert!(app_state.preflight().is_err());
    drop(lock);
    fs::remove_file(root.join("title.exe"))?;
    assert!(app_state.preflight().is_err() && app_state.page == Page::Setup(1));
    Ok(())
}

#[test]
fn mods_tab_dnd_gamepad_home_pill_and_crash_clean_launch() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    frame(&mut app_result)?;

    // Drop a .luau script from Home -> switches to Page::Mods and installs it asynchronously
    let discarded = tempdir_result.path().join("incoming_script.luau");
    fs::write(&discarded, b"print('dropped')\n")?;
    app_result.input(Input::DropFiles(vec![discarded]))?;
    assert_eq!(app_result.page, Page::Mods);
    smoke::wait(&mut app_result)?;
    assert!(
        tempdir_result
            .path()
            .join("bin/scripts/incoming_script.luau")
            .is_file()
    );
    assert_eq!(app_result.mod_inv.mods.len(), 1);

    // Gamepad Y opens Add Mod picker; LB/RB wraps across all 6 tabs
    assert_eq!(app_result.input(Input::Pad(32768))?, Action::PickModFiles);
    app_result.input(Input::Pad(512))?;
    assert_eq!(app_result.page, Page::Tools);
    app_result.input(Input::Pad(512))?;
    assert_eq!(app_result.page, Page::Home);
    app_result.input(Input::Pad(256))?;
    assert_eq!(app_result.page, Page::Tools);
    app_result.input(Input::Pad(256))?;
    assert_eq!(app_result.page, Page::Mods);

    // Home Clean Session pill toggles clean_launch when mods are active
    app_result.goto(Page::Home);
    frame(&mut app_result)?;
    click(&mut app_result, HOME_MODS_PILL)?;
    assert!(saved(&app_result)?.mods.clean_launch);
    frame(&mut app_result)?;
    click(&mut app_result, HOME_MODS_PILL)?;
    assert!(!saved(&app_result)?.mods.clean_launch);

    // Crash screen recommends & executes Fix::CleanLaunch when session had mods_active
    fs::create_dir_all(tempdir_result.path().join("logs"))?;
    fs::write(
        tempdir_result.path().join("logs/session.json"),
        r#"{"mods_active":true,"clean_launch":false,"exit_code":-1073741819}"#,
    )?;
    app_result.crash = Some(preflight::decode_crash(
        0xC0000005u32 as i32,
        tempdir_result.path(),
    ));
    app_result.goto(Page::Crash);
    frame(&mut app_result)?;
    assert_eq!(app_result.crash_fixes()[0], Fix::CleanLaunch);
    assert_eq!(click(&mut app_result, CRASH)?, Action::Play);
    assert!(saved(&app_result)?.mods.clean_launch);
    Ok(())
}

#[test]
fn achievements_page_navigation_settings_import_reset_and_gamepad_parity() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path().join("velo");
    let local = tempdir_result.path().join("localappdata");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&local)?;

    let mut app_result = app(&root)?;
    app_result.local_app_data = Some(local.clone());
    let thread_id = app_result.title_id();
    frame(&mut app_result)?;

    // Top bar stays strictly 6 tabs
    assert_eq!(TABS.len(), 9);

    // Home Trophy pill navigates directly to Page::Achievements
    click(&mut app_result, HOME_ACHIEVEMENTS_PILL)?;
    assert_eq!(app_result.page, Page::Achievements);
    frame(&mut app_result)?;

    // Back returns to Home; Tools button also opens Page::Achievements
    click(&mut app_result, BACK)?;
    assert_eq!(app_result.page, Page::Home);
    app_result.goto(Page::Tools);
    frame(&mut app_result)?;
    click(&mut app_result, TOOLS_ACHIEVEMENTS)?;
    assert_eq!(app_result.page, Page::Achievements);
    frame(&mut app_result)?;

    // Live [achievements] settings persist immediately to velo.toml
    click(&mut app_result, ACH_SET_ENABLED)?;
    assert!(!saved(&app_result)?.achievements.enabled);
    click(&mut app_result, ACH_SET_ENABLED)?;
    assert!(saved(&app_result)?.achievements.enabled);

    // Keyboard & Gamepad Left/Right steppers adjust Toasts, Volume, and Position
    app_result.focus = ACH_SET_TOASTS;
    app_result.input(Input::Key(39))?; // auto -> on
    assert_eq!(saved(&app_result)?.achievements.toasts, "on");
    app_result.input(Input::Pad(4))?; // D-Pad Left: on -> auto
    assert_eq!(saved(&app_result)?.achievements.toasts, "auto");

    app_result.focus = ACH_SET_VOLUME;
    app_result.input(Input::Key(39))?; // 50 -> 60
    assert_eq!(saved(&app_result)?.achievements.volume, 60);
    app_result.input(Input::Key(37))?; // 60 -> 50
    app_result.input(Input::Key(37))?; // 50 -> 40
    assert_eq!(saved(&app_result)?.achievements.volume, 40);

    app_result.focus = ACH_SET_POSITION;
    app_result.input(Input::Pad(8))?; // D-Pad Right: top_center -> bottom_center
    assert_eq!(saved(&app_result)?.achievements.position, "bottom_center");

    click(&mut app_result, ACH_SET_SOUND)?;
    assert!(!saved(&app_result)?.achievements.sound);
    click(&mut app_result, ACH_SET_HIDE_SECRETS)?;
    assert!(!saved(&app_result)?.achievements.hide_secrets);
    click(&mut app_result, ACH_SET_PROGRESS_TOASTS)?;
    assert!(saved(&app_result)?.achievements.progress_toasts);

    // Seed external progress in LarpCity achievements.txt + %LOCALAPPDATA%\ViceTrack
    fs::create_dir_all(root.join(format!("data/{thread_id}")))?;
    fs::write(
        root.join(format!("data/{thread_id}/achievements.txt")),
        "1\t100\n14\t49\n",
    )?;
    let vt = local.join("ViceTrack");
    fs::create_dir_all(&vt)?;
    fs::write(
        vt.join("progress.json"),
        r#"{"achievements":[{"id":12,"percentComplete":100,"unlockedAt":1797494400}]}"#,
    )?;

    // Trigger Import Progress via Gamepad Y shortcut
    frame(&mut app_result)?;
    app_result.input(Input::Pad(32768))?;
    smoke::wait(&mut app_result)?;
    assert_eq!(app_result.achievements.summary.base_unlocked, 2);
    assert_eq!(app_result.achievements.summary.gamerscore, 110); // ID 1 (10G) + ID 12 (100G)

    // Filter pills + keyboard Up/Down list navigation
    frame(&mut app_result)?;
    click(&mut app_result, ACH_FILTER_BASE + 1)?; // Unlocked
    assert_eq!(app_result.ach_filter, AchievementFilter::Unlocked);
    assert_eq!(app_result.filtered_achievement_indices().len(), 2);
    click(&mut app_result, ACH_FILTER_BASE)?; // All
    assert_eq!(app_result.filtered_achievement_indices().len(), 55);
    frame(&mut app_result)?;
    app_result.focus = ACH_ITEM_BASE;
    app_result.input(Input::Key(40))?; // Down -> item 1
    assert_eq!(app_result.focus, ACH_ITEM_BASE + 1);
    assert_eq!(app_result.ach_selected, 1);

    // 2-step safe Reset Progress with Esc cancel, then confirm + backup file verification
    frame(&mut app_result)?;
    click(&mut app_result, ACH_RESET)?;
    assert!(app_result.ach_reset_armed());
    assert_eq!(app_result.achievements.summary.base_unlocked, 2); // not cleared yet
    app_result.input(Input::Key(27))?; // Esc disarms instead of leaving page
    assert!(!app_result.ach_reset_armed());
    assert_eq!(app_result.page, Page::Achievements);

    click(&mut app_result, ACH_RESET)?;
    assert!(app_result.ach_reset_armed());
    frame(&mut app_result)?;
    click(&mut app_result, ACH_RESET)?;
    assert!(!app_result.ach_reset_armed());
    assert_eq!(app_result.achievements.summary.base_unlocked, 0);
    let backups: Vec<_> = fs::read_dir(root.join(format!("data/{thread_id}")))?
        .flatten()
        .filter(|item| {
            item.file_name()
                .to_string_lossy()
                .starts_with("achievements-backup-")
        })
        .collect();
    assert_eq!(backups.len(), 1, "Expected 1 backup JSON on reset");
    Ok(())
}

#[test]
fn settings_interface_achievements_toggle_persists_and_hides_home_trophy_badge() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    frame(&mut app_result)?;
    assert!(app_result.cfg.achievements.enabled);
    assert!(
        app_result
            .hits
            .iter()
            .any(|hit| hit.node == HOME_ACHIEVEMENTS_PILL),
        "Home trophy pill should be visible when achievements are enabled"
    );

    // Toggle off from Settings -> In-Game Overlay & UI ("Achievements" row)
    app_result.goto(Page::Overlay);
    frame(&mut app_result)?;
    app_result.activate(row_id("enabled"), 1, None)?;
    app_result.flush()?;
    assert!(!saved(&app_result)?.achievements.enabled);

    // Return to Home: trophy badge is hidden
    app_result.goto(Page::Home);
    frame(&mut app_result)?;
    assert!(
        !app_result
            .hits
            .iter()
            .any(|hit| hit.node == HOME_ACHIEVEMENTS_PILL),
        "Home trophy pill should be hidden when achievements are disabled"
    );

    // Toggle back on from Settings -> In-Game Overlay & UI: badge returns
    app_result.goto(Page::Overlay);
    frame(&mut app_result)?;
    app_result.activate(row_id("enabled"), 1, None)?;
    app_result.flush()?;
    assert!(saved(&app_result)?.achievements.enabled);

    app_result.goto(Page::Home);
    frame(&mut app_result)?;
    assert!(
        app_result
            .hits
            .iter()
            .any(|hit| hit.node == HOME_ACHIEVEMENTS_PILL),
        "Home trophy pill should reappear once achievements are re-enabled"
    );
    Ok(())
}

struct MapHttp(Map<Result<Vec<u8>, String>>);

impl updater::HttpClient for MapHttp {
    fn get_bytes(&self, url: &str, _max_bytes: usize) -> Result<Vec<u8>> {
        match self.0.get(url) {
            Some(Ok(b)) => Ok(b.clone()),
            Some(Err(error)) => bail!("{error}"),
            None => bail!("404 {url}"),
        }
    }
}

fn finish_update_check(app_state: &mut AppState) -> Result<()> {
    while app_state
        .update_job
        .as_ref()
        .is_some_and(|this_update_job| !this_update_job.is_finished())
    {
        thread::sleep(Duration::from_millis(5));
    }
    let _ = app_state.poll()?;
    Ok(())
}

#[test]
fn startup_update_check_silent_offline_and_tools_overlay_controls() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut a = app(tempdir_result.path())?;
    a.version = "v0.7.0".into();
    a.smoke = false;

    // 1. Offline startup check fails silently into subtle status text (no scary toast).
    a.message.clear();
    a.until = 0.;
    a.http = Arc::new(MapHttp(Map::from([
        (updater::DEFAULT_RELEASE_API.into(), Err("offline".into())),
        (
            updater::DEFAULT_FALLBACK_RELEASE_API.into(),
            Err("offline".into()),
        ),
    ])));
    a.passive_update_check(None);
    finish_update_check(&mut a)?;
    assert!(a.update.is_none());
    assert!(a.message.is_empty());
    assert_eq!(a.update_status_line(), "Offline · update check unavailable");

    // 2. Manual "Check for Updates" from Tools discovers v0.7.1 via GTA HUB fallback.
    let release_json = br#"[{
        "tag_name": "v0.7.1",
        "draft": false,
        "prerelease": false,
        "html_url": "https://mirror.velo.invalid/releases/tag/v0.7.1",
        "body": "Performance and auto-update fixes",
        "assets": [
            {"name": "Velo-v0.7.1.zip", "browser_download_url": "https://git.gtahub.st/dl/velo-071.zip"},
            {"name": "SHA256SUMS.txt", "browser_download_url": "https://git.gtahub.st/dl/SHA256SUMS.txt"}
        ]
    }]"#;
    a.http = Arc::new(MapHttp(Map::from([
        (
            updater::DEFAULT_RELEASE_API.into(),
            Err("HTTP 403 rate limit".into()),
        ),
        (
            updater::DEFAULT_FALLBACK_RELEASE_API.into(),
            Ok(release_json.to_vec()),
        ),
    ])));
    a.goto(Page::Tools);
    frame(&mut a)?;
    click(&mut a, UPDATE_CHECK)?;
    finish_update_check(&mut a)?;
    assert_eq!(
        a.update
            .as_ref()
            .map(|this_update| this_update.tag.as_str()),
        Some("v0.7.1")
    );
    assert_eq!(a.update_status_line(), "Update available (v0.7.1)");

    // 3. Overlay & UI page shows Update channel + Check on startup + Skip this version.
    a.goto(Page::PreLaunch);
    frame(&mut a)?;
    click(&mut a, UPDATE_SKIP)?;
    a.flush()?;
    assert!(a.update.is_none());
    assert_eq!(saved(&a)?.updates.skipped_version, "v0.7.1");

    // Subsequent passive startup check suppresses the skipped version.
    a.passive_update_check(None);
    finish_update_check(&mut a)?;
    assert!(a.update.is_none());
    assert!(matches!(a.update_check_state, UpdateCheckState::Skipped(_)));

    // Toggle update channel -> persists to velo.toml [updates].
    a.activate(row_id("channel"), 1, None)?;
    a.flush()?;
    assert_eq!(saved(&a)?.updates.channel, "stable");

    // Toggle check_updates off -> persists and disables startup check.
    a.activate(row_id("check_on_startup"), 1, None)?;
    a.flush()?;
    assert!(!saved(&a)?.updates.check_on_startup);
    assert!(!saved(&a)?.ui.check_updates);
    a.passive_update_check(None);
    assert!(a.update_job.is_none());
    Ok(())
}

#[test]
fn gui_update_apply_downloads_verifies_sha256_and_preserves_user_files() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.version = "v0.7.0".into();
    fs::create_dir_all(tempdir_result.path().join("saves"))?;
    fs::create_dir_all(tempdir_result.path().join("bin/dlssnr"))?;
    fs::create_dir_all(tempdir_result.path().join("mods"))?;
    fs::create_dir_all(tempdir_result.path().join("logs"))?;
    fs::write(
        tempdir_result.path().join("saves/slot0.sav"),
        b"precious-save",
    )?;
    fs::write(
        tempdir_result.path().join("bin/dlssnr/user.bin"),
        b"keep-dlssnr",
    )?;
    fs::write(tempdir_result.path().join("mods/my.asi"), b"keep-mod")?;
    fs::write(tempdir_result.path().join("logs/launcher.log"), b"keep-log")?;
    let velo_before = fs::read_to_string(tempdir_result.path().join("velo.toml"))?;

    let mut zip_buffer = std::io::Cursor::new(Vec::new());
    {
        let mut zip_writer = zip::ZipWriter::new(&mut zip_buffer);
        let opts = zip::write::SimpleFileOptions::default();
        zip_writer.start_file("Velo-v0.7.1/bin/version.json", opts)?;
        zip_writer.write_all(br#"{"version":"v0.7.1"}"#)?;
        zip_writer.start_file("Velo-v0.7.1/velo.toml", opts)?;
        zip_writer.write_all(b"OVERWRITE_ATTEMPT")?;
        zip_writer.start_file("Velo-v0.7.1/saves/slot0.sav", opts)?;
        zip_writer.write_all(b"OVERWRITE_ATTEMPT")?;
        zip_writer.start_file("Velo-v0.7.1/bin/dlssnr/user.bin", opts)?;
        zip_writer.write_all(b"OVERWRITE_ATTEMPT")?;
        zip_writer.finish()?;
    }
    let zip_bytes = zip_buffer.into_inner();
    let sha = format!("{:x}", Sha256::digest(&zip_bytes));
    let sums = format!("{sha}  Velo-v0.7.1.zip\n");

    app_result.http = Arc::new(MapHttp(Map::from([
        ("https://example.test/Velo-v0.7.1.zip".into(), Ok(zip_bytes)),
        (
            "https://example.test/SHA256SUMS.txt".into(),
            Ok(sums.into_bytes()),
        ),
    ])));
    app_result.update = Some(updater::ReleaseInfo {
        tag: "v0.7.1".into(),
        version: "0.7.1".into(),
        notes: "Fix crash".into(),
        prerelease: false,
        html_url: None,
        asset_name: Some("Velo-v0.7.1.zip".into()),
        asset_url: Some("https://example.test/Velo-v0.7.1.zip".into()),
        asset_sha256: None,
        asset_parts: vec![],
        checksums_url: Some("https://example.test/SHA256SUMS.txt".into()),
        total_bytes: None,
        source: Some("github".into()),
    });

    frame(&mut app_result)?;
    click(&mut app_result, UPDATE_APPLY)?;
    assert!(
        app_result
            .task
            .as_ref()
            .is_some_and(|this_task| this_task.update_progress.is_some())
    );
    // Paint once while update progress bar is active to validate UI packet invariants.
    frame(&mut app_result)?;
    finish_task(&mut app_result)?;

    assert!(app_result.update.is_none());
    assert_eq!(
        fs::read_to_string(tempdir_result.path().join("bin/version.json"))?,
        r#"{"version":"v0.7.1"}"#
    );
    assert_eq!(
        fs::read_to_string(tempdir_result.path().join("velo.toml"))?,
        velo_before
    );
    assert_eq!(
        fs::read(tempdir_result.path().join("saves/slot0.sav"))?,
        b"precious-save"
    );
    assert_eq!(
        fs::read(tempdir_result.path().join("bin/dlssnr/user.bin"))?,
        b"keep-dlssnr"
    );
    assert_eq!(
        fs::read(tempdir_result.path().join("mods/my.asi"))?,
        b"keep-mod"
    );
    Ok(())
}

#[test]
fn hdr_defaults_display_auto_edid_and_vanilla_without_clamping_zero() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    assert_eq!(app_result.cfg.display.hdr_tonemap, "vanilla");
    assert_eq!(app_result.cfg.display.hdr_peak_nits, 0);
    assert_eq!(app_result.cfg.display.hdr_paper_white, 203);
    assert_eq!(app_result.value_label(key("hdr_peak_nits")), "Auto (EDID)");
    assert_eq!(app_result.value_label(key("hdr_tonemap")), "Vanilla (Game)");
    assert_eq!(app_result.value_label(key("hdr_paper_white")), "203 nits");

    // Legacy "game" value also renders cleanly as Vanilla (Game).
    app_result.cfg.display.hdr_tonemap = "game".into();
    assert_eq!(app_result.value_label(key("hdr_tonemap")), "Vanilla (Game)");

    // Enable HDR, step peak up to 100 and back down to 0, save, and verify 0 persists unclamped.
    app_result.cfg.display.hdr_tonemap = "vanilla".into();
    app_result.goto(Page::Display);
    show(&mut app_result, "hdr")?;
    click(&mut app_result, row_id("hdr"))?;
    show(&mut app_result, "hdr_peak_nits")?;
    app_result.activate(row_id("hdr_peak_nits"), 1, None)?;
    assert_eq!(app_result.cfg.display.hdr_peak_nits, 1);
    assert_eq!(app_result.value_label(key("hdr_peak_nits")), "1 nits");
    app_result.activate(row_id("hdr_peak_nits"), -1, None)?;
    assert_eq!(app_result.cfg.display.hdr_peak_nits, 0);
    assert_eq!(app_result.value_label(key("hdr_peak_nits")), "Auto (EDID)");
    app_result.flush()?;
    let disk = saved(&app_result)?;
    assert_eq!(disk.display.hdr_peak_nits, 0);
    assert_eq!(disk.display.hdr_tonemap, "vanilla");
    assert_eq!(disk.display.hdr_paper_white, 203);
    Ok(())
}

#[test]
fn preset_and_external_overrides_persist_across_reopen_setup_and_saves() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.hw.dedicated_mib = Some(32 * 1024); // 5090 -> recommends High-End PC
    assert_eq!(app_result.recommended(), 4);

    // Template selection persists as a label while settings are copied into the document.
    click(&mut app_result, PRESET)?;
    assert_eq!(app_result.active_preset(), "ps5_pro");
    let mut reopened = AppState::open(
        tempdir_result.path(),
        tempdir_result.path().join("art"),
        true,
    )?;
    reopened.release = app_result.release.take();
    reopened.version = app_result.version.clone();
    reopened.banner = None;
    reopened.hw.dedicated_mib = Some(32 * 1024);
    assert_eq!(reopened.selected(), Some(0));
    assert_eq!(reopened.active_preset(), "ps5_pro");

    // Re-entering Setup ("Change game" -> Next through Setup(2)) must NOT overwrite PS5 Pro with High-End PC.
    reopened.goto(Page::Setup(1));
    frame(&mut reopened)?;
    click(&mut reopened, NEXT)?;
    assert_eq!(reopened.page, Page::Setup(2));
    assert_eq!(reopened.focus, PRESET);
    frame(&mut reopened)?;
    click(&mut reopened, NEXT)?;
    assert_eq!(reopened.page, Page::Setup(3));
    assert_eq!(reopened.active_preset(), "ps5_pro");

    // Hand-edit [overrides] externally in velo.toml, then edit a setting in launcher -> [overrides] MUST survive!
    let mut disk = store::load_velo(tempdir_result.path())?;
    disk.overrides
        .insert("VELO_TEXTURE_BIAS".into(), "nvidia".into());
    disk.overrides
        .insert("VELO_LIGHTING_SPLIT".into(), "1".into());
    fs::write(
        tempdir_result.path().join("velo.toml"),
        disk.document().to_toml(),
    )?;

    reopened.goto(Page::Display);
    frame(&mut reopened)?;
    show(&mut reopened, "hdr")?;
    click(&mut reopened, row_id("hdr"))?;
    reopened.flush()?;
    let later = store::load_velo(tempdir_result.path())?;
    assert!(later.display.hdr);
    assert_eq!(
        later.overrides.get("VELO_TEXTURE_BIAS").map(String::as_str),
        Some("nvidia")
    );
    assert_eq!(
        later
            .overrides
            .get("VELO_LIGHTING_SPLIT")
            .map(String::as_str),
        Some("1")
    );
    Ok(())
}

#[test]
fn gui_vsync_survives_reopen_edits_presets_and_a_slider_back_to_zero() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.goto(Page::Display);
    frame(&mut app_result)?;
    app_result.set_row(key("vsync"), "on")?;
    app_result.set_row(key("sync_interval"), "2")?;
    app_result.flush()?;
    assert_eq!(saved(&app_result)?.display.sync_interval, 2);
    app_result.set_row(key("sync_interval"), "0")?;
    app_result.flush()?;
    let contents = fs::read_to_string(tempdir_result.path().join("velo.toml"))?;
    assert!(!contents.contains("sync_interval"), "{contents}");
    assert!(saved(&app_result)?.display.vsync);

    let mut disk = store::load_velo(tempdir_result.path())?;
    disk.edit_document(|doc| {
        doc.set("graphics", "upscaler_mode", "balanced");
        doc.set("overrides", "VELO_TEXTURE_BIAS", "nvidia");
    });
    let damaged = format!(
        "{}\n[graphics.game]\nsync_interval = \"0\"\n",
        disk.document().to_toml()
    )
    .replace("vsync = true\n", "vsync = true\nsync_interval = 0\n");
    assert!(damaged.contains("sync_interval = 0\n"));
    fs::write(tempdir_result.path().join("velo.toml"), damaged)?;

    let mut reopened = AppState::open(
        tempdir_result.path(),
        tempdir_result.path().join("art"),
        true,
    )?;
    reopened.release = app_result.release.take();
    reopened.version = app_result.version.clone();
    reopened.banner = None;
    assert_eq!(reopened.cfg.display.sync_interval, 0);

    reopened.goto(Page::Display);
    frame(&mut reopened)?;
    show(&mut reopened, "hdr")?;
    click(&mut reopened, row_id("hdr"))?;
    reopened.flush()?;
    let contents = fs::read_to_string(tempdir_result.path().join("velo.toml"))?;
    assert!(!contents.contains("sync_interval"), "{contents}");
    let later = saved(&reopened)?;
    assert!(later.display.vsync && later.display.hdr);
    assert_eq!(later.graphics.upscaler_mode, "balanced");
    assert_eq!(later.overrides["VELO_TEXTURE_BIAS"], "nvidia");

    reopened.save_now("PS5 Pro preset", |c| c.apply_profile("ps5-pro"))?;
    let contents = fs::read_to_string(tempdir_result.path().join("velo.toml"))?;
    assert!(!contents.contains("sync_interval"), "{contents}");
    let later = saved(&reopened)?;
    assert!(later.display.vsync);
    assert_eq!(later.overrides["VELO_TEXTURE_BIAS"], "nvidia");
    Ok(())
}

#[test]
fn gui_save_import_replaces_fresh_prologue_save_with_backup() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let root = tempdir_result.path().join("install");
    let mut app_result = app(&root)?;
    let active = root.join("data/1234ABCD/saves/0009000000000001");
    fs::create_dir_all(&active)?;
    fs::write(active.join("slot0.sav"), b"fresh-prologue")?;

    let previous = tempdir_result
        .path()
        .join("old-install/data/1234ABCD/saves/0009000000000001");
    fs::create_dir_all(&previous)?;
    fs::write(previous.join("slot0.sav"), b"chapter-5-progress")?;

    app_result.import_saves_from(tempdir_result.path().join("old-install"))?;
    finish_task(&mut app_result)?;
    assert_eq!(fs::read(active.join("slot0.sav"))?, b"chapter-5-progress");
    assert!(!saves::list_backups(&root, "1234ABCD")?.is_empty());
    Ok(())
}

#[test]
fn task4_sync_interval_hdr_1nit_tonemappers_and_classic_overlay_schema() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    assert_eq!(app_result.cfg.display.sync_interval, 0);
    assert_eq!(app_result.cfg.display.hdr_paper_white, 203);
    assert_eq!(app_result.cfg.ui.perf_overlay_style, "modern");
    assert_eq!(app_result.cfg.ui.panel_corner, "top-right");
    assert!(app_result.cfg.ui.shader_toast);

    // 1. HDR 1-nit paper white stepping (203 -> 204 -> 203) and RenoDX / PsychoV choices visible.
    let tonemappers = ROWS[key("hdr_tonemap")].choices();
    for token in ["vanilla", "renodrt", "renodx", "psychov"] {
        assert!(tonemappers.iter().any(|(choice, _)| choice == token));
    }
    app_result.goto(Page::Display);
    frame(&mut app_result)?;
    show(&mut app_result, "hdr")?;
    click(&mut app_result, row_id("hdr"))?;
    app_result.activate(row_id("hdr_paper_white"), 1, None)?;
    assert_eq!(app_result.cfg.display.hdr_paper_white, 204);
    app_result.activate(row_id("hdr_paper_white"), -1, None)?;
    assert_eq!(app_result.cfg.display.hdr_paper_white, 203);
    app_result.set_row(key("hdr_tonemap"), "psychov")?;
    app_result.set_row(key("sync_interval"), "2")?;

    // 2. Classic FPS monitor style, top-center HUD corner, shader compile banner toggle.
    app_result.goto(Page::Overlay);
    frame(&mut app_result)?;
    app_result.set_row(key("perf_overlay_style"), "classic")?;
    app_result.set_row(key("panel_corner"), "top-center")?;
    app_result.set_row(key("shader_toast"), "off")?;

    // 3. DualSense +12 dB speaker gain and mute.
    app_result.goto(Page::Controls);
    frame(&mut app_result)?;
    app_result.set_row(key("ds_speaker_gain"), "12")?;
    app_result.set_row(key("ds_speaker"), "off")?;
    app_result.flush()?;

    let disk = saved(&app_result)?;
    assert_eq!(disk.display.sync_interval, 2);
    assert_eq!(disk.display.hdr_paper_white, 203);
    assert_eq!(disk.display.hdr_tonemap, "psychov");
    assert_eq!(disk.ui.perf_overlay_style, "classic");
    assert_eq!(disk.ui.panel_corner, "top-center");
    assert!(!disk.ui.shader_toast);
    assert_eq!(disk.controls.ds_speaker_gain, 12);
    assert!(!disk.controls.ds_speaker);

    let (environment, _) = frontier::v07_env(&app_result.root, &disk, &frontier::Host::default())?;
    // Menu-owned settings persist via velo.toml so F10 stays live and unlocked.
    assert!(!environment.contains_key("VELO_SYNC_INTERVAL"));
    assert!(!environment.contains_key("VELO_PERF_OVERLAY_STYLE"));
    assert!(!environment.contains_key("VELO_PANEL_CORNER"));
    assert!(!environment.contains_key("VELO_SHADER_TOAST"));
    assert!(!environment.contains_key("VELO_DS_SPEAKER"));
    assert!(!environment.contains_key("VELO_DS_SPEAKER_GAIN_DB"));
    Ok(())
}

fn override_keys_on_disk(app_state: &AppState) -> Result<Vec<String>> {
    let contents = fs::read_to_string(app_state.root.join("velo.toml"))?;
    Ok(VeloDoc::parse(&contents)
        .section("overrides")
        .map(|(lookup_key, _)| lookup_key.to_owned())
        .collect())
}

fn reopened_at_home(folder: &Path) -> Result<AppState> {
    let mut fixture_result = fixture(folder, None, folder.join("art"))?;
    fixture_result.goto(Page::Home);
    fixture_result.until = 0.;
    frame(&mut fixture_result)?;
    Ok(fixture_result)
}

#[test]
fn home_dlc_chip_click_folds_a_blocking_owned_override_into_addons() -> Result<()> {
    for (lookup_key, list, ultimate_shown, vice_city_shown, carried) in [
        (
            "VELO_OWNED",
            "9PN4LLBR8RCH, abcd1234",
            true,
            false,
            vec!["ABCD1234"],
        ),
        ("velo_owned", "", false, false, vec![]),
        ("velo_owned", "9PN4LLBR8RCH", true, false, vec![]),
        ("Velo_Owned", "9PLVSSH8849X", false, true, vec![]),
        ("VELO_OWNED", "9PLVSSH8849X,NONE", false, true, vec![]),
    ] {
        let tempdir_result = tempfile::tempdir()?;
        let mut app_result = app(tempdir_result.path())?;
        app_result.save_now("Stale override", |c| {
            c.addons.ultimate_edition = !ultimate_shown;
            c.addons.vice_city_pack = !vice_city_shown;
            c.addons.extra_ids = vec!["KEEP5678".into()];
            c.overrides.insert(lookup_key.into(), list.into());
            c.overrides
                .insert("VELO_CUSTOM_FLAG".into(), "hello".into());
            Ok(())
        })?;
        assert_eq!(
            frontier::owned_override(&saved(&app_result)?),
            Some(list),
            "{lookup_key}"
        );
        assert_eq!(
            override_keys_on_disk(&app_result)?,
            ["VELO_CUSTOM_FLAG", lookup_key]
        );
        drop(app_result);
        let mut reopened_at_home_result = reopened_at_home(tempdir_result.path())?;
        assert_eq!(
            reopened_at_home_result.home_dlc_owned(HOME_DLC_ULTIMATE),
            ultimate_shown,
            "{list}"
        );
        assert_eq!(
            reopened_at_home_result.home_dlc_owned(HOME_DLC_VICE_CITY),
            vice_city_shown,
            "{list}"
        );

        click(&mut reopened_at_home_result, HOME_DLC_VICE_CITY)?;
        assert_eq!(
            override_keys_on_disk(&reopened_at_home_result)?,
            ["VELO_CUSTOM_FLAG"],
            "{lookup_key}"
        );
        assert!(
            !fs::read_to_string(reopened_at_home_result.root.join("velo.toml"))?
                .to_ascii_lowercase()
                .contains("velo_owned"),
            "{lookup_key}"
        );
        let disk = saved(&reopened_at_home_result)?;
        assert!(frontier::owned_override(&disk).is_none(), "{list}");
        assert_eq!(disk.overrides["VELO_CUSTOM_FLAG"], "hello");
        assert_eq!(disk.overrides.len(), 1, "{list}");
        assert_eq!(disk.addons.ultimate_edition, ultimate_shown, "{list}");
        assert_eq!(disk.addons.vice_city_pack, !vice_city_shown, "{list}");
        let mut extras = vec!["KEEP5678"];
        extras.extend(&carried);
        assert_eq!(disk.addons.extra_ids, extras, "{list}");
        assert_eq!(
            reopened_at_home_result.home_dlc_owned(HOME_DLC_ULTIMATE),
            ultimate_shown,
            "{list}"
        );
        assert_eq!(
            reopened_at_home_result.home_dlc_owned(HOME_DLC_VICE_CITY),
            !vice_city_shown,
            "{list}"
        );
        let current_state = if vice_city_shown {
            "disabled"
        } else {
            "enabled"
        };
        assert_eq!(
            reopened_at_home_result.message,
            format!(
                "Vice City Pack DLC {current_state} · removed the VELO_OWNED override that was blocking your DLC choices"
            )
        );
        let (environment, _) = frontier::v07_env(
            &reopened_at_home_result.root,
            &disk,
            &frontier::Host::default(),
        )?;
        assert!(!environment.contains_key("VELO_OWNED"), "{list}");

        frame(&mut reopened_at_home_result)?;
        click(&mut reopened_at_home_result, HOME_DLC_ULTIMATE)?;
        let disk = saved(&reopened_at_home_result)?;
        assert_eq!(disk.addons.ultimate_edition, !ultimate_shown, "{list}");
        assert_eq!(disk.addons.vice_city_pack, !vice_city_shown, "{list}");
        let current_state = if ultimate_shown {
            "disabled"
        } else {
            "enabled"
        };
        assert_eq!(
            reopened_at_home_result.message,
            format!("Ultimate Edition DLC {current_state}")
        );
    }
    Ok(())
}

#[test]
fn a_built_in_dlc_listed_in_extra_ids_turns_off_from_home_and_pre_launch() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.save_now("Listed DLC", |c| {
        c.addons.extra_ids = vec!["9PLVSSH8849X".into(), "CUSTOM77".into()];
        Ok(())
    })?;
    drop(app_result);
    let mut reopened_at_home_result = reopened_at_home(tempdir_result.path())?;
    assert!(
        reopened_at_home_result.home_dlc_owned(HOME_DLC_VICE_CITY)
            && !reopened_at_home_result.cfg.addons.vice_city_pack
    );

    click(&mut reopened_at_home_result, HOME_DLC_VICE_CITY)?;
    assert_eq!(
        reopened_at_home_result.message,
        "Vice City Pack DLC disabled"
    );
    assert!(!reopened_at_home_result.home_dlc_owned(HOME_DLC_VICE_CITY));
    let disk = saved(&reopened_at_home_result)?;
    assert!(!disk.addons.vice_city_pack && !disk.addons.ultimate_edition);
    assert_eq!(disk.addons.extra_ids, ["CUSTOM77"]);
    assert_eq!(disk.owned_addon_ids(), ["CUSTOM77"]);
    assert!(
        !fs::read_to_string(reopened_at_home_result.root.join("velo.toml"))?
            .contains("9PLVSSH8849X")
    );

    frame(&mut reopened_at_home_result)?;
    click(&mut reopened_at_home_result, HOME_DLC_VICE_CITY)?;
    assert!(reopened_at_home_result.home_dlc_owned(HOME_DLC_VICE_CITY));
    let disk = saved(&reopened_at_home_result)?;
    assert!(disk.addons.vice_city_pack);
    assert_eq!(disk.addons.extra_ids, ["CUSTOM77"]);

    reopened_at_home_result.save_now("Listed DLC", |c| {
        c.addons.extra_ids = vec!["custom77, 9pn4llbr8rch".into()];
        Ok(())
    })?;
    drop(reopened_at_home_result);
    let mut reopened_at_home_result = reopened_at_home(tempdir_result.path())?;
    assert!(
        reopened_at_home_result.home_dlc_owned(HOME_DLC_ULTIMATE)
            && !reopened_at_home_result.cfg.addons.ultimate_edition
    );
    click(&mut reopened_at_home_result, NAV + 6)?;
    frame(&mut reopened_at_home_result)?;
    show(&mut reopened_at_home_result, "ultimate_edition")?;
    click(&mut reopened_at_home_result, row_id("ultimate_edition"))?;
    reopened_at_home_result.flush()?;
    let disk = saved(&reopened_at_home_result)?;
    assert!(disk.addons.ultimate_edition && disk.addons.vice_city_pack);
    assert_eq!(disk.addons.extra_ids, ["CUSTOM77"]);
    show(&mut reopened_at_home_result, "ultimate_edition")?;
    click(&mut reopened_at_home_result, row_id("ultimate_edition"))?;
    reopened_at_home_result.flush()?;
    let disk = saved(&reopened_at_home_result)?;
    assert!(!disk.addons.ultimate_edition && disk.addons.vice_city_pack);
    assert_eq!(disk.owned_addon_ids(), ["9PLVSSH8849X", "CUSTOM77"]);
    assert!(
        !fs::read_to_string(reopened_at_home_result.root.join("velo.toml"))?
            .to_ascii_uppercase()
            .contains("9PN4LLBR8RCH")
    );
    Ok(())
}

#[test]
fn home_dlc_chips_toggle_addons_and_recomplauncher_manifest_is_valid() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.goto(Page::Home);
    frame(&mut app_result)?;

    assert!(!app_result.cfg.addons.ultimate_edition);
    assert!(!app_result.cfg.addons.vice_city_pack);
    click(&mut app_result, HOME_DLC_ULTIMATE)?;
    click(&mut app_result, HOME_DLC_VICE_CITY)?;
    let disk = saved(&app_result)?;
    assert!(disk.addons.ultimate_edition);
    assert!(disk.addons.vice_city_pack);
    let owned = disk.owned_addon_ids();
    assert!(owned.contains(&velo_settings::velo_config::ADDON_ULTIMATE_EDITION.to_string()));
    assert!(owned.contains(&velo_settings::velo_config::ADDON_VICE_CITY_PACK.to_string()));

    // Verify official recomplauncher.json at workspace root (#148)
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../recomplauncher.json");
    let raw_value =
        fs::read(&manifest_path).context("recomplauncher.json missing at workspace root")?;
    let json: serde_json::Value = velo_settings::parse(&raw_value)?;
    assert_eq!(json["format"], 1);
    assert_eq!(json["repo"], "-/velo");
    assert_eq!(json["start"]["program"][0], "velo-launcher.exe");
    assert_eq!(json["start"]["args"][0], "--play");
    assert!(
        json["saves"]
            .as_array()
            .is_some_and(|array| !array.is_empty())
    );
    Ok(())
}

#[test]
fn preset_import_export_custom_exe_bypass_and_portable_cache_work_end_to_end() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    let local = tempdir_result.path().join("local-appdata");
    app_result.local_app_data = Some(local.clone());

    let source_cache = app_result.cache_dir();
    fs::create_dir_all(&source_cache)?;
    fs::write(source_cache.join("pack.data"), vec![7u8; 4096])?;
    click(&mut app_result, NAV + 8)?;
    frame(&mut app_result)?;
    assert_eq!(app_result.cache_bytes, 4096);

    click(&mut app_result, SHADERS)?;
    frame(&mut app_result)?;
    click(&mut app_result, CACHE_PORTABLE)?;
    finish_task(&mut app_result)?;
    let port = frontier::portable_cache_dir(&app_result.root, &app_result.cfg);
    assert_eq!(app_result.cache_dir(), port);
    assert!(app_result.is_portable_cache());
    assert_eq!(app_result.cache_bytes, 4096);
    assert!(port.join("pack.data").is_file());

    click(&mut app_result, BACK)?;
    frame(&mut app_result)?;
    assert_eq!(
        click(&mut app_result, PRESET_IMPORT)?,
        Action::PickPresetImport
    );
    assert_eq!(click(&mut app_result, PRESET_EXPORT)?, Action::None);
    assert!(
        fs::read_dir(tempdir_result.path())?
            .filter_map(std::result::Result::ok)
            .any(|record| {
                record
                    .file_name()
                    .to_string_lossy()
                    .starts_with("velo-preset-")
            })
    );

    let preset_path = tempdir_result.path().join("community.toml");
    fs::write(
        &preset_path,
        "
[meta]
name = 'Community'
[graphics]
upscaler = 'dlss'
ray_reconstruction = true
upscaler_mode = 'ultra-quality'
vignette = false
[raw_block]
bvh_quality = 'ultra'
",
    )?;
    app_result.import_preset_file(preset_path)?;
    assert_eq!(app_result.cfg.graphics.upscaler, "dlss-rr");
    assert_eq!(app_result.cfg.graphics.upscaler_mode, "ultra-quality");
    assert!(!app_result.cfg.graphics.vignette);
    assert_eq!(app_result.cfg.graphics.game["bvh_quality"], "ultra");

    let out_toml = tempdir_result.path().join("exported-preset.toml");
    app_result.export_preset_file(out_toml.clone())?;
    let exported = fs::read_to_string(&out_toml)?;
    assert!(exported.contains("upscaler_mode = \"ultra-quality\""));
    assert!(exported.contains("bvh_quality = \"ultra\""));
    assert!(!exported.contains("cache_dir"));

    assert!(!app_result.cfg.launcher.allow_custom_binary);
    click(&mut app_result, ALLOW_CUSTOM_EXE)?;
    assert!(app_result.cfg.launcher.allow_custom_binary);
    assert!(saved(&app_result)?.launcher.allow_custom_binary);
    assert!(
        app_result
            .banners()
            .iter()
            .any(|item| item.text.contains("Custom velo.exe bypass"))
    );
    click(&mut app_result, ALLOW_CUSTOM_EXE)?;
    assert!(!app_result.cfg.launcher.allow_custom_binary);
    Ok(())
}

#[test]
fn settings_search_bar_filters_across_sections_by_label_key_help_and_clears() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    app_result.hw.vendor = Some(0x10de);
    app_result.hw.gpu = Some("NVIDIA GeForce RTX 5090".into());
    click(&mut app_result, NAV + 1)?; // Graphics
    assert!(!app_result.raw_tweaks);
    frame(&mut app_result)?;

    // Zero-friction direct typing starts filtering and finds rows across sections (including collapsed Advanced & Display)
    for character in "vsync".chars() {
        app_result.input(Input::Char(character))?;
    }
    assert!(app_result.search_focused);
    assert_eq!(app_result.settings_search, "vsync");
    let vsync_rows: Vec<&str> = app_result
        .items()
        .into_iter()
        .filter_map(|item| match item {
            Item::Row(table_row) => Some(ROWS[table_row].key),
            _ => None,
        })
        .collect();
    assert!(vsync_rows.contains(&"vsync"), "got {vsync_rows:?}");
    frame(&mut app_result)?;

    // Clear via × button
    click(&mut app_result, SETTINGS_SEARCH_CLEAR)?;
    assert!(app_result.settings_search.is_empty());
    assert!(!app_result.search_focused);

    // Ctrl+F focuses search and filters by description/key inside collapsed Advanced
    app_result.input(Input::Search)?;
    assert!(app_result.search_focused);
    for character in "stream_budget".chars() {
        app_result.input(Input::Char(character))?;
    }
    let budget_rows: Vec<&str> = app_result
        .items()
        .into_iter()
        .filter_map(|item| match item {
            Item::Row(table_row) => Some(ROWS[table_row].key),
            _ => None,
        })
        .collect();
    assert_eq!(budget_rows, vec!["stream_budget"]);

    // Esc clears filter and unfocuses search without leaving Graphics
    app_result.input(Input::Key(27))?;
    assert_eq!(app_result.page, Page::Graphics);
    assert!(app_result.settings_search.is_empty());
    assert!(!app_result.search_focused);

    // Search by help text matches water_disturber_order (VELO_WATER_DISTURBER_ORDER)
    app_result.input(Input::Search)?;
    for character in "water disturber".chars() {
        app_result.input(Input::Char(character))?;
    }
    assert!(
        app_result
            .items()
            .contains(&Item::Row(key("water_disturber_order")))
    );
    Ok(())
}

#[test]
fn gui_update_rollback_button_restores_previous_version_and_velo_toml() -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;
    fs::create_dir_all(tempdir_result.path().join("bin"))?;
    fs::write(
        tempdir_result.path().join("bin/version.json"),
        br#"{"version":"v0.7.0"}"#,
    )?;
    fs::write(
        tempdir_result.path().join("bin/velo.exe"),
        b"old-engine-bytes",
    )?;
    let velo_before = fs::read_to_string(tempdir_result.path().join("velo.toml"))?;

    let mut zip_buffer = std::io::Cursor::new(Vec::new());
    {
        let mut zip_writer = zip::ZipWriter::new(&mut zip_buffer);
        let opts = zip::write::SimpleFileOptions::default();
        zip_writer.start_file("Velo-v0.7.1/bin/version.json", opts)?;
        zip_writer.write_all(br#"{"version":"v0.7.1"}"#)?;
        zip_writer.start_file("Velo-v0.7.1/bin/velo.exe", opts)?;
        zip_writer.write_all(b"new-engine-bytes")?;
        zip_writer.finish()?;
    }
    let zip_bytes = zip_buffer.into_inner();
    let sha = format!("{:x}", Sha256::digest(&zip_bytes));
    let sums = format!("{sha}  Velo-v0.7.1.zip\n");

    app_result.http = Arc::new(MapHttp(Map::from([
        ("https://example.test/Velo-v0.7.1.zip".into(), Ok(zip_bytes)),
        (
            "https://example.test/SHA256SUMS.txt".into(),
            Ok(sums.into_bytes()),
        ),
    ])));
    app_result.update = Some(updater::ReleaseInfo {
        tag: "v0.7.1".into(),
        version: "0.7.1".into(),
        notes: "Test release".into(),
        prerelease: false,
        html_url: None,
        asset_name: Some("Velo-v0.7.1.zip".into()),
        asset_url: Some("https://example.test/Velo-v0.7.1.zip".into()),
        asset_sha256: None,
        asset_parts: vec![],
        checksums_url: Some("https://example.test/SHA256SUMS.txt".into()),
        total_bytes: None,
        source: Some("github".into()),
    });

    frame(&mut app_result)?;
    click(&mut app_result, UPDATE_APPLY)?;
    finish_task(&mut app_result)?;
    assert_eq!(
        fs::read(tempdir_result.path().join("bin/velo.exe"))?,
        b"new-engine-bytes"
    );
    assert!(app_result.rollback.is_some());

    // Change a setting post-update, then click Roll back on Overlay page.
    app_result.save_now("Post-update tweak", |c| {
        c.display.sync_interval = 3;
        Ok(())
    })?;
    app_result.goto(Page::PreLaunch);
    frame(&mut app_result)?;
    click(&mut app_result, UPDATE_ROLLBACK)?;
    finish_task(&mut app_result)?;

    assert!(app_result.rollback.is_none());
    assert_eq!(
        fs::read(tempdir_result.path().join("bin/velo.exe"))?,
        b"old-engine-bytes"
    );
    assert_eq!(
        fs::read_to_string(tempdir_result.path().join("bin/version.json"))?,
        r#"{"version":"v0.7.0"}"#
    );
    assert_eq!(
        fs::read_to_string(tempdir_result.path().join("velo.toml"))?,
        velo_before
    );
    assert_eq!(app_result.cfg.display.sync_interval, 0);
    Ok(())
}

#[test]
fn large_pages_ui_renders_active_button_and_post_uac_states() -> Result<()> {
    let tempdir_result = tempfile::tempdir()?;
    let mut app_result = app(tempdir_result.path())?;

    // Unknown status: no button clutter on Experimental or Tools.
    app_result.large_pages = large_pages::LargePageStatus::Unknown;
    for page in [Page::Experimental, Page::Tools] {
        app_result.goto(page);
        frame(&mut app_result)?;
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == LARGE_PAGES),
            "Unknown status must not render LARGE_PAGES button on {page:?}"
        );
    }

    // Available status: subtle active status, no button.
    app_result.large_pages = large_pages::LargePageStatus::Available;
    for page in [Page::Experimental, Page::Tools] {
        app_result.goto(page);
        frame(&mut app_result)?;
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == LARGE_PAGES),
            "Available status must not render LARGE_PAGES button on {page:?}"
        );
    }

    // NeedsPrivilege status: button is rendered and hit-testable on Experimental and Tools.
    app_result.large_pages = large_pages::LargePageStatus::NeedsPrivilege;
    for page in [Page::Experimental, Page::Tools] {
        app_result.goto(page);
        frame(&mut app_result)?;
        assert!(
            app_result.hits.iter().any(|hit| hit.node == LARGE_PAGES),
            "NeedsPrivilege must render LARGE_PAGES button on {page:?}"
        );
    }

    // UAC canceled: keeps button visible and shows canceled notice.
    app_result.large_pages_note = Some(LargePageNotice::Canceled);
    app_result.goto(Page::Experimental);
    frame(&mut app_result)?;
    assert!(app_result.hits.iter().any(|hit| hit.node == LARGE_PAGES));

    // UAC succeeded (standard user): hides button and displays sign-out/reboot notice.
    app_result.large_pages_note = Some(LargePageNotice::EnabledNeedsSignOut);
    for page in [Page::Experimental, Page::Tools] {
        app_result.goto(page);
        frame(&mut app_result)?;
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == LARGE_PAGES),
            "EnabledNeedsSignOut must replace button with sign-out notice on {page:?}"
        );
    }

    // UAC-filtered local Administrator token: shows non-looping grant button before grant,
    // then replaces it with GrantedRebootAndRunAsAdmin after grant.
    app_result.large_pages = large_pages::LargePageStatus::FilteredAdminToken;
    app_result.large_pages_note = None;
    for page in [Page::Experimental, Page::Tools] {
        app_result.goto(page);
        frame(&mut app_result)?;
        assert!(
            app_result.hits.iter().any(|hit| hit.node == LARGE_PAGES),
            "FilteredAdminToken must render Grant button before grant on {page:?}"
        );
    }
    app_result.large_pages_note = Some(LargePageNotice::GrantedRebootAndRunAsAdmin);
    for page in [Page::Experimental, Page::Tools] {
        app_result.goto(page);
        frame(&mut app_result)?;
        assert!(
            !app_result.hits.iter().any(|hit| hit.node == LARGE_PAGES),
            "GrantedRebootAndRunAsAdmin must replace button with non-looping admin notice on {page:?}"
        );
    }
    Ok(())
}
