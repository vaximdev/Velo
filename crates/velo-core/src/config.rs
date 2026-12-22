//! The folders Velo reads and writes. Each has an environment variable, and a default if that is
//! unset or empty.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::policy::ensure_outside_repo;

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's own dump of the title (`VELO_GAME_DIR`).
    pub game_dir: Option<PathBuf>,
    /// Holds everything that can be made again (`VELO_CACHE_DIR`), and may be deleted at any time.
    pub cache_dir: PathBuf,
    /// Holds what a title saves (`VELO_DATA_DIR`), which is why it is not part of the cache.
    pub data_dir: PathBuf,
}

impl Config {
    /// Reads the environment.
    pub fn load() -> Result<Self> {
        Ok(Self {
            cache_dir: dir_or_default("VELO_CACHE_DIR", "cache")?,
            data_dir: dir_or_default("VELO_DATA_DIR", "data")?,
            game_dir: dir_from("VELO_GAME_DIR"),
        })
    }

    /// The folder `sub` of the cache, made if missing. Refused inside the source tree.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        make_outside_repo(self.cache_dir.join(sub))
    }

    /// The folder `sub` of the saved data, made if missing. Refused inside the source tree.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        make_outside_repo(self.data_dir.join(sub))
    }
}

/// A cache folder that is not under the cache's root: `dir` made absolute, and made if missing.
/// Refused inside the source tree.
pub fn cache_dir_at(folder: &Path) -> Result<PathBuf> {
    path::absolute(folder)
        .with_context(|| format!("resolving {}", folder.display()))
        .and_then(make_outside_repo)
}

fn make_outside_repo(folder: PathBuf) -> Result<PathBuf> {
    ensure_outside_repo(&folder)?;
    fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    Ok(folder)
}

fn dir_from(variable: &str) -> Option<PathBuf> {
    match env::var_os(variable) {
        Some(value) if !value.is_empty() => Some(value.into()),
        _ => None,
    }
}

/// `%LOCALAPPDATA%\velo\<name>` unless `variable` says otherwise. Outside Windows the base is the
/// XDG cache folder or `~/.cache`.
fn dir_or_default(variable: &str, name: &str) -> Result<PathBuf> {
    if let Some(folder) = dir_from(variable) {
        return Ok(folder);
    }
    let var = |name| env::var_os(name).map(PathBuf::from);
    let mut folder = var("LOCALAPPDATA")
        .or_else(|| var("XDG_CACHE_HOME"))
        .or_else(|| var("HOME").map(|home| home.join(".cache")))
        .context("cannot determine a user directory; set VELO_CACHE_DIR and VELO_DATA_DIR")?;
    folder.extend(["velo", name]);
    Ok(folder)
}

/// Who asked for a pipelines folder other than `<cache>/pipelines`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelinesFrom {
    /// The variable `VELO_PIPELINE_CACHE_DIR`.
    Env,
    /// `pipeline_cache_dir` in the title's settings file.
    Settings,
}

/// The pipelines folder that was asked for, and by whom; the variable goes before the settings
/// file. `None`, which means `<cache>/pipelines`, if both are unset or empty, or the file says
/// `default`.
pub fn pipelines_override(
    environment: Option<&OsStr>,
    setting: Option<&str>,
) -> Option<(PathBuf, PipelinesFrom)> {
    // cmd keeps quotes and trailing spaces in a value (`set X="D:\a b" && ...`), so both sources
    // are cleaned the same way. A variable that is not Unicode is used as it stands.
    let environment = environment
        .map(|value| {
            value
                .to_str()
                .map_or(value, |contents| OsStr::new(bare(contents)))
        })
        .filter(|value| !value.is_empty());
    let setting = setting
        .map(bare)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("default"));
    match (environment, setting) {
        (Some(folder), _) => Some((folder.into(), PipelinesFrom::Env)),
        (None, Some(folder)) => Some((folder.into(), PipelinesFrom::Settings)),
        (None, None) => None,
    }
}

/// `value` without quotes around it, or spaces around or within those.
fn bare(value: &str) -> &str {
    value.trim().trim_matches('"').trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = r"D:\my pso";
    const E: &str = r"E:\velo\pipelines";

    fn asked(environment: Option<&str>, setting: Option<&str>) -> Option<(PathBuf, PipelinesFrom)> {
        pipelines_override(environment.map(OsStr::new), setting)
    }

    #[test]
    fn the_variable_goes_before_the_settings_file() {
        let from_environment = Some((D.into(), PipelinesFrom::Env));
        let from_file = Some((E.into(), PipelinesFrom::Settings));
        assert_eq!(asked(None, None), None);
        assert_eq!(asked(Some(D), None), from_environment);
        assert_eq!(asked(Some(D), Some(E)), from_environment);
        assert_eq!(asked(Some(D), Some("default")), from_environment);
        assert_eq!(asked(None, Some(E)), from_file);
        assert_eq!(asked(Some(""), Some(E)), from_file);
    }

    #[test]
    fn quotes_and_spaces_around_either_value_are_dropped() {
        for value in ["\"D:\\my pso\"", "D:\\my pso ", " \"D:\\my pso\" "] {
            let folder = PathBuf::from(D);
            assert_eq!(
                asked(Some(value), None),
                Some((folder.clone(), PipelinesFrom::Env)),
                "{value:?}"
            );
            assert_eq!(
                asked(None, Some(value)),
                Some((folder, PipelinesFrom::Settings)),
                "{value:?}"
            );
        }
    }

    #[test]
    fn empty_values_and_the_word_default_ask_for_nothing() {
        for value in ["", "   ", "\"\""] {
            assert_eq!(asked(Some(value), None), None, "{value:?}");
            assert_eq!(asked(None, Some(value)), None, "{value:?}");
        }
        for value in ["default", "Default", " default "] {
            assert_eq!(asked(None, Some(value)), None, "{value:?}");
        }
    }

    #[test]
    fn a_cache_folder_elsewhere_is_made_unless_it_cannot_or_must_not_be() {
        let root = std::env::temp_dir().join(format!("velo-core-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let created = cache_dir_at(&root.join("a").join("pipelines")).unwrap();
        assert!(created.is_absolute() && created.is_dir());

        let file = root.join("a-file");
        std::fs::write(&file, b"").unwrap();
        assert!(cache_dir_at(&file.join("pipelines")).is_err());

        let in_source = Path::new(env!("CARGO_MANIFEST_DIR")).join("pipelines-never-made");
        assert!(cache_dir_at(&in_source).is_err());
        assert!(!in_source.exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
