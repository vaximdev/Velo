//! Deterministic `VICCERT2` translation certificate producer and inspector (`velo shader-cert`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use velo_pipeline::cert::{Cert, CertManifest, decode_hex_32, encode_hex};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Emit a deterministic `VICCERT2` (`translations.viccert`) certificate from two
    /// build-generated `VICMAN1` manifests or two provenance-verified payload directories
    /// (each containing its build-generated `manifest.vicman`).
    Emit {
        /// Output certificate path (typically `translations.viccert`).
        #[arg(long)]
        out: PathBuf,
        /// Older build's `VICMAN1` manifest (pair with `--new-manifest`).
        #[arg(
            long,
            requires = "new_manifest",
            conflicts_with_all = ["old_dir", "new_dir"]
        )]
        old_manifest: Option<PathBuf>,
        /// Newer build's `VICMAN1` manifest (pair with `--old-manifest`).
        #[arg(long, requires = "old_manifest")]
        new_manifest: Option<PathBuf>,
        /// Directory of older build's serialized translation payloads (must contain `manifest.vicman`).
        #[arg(long, requires = "new_dir")]
        old_dir: Option<PathBuf>,
        /// Directory of newer build's serialized translation payloads (must contain `manifest.vicman`).
        #[arg(long, requires = "old_dir")]
        new_dir: Option<PathBuf>,
        /// Optional expected 64-hex older build digest; fails closed if provenance disagrees.
        #[arg(long)]
        old_digest: Option<String>,
        /// Optional expected 64-hex newer build digest; fails closed if provenance disagrees.
        #[arg(long)]
        new_digest: Option<String>,
        /// Optional expected 64-hex host profile digest; fails closed if provenance disagrees.
        #[arg(long)]
        host_profile: Option<String>,
    },
    /// Inspect an existing `VICCERT2` certificate file.
    Inspect { path: PathBuf },
    /// Record this build's `VICMAN1` shader translation manifest on the local D3D12 host.
    #[cfg(windows)]
    Manifest {
        /// Cache folder holding `shaders/` (and `pipelines/` unless overridden).
        #[arg(long)]
        cache_dir: PathBuf,
        /// Optional title `settings.ini` path (to honour `pipeline_cache_dir` matching `velo run`).
        #[arg(long)]
        settings: Option<PathBuf>,
        /// Output `VICMAN1` manifest path.
        #[arg(long)]
        out: PathBuf,
        /// Explicit `created-shaders.bin` path (defaults to `<pipelines>/created-shaders.bin`).
        #[arg(long)]
        shaders_bin: Option<PathBuf>,
        /// Folder of standalone `.dxbc`/`.bin` console shader containers instead of `created-shaders.bin`.
        #[arg(long, conflicts_with = "shaders_bin")]
        containers_dir: Option<PathBuf>,
        /// Also record quad-mask variants for pixel shaders.
        #[arg(long)]
        include_quads: bool,
        /// Allow writing the manifest even if one or more containers failed translation.
        #[arg(long)]
        allow_partial: bool,
        /// Worker threads (defaults to available logical CPUs).
        #[arg(long)]
        threads: Option<usize>,
    },
}

