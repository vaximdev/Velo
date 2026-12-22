use super::*;
use std::env;
use std::thread::Builder;
use std::{ffi::OsStr, sync::atomic::AtomicBool, thread::JoinHandle, time::Duration};

const OLD: &str = "cache-w5-experimental";
const CURRENT: &str = "cache-v06";
const KEY: &str = "VELO_CACHE_DIR";

pub(super) fn real_directory(file_path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(file_path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.is_dir() && !metadata.is_symlink()
}

fn eligible(release: &discover::Release) -> bool {
    release.legacy
        && legacy::canonical(&release.version) == legacy::V06
        && release
            .paths
            .get(KEY)
            .is_some_and(|file_path| file_path == CURRENT)
}

fn check(root: &Path) -> Result<()> {
    ensure!(real_directory(root), "Unsafe install directory");
    ensure!(
        !frontier::env_file(root)?.contains_key(KEY) && env::var_os(KEY).is_none(),
        "Cache override in use"
    );
    core::inside(root, Path::new(CURRENT))?;
    Ok(())
}

fn allowed(name: &OsStr, depth: usize, cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "Scan cancelled");
    ensure!(
        depth < 64 && !name.eq_ignore_ascii_case("cache") && !name.eq_ignore_ascii_case(CURRENT),
        "Unexpected cache entry"
    );
    Ok(())
}

#[cfg(unix)]
fn walk(root: &Path, delete: bool, cancel: &AtomicBool) -> Result<u64> {
    use rustix::fs::{self as at, AtFlags, Dir, Mode, OFlags};
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    const FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::CLOEXEC)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK);
    fn visit(
        parent: &fs::File,
        name: &OsStr,
        depth: usize,
        delete: bool,
        cancel: &AtomicBool,
    ) -> Result<u64> {
        allowed(name, depth, cancel)?;
        #[cfg(target_os = "linux")]
        let child: fs::File = at::openat2(
            parent,
            name,
            FLAGS,
            Mode::empty(),
            at::ResolveFlags::NO_XDEV | at::ResolveFlags::BENEATH | at::ResolveFlags::NO_SYMLINKS,
        )?
        .into();
        #[cfg(not(target_os = "linux"))]
        let child: fs::File = at::openat(parent, name, FLAGS, Mode::empty())?.into();
        let details = child.metadata()?;
        ensure!(
            details.dev() == parent.metadata()?.dev(),
            "Mounted cache entry"
        );
        let mut raw_bytes = 0u64;
        if details.is_dir() {
            for record in Dir::read_from(&child)? {
                let record = record?;
                let raw = record.file_name().to_bytes();
                if matches!(raw, b"." | b"..") {
                    continue;
                }
                raw_bytes = raw_bytes
                    .checked_add(visit(
                        &child,
                        OsStr::from_bytes(raw),
                        depth + 1,
                        delete,
                        cancel,
                    )?)
                    .context("Cache size overflow")?;
            }
        } else {
            ensure!(
                depth > 0 && details.is_file() && details.nlink() == 1,
                "Unexpected cache entry"
            );
            raw_bytes = details.len();
        }
        if delete {
            let current_time = at::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
            ensure!(
                current_time.st_ino == details.ino() && current_time.st_dev == details.dev(),
                "Cache changed"
            );
            at::unlinkat(
                parent,
                name,
                if details.is_dir() {
                    AtFlags::REMOVEDIR
                } else {
                    AtFlags::empty()
                },
            )?;
        }
        Ok(raw_bytes)
    }
    let file: fs::File = at::open(root, FLAGS | OFlags::DIRECTORY, Mode::empty())?.into();
    visit(&file, OsStr::new(OLD), 0, delete, cancel)
}

