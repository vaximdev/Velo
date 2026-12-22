//! The root signatures of the title's host pipelines: one object each for
//! the whole run, made in the same order in every run.
//!
//! What the driver's shader cache has of a pipeline depends on the root
//! signatures alive when the pipeline is made and on the order they were
//! made in, not on the pipeline alone. A serialized root signature has one
//! object, kept for the run ([`get`]), and the list of them is kept on disk
//! in the order they were first made ([`FILE`] beside the pipelines' blobs:
//! a tag, then each behind its length). A run makes the listed ones first,
//! in that order, before the first of the title's pipelines, and appends
//! what it meets new.

use super::blobs;
use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12RootSignature};

pub(super) const FILE: &str = "root-signatures.bin";
pub(super) const LOCK: &str = "root-signatures.lock";
pub(super) const TAG: &[u8; 8] = b"VICROOT1";

struct Roots {
    /// By serialized description.
    made: HashMap<Vec<u8>, ID3D12RootSignature>,
    dir: Option<PathBuf>,
}

static ROOTS: Mutex<Option<Roots>> = Mutex::new(None);

/// The root signature of the serialized description `bytes`: the run's one
/// object for it. The first call makes the listed ones, in their order;
/// one not listed is made here and appended to the list.
pub(crate) fn get(
    device: &ID3D12Device,
    raw_bytes: &[u8],
) -> windows::core::Result<ID3D12RootSignature> {
    let mut roots = ROOTS
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    let roots = roots.get_or_insert_with(|| listed(device));
    if let Some(root) = roots.made.get(raw_bytes) {
        return Ok(root.clone());
    }
    // SAFETY: a serialized root signature, whole.
    let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, raw_bytes) }?;
    roots.made.insert(raw_bytes.to_vec(), root.clone());
    if let Some(folder) = roots.dir.as_deref()
        && let Err(e) = append(folder, raw_bytes)
    {
        tracing::warn!(
            error = %e,
            "host root signatures: the list is not written, the next run makes those of this one in another order"
        );
        roots.dir = None;
    }
    Ok(root)
}

pub(super) fn with_list_lock<T>(
    folder: &Path,
    callback: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join(LOCK))?;
    lock.lock()?;
    callback()
}

pub(super) fn parse(raw_bytes: &[u8]) -> (Vec<&[u8]>, usize) {
    let Some(mut remainder) = raw_bytes.strip_prefix(TAG) else {
        return (Vec::new(), 0);
    };
    let (mut list, mut entire) = (Vec::new(), TAG.len());
    while let Some((length, later)) = remainder.split_first_chunk::<4>() {
        let Some((root, later)) = later.split_at_checked(u32::from_le_bytes(*length) as usize)
        else {
            break;
        };
        list.push(root);
        entire += 4 + root.len();
        remainder = later;
    }
    (list, entire)
}

fn append(folder: &Path, root: &[u8]) -> io::Result<()> {
    with_list_lock(folder, || {
        let mut file = open_cut(&folder.join(FILE), |listed| listed.contains(&root))?;
        if let Some(file) = file.as_mut() {
            let mut record = (root.len() as u32).to_le_bytes().to_vec();
            record.extend_from_slice(root);
            file.write_all(&record)?;
        }
        Ok(())
    })
}

fn open_cut(file_path: &Path, has: impl FnOnce(&[&[u8]]) -> bool) -> io::Result<Option<File>> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file_path)?;
    let mut raw_bytes = Vec::new();
    file.read_to_end(&mut raw_bytes)?;
    let (listed, entire) = parse(&raw_bytes);
    if has(&listed) {
        return Ok(None);
    }
    file.set_len(entire as u64)?;
    file.seek(SeekFrom::Start(entire as u64))?;
    if entire == 0 {
        file.write_all(TAG)?;
    }
    Ok(Some(file))
}

/// The listed root signatures, made in the list's order, and the list's
/// file cut back to its last whole one (a kill can leave half of one) and
/// open at its end.
fn listed(device: &ID3D12Device) -> Roots {
    let mut made = HashMap::new();
    let Some(folder) = blobs::dir() else {
        return Roots { made, dir: None };
    };
    let path = folder.join(FILE);
    let mut refused = 0u32;
    let cut = with_list_lock(folder, || {
        let raw_bytes = fs::read(&path).unwrap_or_default();
        for root in parse(&raw_bytes).0 {
            // SAFETY: a serialized root signature a run wrote whole.
            let again: windows::core::Result<ID3D12RootSignature> =
                unsafe { device.CreateRootSignature(0, root) };
            match again {
                Ok(again) => {
                    made.insert(root.to_vec(), again);
                }
                Err(_) => refused += 1,
            }
        }
        open_cut(&path, |_| false).map(drop)
    });
    if let Err(e) = &cut {
        tracing::warn!(
            error = %e,
            path = %path.display(),
            "host root signatures: the list cannot be written, the next run makes those of this one in another order"
        );
    }
    tracing::info!(
        listed = made.len(),
        refused,
        "host root signatures: those of earlier runs are made again, in the order they were first made (the driver's \
         shader cache has a pipeline by them); the run keeps each and lists what it meets new"
    );
    Roots {
        made,
        dir: cut.ok().map(|()| folder.clone()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn list(roots: &[Vec<u8>]) -> Vec<u8> {
        let mut marker = TAG.to_vec();
        for root in roots {
            marker.extend_from_slice(&(root.len() as u32).to_le_bytes());
            marker.extend_from_slice(root);
        }
        marker
    }

    #[test]
    fn runtime_appends_racing_precompile_merges_keep_every_root_signature_once() {
        let base = std::env::temp_dir().join(format!("velo-roots-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let main = base.join("main");
        std::fs::create_dir_all(&main).unwrap();
        let theirs: Vec<Vec<Vec<u8>>> = (0..4u8)
            .map(|index| {
                (0..4u8)
                    .map(|this_index| vec![b'w', index, this_index])
                    .collect()
            })
            .collect();
        let privates: Vec<PathBuf> = theirs
            .iter()
            .enumerate()
            .map(|(index, roots)| {
                let private = base.join(format!("w{index}"));
                std::fs::create_dir_all(&private).unwrap();
                std::fs::write(private.join(FILE), list(roots)).unwrap();
                private
            })
            .collect();
        let ours: Vec<Vec<u8>> = (0..4u8)
            .flat_map(|index| (0..8u8).map(move |this_index| vec![b'g', index, this_index]))
            .collect();
        let expected: HashSet<Vec<u8>> = ours
            .iter()
            .chain(theirs.iter().flatten())
            .cloned()
            .collect();
        for _ in 0..20 {
            let _ = std::fs::remove_file(main.join(FILE));
            std::thread::scope(|s| {
                for chunk in ours.chunks(8) {
                    let main = &main;
                    s.spawn(move || {
                        for root in chunk {
                            append(main, root).unwrap();
                            append(main, root).unwrap();
                        }
                    });
                }
                for private in &privates {
                    let main = &main;
                    s.spawn(move || super::super::precompile::merge_roots(private, main).unwrap());
                }
            });
            let raw_bytes = std::fs::read(main.join(FILE)).unwrap();
            let (listed, entire) = parse(&raw_bytes);
            assert_eq!(entire, raw_bytes.len());
            assert_eq!(listed.len(), expected.len());
            let listed: HashSet<Vec<u8>> = listed.into_iter().map(<[u8]>::to_vec).collect();
            assert_eq!(listed, expected);
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