pub(crate) fn run(action: Action) -> Result<()> {
    match action {
        Action::Emit {
            out: output,
            old_manifest,
            new_manifest,
            old_dir: old_folder,
            new_dir: new_folder,
            old_digest,
            new_digest,
            host_profile,
        } => emit(
            &output,
            old_manifest.as_deref(),
            new_manifest.as_deref(),
            old_folder.as_deref(),
            new_folder.as_deref(),
            old_digest.as_deref(),
            new_digest.as_deref(),
            host_profile.as_deref(),
        ),
        Action::Inspect { path: file_path } => inspect(&file_path),
        #[cfg(windows)]
        Action::Manifest {
            cache_dir: cache_folder,
            settings,
            out: output,
            shaders_bin,
            containers_dir: containers_folder,
            include_quads,
            allow_partial,
            threads,
        } => manifest(
            &cache_folder,
            settings.as_deref(),
            &output,
            shaders_bin.as_deref(),
            containers_folder.as_deref(),
            include_quads,
            allow_partial,
            threads,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit(
    file_path: &Path,
    old_manifest: Option<&Path>,
    new_manifest: Option<&Path>,
    old_folder: Option<&Path>,
    new_folder: Option<&Path>,
    old_digest: Option<&str>,
    new_digest: Option<&str>,
    host_profile: Option<&str>,
) -> Result<()> {
    let expected_old = old_digest
        .map(|this_old_digest| decode_hex_32(this_old_digest).context("decoding --old-digest"))
        .transpose()?;
    let expected_new = new_digest
        .map(|this_new_digest| decode_hex_32(this_new_digest).context("decoding --new-digest"))
        .transpose()?;
    let expected_hp = host_profile
        .map(|this_host_profile| {
            decode_hex_32(this_host_profile).context("decoding --host-profile")
        })
        .transpose()?;

    let (cert, statistics) = match (old_manifest, new_manifest, old_folder, new_folder) {
        (Some(old_path), Some(new_path), None, None) => {
            let previous = CertManifest::read(old_path)
                .with_context(|| format!("reading old manifest {}", old_path.display()))?;
            let updated = CertManifest::read(new_path)
                .with_context(|| format!("reading new manifest {}", new_path.display()))?;
            Cert::from_verified_manifests(
                &previous,
                &updated,
                expected_old,
                expected_new,
                expected_hp,
            )
            .context("building VICCERT2 from verified manifests")?
        }
        (None, None, Some(od), Some(nd)) => {
            Cert::from_verified_payload_dirs(od, nd, expected_old, expected_new, expected_hp)
                .context("building VICCERT2 from provenance-verified payload directories")?
        }
        _ => bail!(
            "pass either (--old-manifest and --new-manifest) or \
             (--old-dir and --new-dir with build-generated manifest.vicman provenance)"
        ),
    };
    cert.write_atomic(file_path)
        .with_context(|| format!("writing {}", file_path.display()))?;
    println!(
        "shader-cert emit: old={} new={} host_profile={} certified={} changed={} only_old={} only_new={} out={}",
        &encode_hex(&cert.old_build)[..16],
        &encode_hex(&cert.new_build)[..16],
        &encode_hex(&cert.host_profile_digest)[..16],
        statistics.certified,
        statistics.changed,
        statistics.only_old,
        statistics.only_new,
        file_path.display()
    );
    Ok(())
}

fn inspect(file_path: &Path) -> Result<()> {
    let cert = Cert::read(file_path).with_context(|| format!("reading {}", file_path.display()))?;
    println!(
        "shader-cert inspect: path={} old_build={} new_build={} host_profile={} entries={}",
        file_path.display(),
        encode_hex(&cert.old_build),
        encode_hex(&cert.new_build),
        encode_hex(&cert.host_profile_digest),
        cert.entries.len()
    );
    Ok(())
}

#[cfg(windows)]
fn collect_container_dir(folder: &Path) -> Result<Vec<Vec<u8>>> {
    let mut paths = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(current) = stack.pop() {
        for record in
            std::fs::read_dir(&current).with_context(|| format!("reading {}", current.display()))?
        {
            let file_path = record?.path();
            if file_path.is_dir() {
                stack.push(file_path);
            } else if file_path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "dxbc" | "bin"))
            {
                paths.push(file_path);
            }
        }
    }
    paths.sort();
    let mut visited = std::collections::HashSet::new();
    let mut output = Vec::with_capacity(paths.len());
    for file_path in paths {
        let raw_bytes = std::fs::read(&file_path)
            .with_context(|| format!("reading {}", file_path.display()))?;
        let digest = *blake3::hash(&raw_bytes).as_bytes();
        if visited.insert(digest) {
            output.push(raw_bytes);
        }
    }
    Ok(output)
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn manifest(
    cache_folder: &Path,
    settings: Option<&Path>,
    file_path: &Path,
    shaders_bin: Option<&Path>,
    containers_folder: Option<&Path>,
    include_quads: bool,
    allow_partial: bool,
    threads: Option<usize>,
) -> Result<()> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let pipelines = crate::precompile::resolve_pipelines_dir(cache_folder, settings);
    let shaders = cache_folder.join("shaders");
    // Manifest generation must record the current binary's genuine translations and never
    // arm or migrate through a pre-existing certificate in the cache directory.
    velo_gpu::shader_cache::suppress_cert_arming();
    velo_hle::modules::d3d12x::use_shader_cache(shaders, pipelines.clone());
    velo_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;

    let containers = if let Some(folder) = containers_folder {
        collect_container_dir(folder)?
    } else {
        let bin = shaders_bin
            .map(Path::to_path_buf)
            .unwrap_or_else(|| pipelines.join("created-shaders.bin"));
        if !bin.is_file() {
            bail!("no shader container catalog at {}", bin.display());
        }
        velo_gpu::pipeline::read_shader_containers(&bin)
            .with_context(|| format!("reading {}", bin.display()))?
    };

    // Initialize D3D12 host and capture exact build/host_profile digests.
    let build = *velo_gpu::shader_cache::build();
    let host_profile_digest = *velo_gpu::shader_cache::host_profile();

    let tasks: Vec<(usize, bool)> = containers
        .iter()
        .enumerate()
        .flat_map(|(index, this_container)| {
            let mut list = vec![(index, false)];
            if include_quads && is_pixel_container(this_container) {
                list.push((index, true));
            }
            list
        })
        .collect();

    let workers = threads
        .unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get)
        })
        .clamp(1, tasks.len().max(1));
    let following = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);
    let entries = Mutex::new(Vec::with_capacity(tasks.len()));

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let add = following.fetch_add(1, Ordering::Relaxed);
                    let Some(&(index, quad)) = tasks.get(add) else {
                        break;
                    };
                    match velo_gpu::shader_cache::manifest_entry(&containers[index], quad) {
                        Ok(record) => entries
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .push(record),
                        Err(_) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });

    velo_gpu::shader_cache::flush();
    let failed_count = failed.load(Ordering::Relaxed);
    let entries = entries
        .into_inner()
        .unwrap_or_else(|error| error.into_inner());
    if failed_count > 0 && !allow_partial {
        bail!(
            "shader-cert manifest: {failed_count} of {} shader jobs failed translation \
             (pass --allow-partial to emit an incomplete manifest)",
            tasks.len()
        );
    }
    let manifest = CertManifest {
        build,
        host_profile_digest,
        entries,
    };
    manifest
        .write_atomic(file_path)
        .with_context(|| format!("writing {}", file_path.display()))?;
    println!(
        "shader-cert manifest: build={} host_profile={} containers={} entries={} failed={} out={}",
        encode_hex(&build),
        encode_hex(&host_profile_digest),
        containers.len(),
        manifest.entries.len(),
        failed_count,
        file_path.display()
    );
    Ok(())
}