#[cfg(windows)]
fn walk(root: &Path, delete: bool, cancel: &AtomicBool) -> Result<u64> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};
    fn pin(file_path: &Path, delete: bool) -> Result<(fs::File, BY_HANDLE_FILE_INFORMATION)> {
        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0 | if delete { DELETE.0 } else { 0 })
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(file_path)?;
        let mut details = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut details)? };
        ensure!(
            details.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
            "Cache reparse point"
        );
        Ok((file, details))
    }
    fn visit(file_path: &Path, depth: usize, delete: bool, cancel: &AtomicBool) -> Result<u64> {
        allowed(
            file_path.file_name().context("Missing name")?,
            depth,
            cancel,
        )?;
        let (file, details) = pin(file_path, delete)?;
        let mut raw_bytes = 0u64;
        if details.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            for record in fs::read_dir(file_path)? {
                raw_bytes = raw_bytes
                    .checked_add(visit(&record?.path(), depth + 1, delete, cancel)?)
                    .context("Cache size overflow")?;
            }
        } else {
            ensure!(
                depth > 0 && details.nNumberOfLinks == 1,
                "Unexpected cache entry"
            );
            raw_bytes = (u64::from(details.nFileSizeHigh) << 32) | u64::from(details.nFileSizeLow);
        }
        if delete {
            let flag = FILE_DISPOSITION_INFO { DeleteFile: true };
            unsafe {
                SetFileInformationByHandle(
                    HANDLE(file.as_raw_handle()),
                    FileDispositionInfo,
                    (&raw const flag).cast(),
                    size_of_val(&flag) as u32,
                )?
            };
        }
        Ok(raw_bytes)
    }
    let (_base, _) = pin(root, false)?;
    visit(&root.canonicalize()?.join(OLD), 0, delete, cancel)
}

fn size(root: &Path, cancel: &AtomicBool) -> Result<u64> {
    check(root)?;
    walk(root, false, cancel)
}

fn remove(
    root: &Path,
    expected: u64,
    verify: impl FnOnce() -> Result<discover::Release>,
) -> Result<u64> {
    ensure!(real_directory(root), "Unsafe install directory");
    let _lock = core::lock(root, ".launcher-start.lock")?;
    let release = verify()?;
    ensure!(eligible(&release), "Old cache may be active");
    let cancel = AtomicBool::new(false);
    ensure!(
        size(root, &cancel)? == expected,
        "Cache changed. Reopen the launcher."
    );
    launch::ensure_idle(root)?;
    check(root)?;
    walk(root, true, &cancel)
}

pub(super) fn readable(raw_bytes: u64) -> String {
    if raw_bytes >= 1_000_000_000 {
        format!("{:.1} GB", raw_bytes as f64 / 1e9)
    } else if raw_bytes >= 1_000_000 {
        format!("{:.0} MB", raw_bytes as f64 / 1e6)
    } else if raw_bytes >= 1000 {
        format!("{:.0} KB", raw_bytes as f64 / 1e3)
    } else {
        format!("{raw_bytes} B")
    }
}

#[derive(Default)]
pub(super) struct Cleanup {
    worker: Option<JoinHandle<Result<u64>>>,
    cancel: Arc<AtomicBool>,
    bytes: Option<u64>,
    armed: Option<Instant>,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker_thread) = self.worker.take() {
            let _ = worker_thread.join();
        }
    }
}
impl Cleanup {
    pub(super) fn scan(&mut self, root: PathBuf, release: &discover::Release) {
        if eligible(release) {
            let cancel = self.cancel.clone();
            self.worker = Builder::new().spawn(move || size(&root, &cancel)).ok();
        }
    }
    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub(super) fn pending(&self) -> bool {
        self.worker.is_some()
    }
    pub(super) fn poll(&mut self) {
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            self.bytes = self
                .worker
                .take()
                .unwrap()
                .join()
                .ok()
                .and_then(Result::ok)
                .filter(|item| *item > 0);
        }
        if self
            .armed
            .is_some_and(|this_armed| this_armed.elapsed() > Duration::from_secs(8))
        {
            self.disarm();
        }
    }
    pub(super) fn disarm(&mut self) {
        self.armed = None
    }
    pub(super) fn armed(&self) -> bool {
        self.armed.is_some()
    }
    pub(super) fn label(&self, home: bool) -> Option<String> {
        let amount = readable(self.bytes?);
        Some(if self.armed() {
            format!("Click again to delete {amount} old v0.5 cache")
        } else if home {
            format!("Old v0.5 cache · {amount}")
        } else {
            format!("Clean up old v0.5 shader cache · {amount}")
        })
    }
}
fn confirm_dwell() -> Duration {
    #[cfg(windows)]
    let millis =
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }.max(600);
    #[cfg(not(windows))]
    let millis = 600u32;
    Duration::from_millis(millis.into())
}

