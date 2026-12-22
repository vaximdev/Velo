use super::*;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows::{
    Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile},
        UI::Shell::{
            FOLDERID_Desktop, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
        },
    },
    core::{HSTRING, Interface},
};

const NAME: &str = "Velo Launcher.lnk";

pub(super) fn folder() -> Result<PathBuf> {
    unsafe {
        let file_path = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)?;
        let dir = OsString::from_wide(file_path.as_wide());
        CoTaskMemFree(Some(file_path.0.cast()));
        Ok(dir.into())
    }
}

fn link() -> Result<IShellLinkW> {
    Ok(unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? })
}

pub(super) fn create(root: &Path, desktop: &Path) -> Result<()> {
    let root = core::resolved_root(root)?;
    let option = core::current_launcher_exe(&root);
    let leaf = option
        .file_name()
        .context("Missing launcher executable name")?;
    let target = core::inside(&root, Path::new(leaf))?;
    ensure!(target.is_file(), "Cannot find launcher executable");
    let file_path = core::inside(desktop, Path::new(NAME))?;
    ensure!(!file_path.try_exists()?, "Desktop shortcut already exists");
    let scratch = tempfile::Builder::new()
        .suffix(".lnk")
        .tempfile_in(desktop)?
        .into_temp_path();
    unsafe {
        let shortcut = link()?;
        shortcut.SetPath(&HSTRING::from(target.as_os_str()))?;
        shortcut.SetWorkingDirectory(&HSTRING::from(root.as_os_str()))?;
        shortcut
            .cast::<IPersistFile>()?
            .Save(&HSTRING::from(scratch.as_os_str()), true)?;
    }
    scratch.persist_noclobber(file_path)?;
    Ok(())
}

#[test]
fn desktop_shortcut_in_temp_folder() -> Result<()> {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, STGM_READ,
    };
    let tempdir_result = tempfile::tempdir()?;
    let root = core::resolved_root(tempdir_result.path())?.join("Sample Title");
    let desktop = tempdir_result.path().join("Desktop");
    fs::create_dir(&desktop)?;
    fs::create_dir(&root)?;
    let target = root.join("velo-launcher.exe");
    fs::write(&target, b"fixture")?;
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = (|| -> Result<()> {
        create(&root, &desktop)?;
        assert!(create(&root, &desktop).is_err());
        let shortcut = link()?;
        let mut executable = [0; 1024];
        let mut folder = [0; 1024];
        unsafe {
            shortcut.cast::<IPersistFile>()?.Load(
                &HSTRING::from(desktop.join("Velo Launcher.lnk").as_os_str()),
                STGM_READ,
            )?;
            shortcut.GetPath(&mut executable, std::ptr::null_mut(), 0)?;
            shortcut.GetWorkingDirectory(&mut folder)?;
        }
        let decode =
            |b: &[u16]| PathBuf::from(OsString::from_wide(b.split(|v| *v == 0).next().unwrap()));
        assert_eq!(decode(&executable), target);
        assert_eq!(decode(&folder), root);
        Ok(())
    })();
    unsafe {
        CoUninitialize();
    }
    result
}