#[cfg(windows)]
fn is_pixel_container(container: &[u8]) -> bool {
    let Ok(c) = velo_shader::Container::parse(container) else {
        return false;
    };
    let Some(dxil) = c.part(velo_shader::FourCC::DXIL) else {
        return false;
    };
    velo_shader::native_programs(dxil.data)
        .ok()
        .is_some_and(|progs| {
            progs
                .iter()
                .any(|prog| prog.stage == velo_shader::HwStage::Ps)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_pipeline::cert::{CertManifestEntry, PROVENANCE_FILE};

    #[test]
    fn emit_from_manifests_and_inspect_round_trip() {
        let folder =
            std::env::temp_dir().join(format!("velo-cli-shader-cert-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();

        let raw_bytes = *blake3::hash(b"s0").as_bytes();
        let bytes = *blake3::hash(b"s1").as_bytes();
        let p0 = *blake3::hash(b"same-out").as_bytes();
        let p1_old = *blake3::hash(b"old-out").as_bytes();
        let p1_new = *blake3::hash(b"new-out").as_bytes();

        let old_m = CertManifest {
            build: [0x10; 32],
            host_profile_digest: [0x30; 32],
            entries: vec![
                CertManifestEntry {
                    container_blake3: raw_bytes,
                    wave32: 1,
                    flags: 0,
                    rules: [1; 32],
                    translated_blake3: p0,
                },
                CertManifestEntry {
                    container_blake3: bytes,
                    wave32: 1,
                    flags: 0,
                    rules: [1; 32],
                    translated_blake3: p1_old,
                },
            ],
        };
        let new_m = CertManifest {
            build: [0x20; 32],
            host_profile_digest: [0x30; 32],
            entries: vec![
                CertManifestEntry {
                    container_blake3: raw_bytes,
                    wave32: 1,
                    flags: 0,
                    rules: [2; 32],
                    translated_blake3: p0,
                },
                CertManifestEntry {
                    container_blake3: bytes,
                    wave32: 1,
                    flags: 0,
                    rules: [2; 32],
                    translated_blake3: p1_new,
                },
            ],
        };
        let old_path = folder.join("old.vicman");
        let new_path = folder.join("new.vicman");
        let cert_path = folder.join("translations.viccert");
        old_m.write_atomic(&old_path).unwrap();
        new_m.write_atomic(&new_path).unwrap();

        emit(
            &cert_path,
            Some(&old_path),
            Some(&new_path),
            None,
            None,
            Some(&encode_hex(&[0x10; 32])),
            Some(&encode_hex(&[0x20; 32])),
            Some(&encode_hex(&[0x30; 32])),
        )
        .unwrap();
        let cert = Cert::read(&cert_path).unwrap();
        assert_eq!(cert.entries.len(), 1);
        assert_eq!(cert.entries[0].container_blake3, raw_bytes);
        inspect(&cert_path).unwrap();

        // Mislabeled digest assertion MUST fail closed and never write an output file.
        let bad_out = folder.join("mislabeled.viccert");
        assert!(
            emit(
                &bad_out,
                Some(&old_path),
                Some(&new_path),
                None,
                None,
                None,
                Some(&encode_hex(&[0x99; 32])),
                None,
            )
            .is_err()
        );
        assert!(
            !bad_out.exists(),
            "mislabeled emit must not write a certificate"
        );

        // Unverified directory without manifest.vicman provenance MUST fail closed.
        let bare_old = folder.join("bare-old");
        let bare_new = folder.join("bare-new");
        std::fs::create_dir_all(&bare_old).unwrap();
        std::fs::create_dir_all(&bare_new).unwrap();
        std::fs::write(
            bare_old.join(format!("{}.vsh4", encode_hex(&raw_bytes))),
            b"same-out",
        )
        .unwrap();
        std::fs::write(
            bare_new.join(format!("{}.vsh4", encode_hex(&raw_bytes))),
            b"same-out",
        )
        .unwrap();
        let folder_out = folder.join("dir.viccert");
        assert!(
            emit(
                &folder_out,
                None,
                None,
                Some(&bare_old),
                Some(&bare_new),
                Some(&encode_hex(&[0x10; 32])),
                Some(&encode_hex(&[0x20; 32])),
                Some(&encode_hex(&[0x30; 32])),
            )
            .is_err()
        );
        assert!(
            !folder_out.exists(),
            "unprovenanced directory emit must not write a certificate"
        );

        // Even with provenance, supplying a stale copy of old_dir as new_dir MUST fail closed.
        let prov_old = folder.join("prov-old");
        std::fs::create_dir_all(&prov_old).unwrap();
        std::fs::write(
            prov_old.join(format!(
                "{}.1.00.{}.vsh4",
                encode_hex(&raw_bytes),
                encode_hex(&[1; 32])
            )),
            b"same-out",
        )
        .unwrap();
        CertManifest {
            build: [0x10; 32],
            host_profile_digest: [0x30; 32],
            entries: vec![CertManifestEntry {
                container_blake3: raw_bytes,
                wave32: 1,
                flags: 0,
                rules: [1; 32],
                translated_blake3: *blake3::hash(b"same-out").as_bytes(),
            }],
        }
        .write_atomic(&prov_old.join(PROVENANCE_FILE))
        .unwrap();
        assert!(
            emit(
                &folder_out,
                None,
                None,
                Some(&prov_old),
                Some(&prov_old),
                Some(&encode_hex(&[0x10; 32])),
                Some(&encode_hex(&[0x20; 32])),
                Some(&encode_hex(&[0x30; 32])),
            )
            .is_err()
        );
        assert!(!folder_out.exists());

        let _ = std::fs::remove_dir_all(&folder);
    }
}
