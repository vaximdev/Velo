//! Which imports do titles need, and which do we cover?

use crate::default_paths;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use velo_hle::{HleResolver, HostPolicy};
use velo_loader::Provenance;
use velo_pe::{ImageInfo, ImportSymbol};

#[derive(Default)]
struct DllStats {
    functions: BTreeSet<ImportSymbol>,
    hle: usize,
    host: usize,
    missing: usize,
    images: BTreeSet<PathBuf>,
}

pub fn run(paths: Vec<PathBuf>, strict: bool, list_missing: bool) -> Result<()> {
    let paths = default_paths(paths)?;
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });

    let mut images = 0usize;
    let mut failed = Vec::new();
    let mut dlls: BTreeMap<String, DllStats> = BTreeMap::new();
    let mut missing: BTreeMap<(String, String), BTreeSet<PathBuf>> = BTreeMap::new();

    for root in &paths {
        for record in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            let file_path = record.path();
            if !record.file_type().is_file() || !looks_like_pe(file_path) {
                continue;
            }
            let details = match fs::read(file_path)
                .map_err(anyhow::Error::from)
                .and_then(|value| ImageInfo::parse(&value).map_err(anyhow::Error::from))
            {
                Ok(details) => details,
                Err(error) => {
                    failed.push((file_path.to_path_buf(), error.to_string()));
                    continue;
                }
            };
            images += 1;
            for module in details.imports.iter().chain(&details.delay_imports) {
                let lookup_key = module.dll.to_ascii_lowercase();
                let statistics = dlls.entry(lookup_key.clone()).or_default();
                statistics.images.insert(file_path.to_path_buf());
                for this_entry in &module.entries {
                    let class = resolver.classify(&module.dll, &this_entry.symbol);
                    if class.is_none() {
                        missing
                            .entry((lookup_key.clone(), this_entry.symbol.to_string()))
                            .or_default()
                            .insert(file_path.to_path_buf());
                    }
                    // Count each dll!function once across all images.
                    if statistics.functions.insert(this_entry.symbol.clone()) {
                        match class {
                            Some(Provenance::Hle) => statistics.hle += 1,
                            Some(Provenance::Host) => statistics.host += 1,
                            Some(Provenance::Title) => unreachable!("census maps no title DLLs"),
                            None => statistics.missing += 1,
                        }
                    }
                }
            }
        }
    }

    println!("{images} images scanned, {} unreadable", failed.len());
    for (p, e) in &failed {
        println!("  skipped {}: {e}", p.display());
    }
    println!(
        "\n{:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
        "dll", "funcs", "hle", "host", "missing", "images"
    );
    let (mut f, mut h, mut o, mut m) = (0, 0, 0, 0);
    for (library, s) in &dlls {
        println!(
            "{library:<56} {:>6} {:>6} {:>6} {:>8} {:>7}",
            s.functions.len(),
            s.hle,
            s.host,
            s.missing,
            s.images.len()
        );
        f += s.functions.len();
        h += s.hle;
        o += s.host;
        m += s.missing;
    }
    println!("{:<56} {f:>6} {h:>6} {o:>6} {m:>8}", "TOTAL");

    if list_missing {
        let mut table_rows: Vec<_> = missing.into_iter().collect();
        table_rows.sort_by(|first, second| {
            second
                .1
                .len()
                .cmp(&first.1.len())
                .then_with(|| first.0.cmp(&second.0))
        });
        println!("\nmissing (by number of images using it)");
        for ((library, sym), users) in table_rows {
            println!("  {:>4}  {library}!{sym}", users.len());
        }
    }
    Ok(())
}

/// Cheap pre-filter: an `MZ` header, regardless of extension (console
/// packages do not always use .exe/.dll).
fn looks_like_pe(file_path: &Path) -> bool {
    let mut magic = [0u8; 2];
    File::open(file_path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .is_ok()
        && &magic == b"MZ"
}