impl AppState {
    pub(super) fn clean_old(&mut self, confirmed: bool) -> Result<()> {
        ensure!(
            self.writable() && !self.busy() && self.release.as_ref().is_some_and(eligible),
            "Cleanup unavailable"
        );
        let raw_bytes = self.cleanup.bytes.context("No old cache found")?;
        if !confirmed {
            self.cleanup.armed = Some(Instant::now());
            self.focus = CONFIRM_CLEAN;
            return Ok(());
        }
        let elapsed = self
            .cleanup
            .armed
            .context("Confirmation expired")?
            .elapsed();
        if elapsed < confirm_dwell() {
            self.toast("Wait a moment, then click again to confirm".into(), None);
            return Ok(());
        }
        self.cleanup.disarm();
        ensure!(elapsed <= Duration::from_secs(8), "Confirmation expired");
        let root = self.root.clone();
        self.start("Cleaning old v0.5 shader cache", move |_| {
            remove(&root, raw_bytes, || discover::verify(&root)).map(Job::Cleaned)
        })?;
        self.cleanup.bytes = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn install(root: &Path) -> Result<AppState> {
        let mut fixture_result = smoke::fixture(root, None, root.join("art"))?;
        let this_release = fixture_result.release.as_mut().unwrap();
        this_release.version = "v0.6.0".into();
        this_release.paths.insert(KEY.into(), CURRENT.into());
        fs::create_dir(root.join(CURRENT))?;
        fs::write(root.join(CURRENT).join("keep"), b"untouched")?;
        fs::create_dir_all(root.join(OLD).join("pipelines"))?;
        fs::write(root.join(OLD).join("a"), [0; 37])?;
        fs::write(root.join(OLD).join("pipelines/b"), [1; 73])?;
        Ok(fixture_result)
    }
    #[test]
    fn rejects_old_versions_active_legacy_and_changed_overrides() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let mut install_result = install(root)?;
        let mut this_release = install_result.release.take().unwrap();
        for item in [
            "v0.5.1",
            "v0.5.2",
            "v0.5.2-hotfix-experimental",
            "v0.5.3",
            "v0.5.3-experimental",
            "v0.5.3-hotfix-experimental",
        ] {
            this_release.version = item.into();
            assert!(!eligible(&this_release));
            install_result.cleanup.scan(root.into(), &this_release);
            assert!(!install_result.cleanup.pending());
        }
        this_release.version = legacy::V06.into();
        this_release.paths.insert(KEY.into(), OLD.into());
        assert!(!eligible(&this_release));
        assert!(remove(root, 110, || Ok(this_release)).is_err());
        assert_eq!(size(root, &AtomicBool::new(false))?, 110);
        fs::write(root.join("env.ini"), format!("velo_cache_dir = {OLD}"))?;
        let mut fixture_result = smoke::fixture(root, None, root.join("art"))?;
        let mut this_release = fixture_result.release.take().unwrap();
        this_release.version = legacy::V06.into();
        this_release.paths.insert(KEY.into(), CURRENT.into());
        assert!(remove(root, 110, || Ok(this_release)).is_err());
        assert!(root.join(OLD).join("a").is_file());
        Ok(())
    }
    #[test]
    fn only_old_tree_removed_with_exact_total() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let mut install_result = install(root)?;
        assert!(size(root, &AtomicBool::new(true)).is_err());
        let total = size(root, &AtomicBool::new(false))?;
        assert_eq!(total, 110);
        assert_eq!(readable(15_400_000_000), "15.4 GB");
        assert_eq!(readable(820_000_000), "820 MB");
        assert_eq!(
            remove(root, total, || Ok(install_result.release.take().unwrap()))?,
            total
        );
        assert!(!root.join(OLD).exists());
        assert_eq!(fs::read(root.join(CURRENT).join("keep"))?, b"untouched");
        assert!(root.join("options.ini").is_file());
        assert!(root.join("data/1234ABCD/settings.ini").is_file());
        assert!(!root.join("velo.toml").exists());
        Ok(())
    }
    #[test]
    fn stale_size_and_launch_lock_refuse_cleanup() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let mut install_result = install(root)?;
        let lock = core::lock(root, ".launcher-start.lock")?;
        assert!(remove(root, 110, || panic!()).is_err());
        drop(lock);
        assert!(remove(root, 109, || Ok(install_result.release.take().unwrap())).is_err());
        assert!(root.join(OLD).is_dir());
        Ok(())
    }
    #[test]
    fn top_level_nested_and_active_links_are_refused() -> Result<()> {
        #[cfg(unix)]
        use std::os::unix::fs::symlink as link;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_dir as link;
        for location in [OLD, "cache-w5-experimental/nested", CURRENT] {
            let tempdir_result = tempfile::tempdir()?;
            let root = tempdir_result.path();
            let mut install_result = install(root)?;
            let file_path = root.join(location);
            if file_path.exists() {
                fs::rename(&file_path, root.join("original"))?;
            }
            let target = root.join("sibling");
            fs::create_dir(&target)?;
            fs::write(target.join("keep"), "safe")?;
            link(&target, &file_path)?;
            assert!(size(root, &AtomicBool::new(false)).is_err());
            assert!(remove(root, 110, || Ok(install_result.release.take().unwrap())).is_err());
            assert_eq!(fs::read(target.join("keep"))?, b"safe");
        }
        Ok(())
    }
    #[test]
    fn root_link_and_non_directory_refused() -> Result<()> {
        #[cfg(unix)]
        use std::os::unix::fs::symlink as link;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_dir as link;
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("install");
        fs::create_dir(&root)?;
        let mut app = install(&root)?;
        let alias = tempdir_result.path().join("alias");
        link(&root, &alias)?;
        assert!(size(&alias, &AtomicBool::new(false)).is_err());
        fs::rename(root.join(OLD), root.join("original"))?;
        fs::write(root.join(OLD), b"unexpected")?;
        assert!(remove(&root, 10, || Ok(app.release.take().unwrap())).is_err());
        assert_eq!(fs::read(root.join(OLD))?, b"unexpected");
        Ok(())
    }
    #[test]
    fn running_game_refuses_removal() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let mut install_result = install(root)?;
        let executable = root.join("velo.exe");
        fs::copy(std::env::current_exe()?, &executable)?;
        let mut child = std::process::Command::new(executable)
            .args(["--exact", "gui::smoke::idle_title_fixture"])
            .env("VELO_IDLE_FIXTURE", "1")
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(150));
        let result = remove(root, 110, || Ok(install_result.release.take().unwrap()));
        assert!(child.wait()?.success());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("game already running")
        );
        assert!(root.join(OLD).join("a").is_file());
        Ok(())
    }
    #[cfg(windows)]
    #[test]
    fn ntfs_junction_refused_and_external_sentinel_intact() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path().join("install");
        let mut install_result = install(&root)?;
        let sentinel = tempdir_result.path().join("external-sentinel");
        fs::create_dir(&sentinel)?;
        let file = sentinel.join("keep");
        fs::write(&file, b"unchanged")?;
        let junction = root.join(OLD).join("nested");
        println!(
            "cmd /c mklink /J {} {}",
            junction.display(),
            sentinel.display()
        );
        let output = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&sentinel)
            .output()?;
        ensure!(output.status.success(), "{output:?}");
        println!("{}", String::from_utf8_lossy(&output.stdout).trim());
        let scan = size(&root, &AtomicBool::new(false)).unwrap_err();
        let deletion =
            remove(&root, 110, || Ok(install_result.release.take().unwrap())).unwrap_err();
        assert_eq!(scan.to_string(), "Cache reparse point");
        assert_eq!(deletion.to_string(), "Cache reparse point");
        assert!(sentinel.is_dir());
        assert_eq!(fs::read_dir(&sentinel)?.count(), 1);
        assert_eq!(fs::read(&file)?, b"unchanged");
        assert_eq!(fs::read(root.join(OLD).join("a"))?, [0; 37]);
        println!(
            "scan refused ({scan}), remove refused ({deletion}), external-sentinel/keep intact (9 bytes), old tree intact"
        );
        fs::remove_dir(junction)?;
        Ok(())
    }

    #[test]
    fn double_click_after_repaint_cannot_confirm() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let mut install_result = install(tempdir_result.path())?;
        install_result.cleanup.bytes = Some(110);
        assert!(confirm_dwell() >= Duration::from_millis(600));
        for page in [Page::Home, Page::Shader] {
            install_result.goto(page);
            install_result.paint(OutputSpec::new(1280, 800, 1))?;
            install_result.soft_publish();
            smoke::click(&mut install_result, CLEAN)?;
            install_result.paint(OutputSpec::new(1280, 800, 1))?;
            install_result.soft_publish();
            smoke::click(&mut install_result, CONFIRM_CLEAN)?;
            assert!(install_result.cleanup.armed() && !install_result.busy());
            assert!(install_result.message.contains("click again"));
            install_result.cleanup.armed = Some(Instant::now() - Duration::from_secs(9));
            assert!(smoke::click(&mut install_result, CONFIRM_CLEAN).is_err());
            assert!(!install_result.cleanup.armed() && !install_result.busy());
        }
        Ok(())
    }

    #[test]
    fn both_buttons_arm_disarm_and_reverify_on_worker_after_dwell() -> Result<()> {
        let tempdir_result = tempfile::tempdir()?;
        let root = tempdir_result.path();
        let mut install_result = install(root)?;
        install_result
            .cleanup
            .scan(root.into(), install_result.release.as_ref().unwrap());
        let begin = Instant::now();
        while install_result.cleanup.pending() {
            assert!(begin.elapsed() < Duration::from_secs(10));
            install_result.poll()?;
            std::thread::yield_now();
        }
        for page in [Page::Home, Page::Shader] {
            install_result.goto(page);
            assert!(!install_result.cleanup.armed());
            install_result.paint(OutputSpec::new(1280, 800, 1))?;
            install_result.soft_publish();
            smoke::click(&mut install_result, CLEAN)?;
            smoke::click(&mut install_result, CLEAN)?;
            assert!(install_result.cleanup.armed() && !install_result.busy());
            assert!(
                install_result
                    .cleanup
                    .label(true)
                    .unwrap()
                    .contains("Click again to delete 110 B")
            );
        }
        install_result.paint(OutputSpec::new(1280, 800, 1))?;
        install_result.soft_publish();
        install_result.cleanup.armed = Some(Instant::now() - confirm_dwell());
        smoke::click(&mut install_result, CONFIRM_CLEAN)?;
        assert!(install_result.busy());
        while !install_result.task.as_ref().unwrap().worker.is_finished() {
            std::thread::yield_now();
        }
        assert!(install_result.poll().is_err());
        assert!(root.join(OLD).is_dir());
        Ok(())
    }
}
