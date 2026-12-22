//! Keeps anything that comes from the game out of the source tree.
//!
//! What Velo makes from the user's files (converted assets, prepared images, shader caches, crash
//! dumps) belongs to the game as much as the files do. Code that writes any of it passes the
//! destination to [`ensure_outside_repo`] first.

use std::env;
use std::io;
use std::path::{Component, Path, PathBuf};

/// The file that marks the root of a source tree, whatever the folder is called.
pub const ROOT_MARKER: &str = ".velo-root";

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error(
        "refusing to use {path} for game-derived data: it is inside the velo source tree \
         ({root}). Keep game files, caches and outputs outside the repository"
    )]
    InsideRepo { path: PathBuf, root: PathBuf },
    #[error("cannot resolve {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

/// Fails if `path` lies in a Velo source tree, this one or any copy. Links are followed, and
/// `path` need not exist.
pub fn ensure_outside_repo(file_path: &Path) -> Result<(), PolicyError> {
    let real = resolve(file_path).map_err(|source| PolicyError::Io {
        path: file_path.into(),
        source,
    })?;
    let marked = |folder: &&Path| folder.join(ROOT_MARKER).is_file();
    match real.ancestors().find(marked) {
        Some(root) => Err(PolicyError::InsideRepo {
            path: file_path.into(),
            root: root.into(),
        }),
        None => Ok(()),
    }
}

/// `path` with the links in it followed as far as it exists, and the rest worked out by name.
fn resolve(file_path: &Path) -> io::Result<PathBuf> {
    let full = if file_path.is_absolute() {
        file_path.to_path_buf()
    } else {
        env::current_dir()?.join(file_path)
    };
    let mut known = full.as_path();
    let mut missing = Vec::new();
    let mut real = loop {
        match known.canonicalize() {
            Ok(real) => break real,
            Err(error) => {
                let (Some(parent), Some(name)) = (known.parent(), known.file_name()) else {
                    return Err(error);
                };
                missing.push(name);
                known = parent;
            }
        }
    };
    real.extend(missing.iter().rev());
    Ok(without_dots(&real))
}

/// Applies `.` and `..` to the names before them.
fn without_dots(file_path: &Path) -> PathBuf {
    file_path
        .components()
        .fold(PathBuf::new(), |mut output, piece| {
            match piece {
                Component::ParentDir => {
                    output.pop();
                }
                Component::CurDir => {}
                another => output.push(another),
            }
            output
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_anywhere_above_refuses_the_path() {
        let base = std::env::temp_dir().join(format!("velo-core-policy-{}", std::process::id()));
        let tree = base.join("copy of the source");
        std::fs::create_dir_all(tree.join("crates")).unwrap();
        std::fs::write(tree.join(ROOT_MARKER), "").unwrap();

        assert!(ensure_outside_repo(&base.join("cache/not/made")).is_ok());
        for inside in ["", "crates", "crates/not/made"] {
            let result = ensure_outside_repo(&tree.join(inside));
            assert!(
                matches!(result, Err(PolicyError::InsideRepo { .. })),
                "{inside:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn this_source_tree_is_marked() {
        assert!(ensure_outside_repo(Path::new(env!("CARGO_MANIFEST_DIR"))).is_err());
    }
}
