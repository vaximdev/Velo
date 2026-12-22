//! Exports the two data symbols the D3D12 loader reads to pick the Agility
//! SDK's runtime (`src/agility.rs`), and compiles the replacement shaders.
//!
//! The replacement shaders (`shaders/replace/`, its `README.md`) are loaded
//! by the layer from `target/shader-replace/`, compiled. They are compiled
//! here so that no build of the program leaves them out or behind their
//! sources: each `<16 hex>.<stage>.hlsl` into `<16 hex>.<stage>.dxil` when
//! that is missing or older than the source or than any include (`*.hlsli`,
//! `*.h` under `shaders/`); and a `.views` or `.interface` file beside a
//! source is copied beside the output. A file that fails, or is misnamed,
//! fails the build.
//!
//! The compiler is dxc: the one `DXC` names, else on a Windows host the
//! newest of the Windows Kits, else `dxc` on the path. Flags: `-O3` (dxc's
//! default, stated); validation on, which also writes the container's hash
//! (native D3D12 refuses a container without one outside developer mode);
//! `-Qstrip_reflect` drops the reflection part, which no runtime reads;
//! `-Qstrip_debug` defensively ensures no debug container section is emitted
//! (without `-Zi`/`-Zs`, current SDK 10.0.26100 emits none, keeping `.dxil`
//! outputs byte-for-byte identical).
//!
//! The script runs again when anything under `shaders/` changes, and when
//! the output folder does: a compiled file taken out of it (to see a fault
//! go with a replacement) is put back by the next build. A build that
//! wrote into that folder is therefore followed by one more run of the
//! script, which writes nothing.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::SystemTime;

#[path = "src/replace_build_flags.rs"]
mod replace_build_flags;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/replace_build_flags.rs");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
        // A `winmm.dll` proxy beside the program is loaded by `mods::load_early`,
        // not while Windows starts the process: mods that read the host's
        // name then see `VELO_HOST_NAME` (`src/host_name.rs`).
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:winmm.dll");
        // Choose the XInput module before its first call so a third-party XInput proxy
        // does not bootstrap a plugin host from DllMain before title startup.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:xinput1_4.dll");
        // Windows reads `D3D12SDKVersion` when `d3d12.dll` is loaded: on
        // its first use, after `agility::choose` set it in `main`.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:d3d12.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    replacements();
    source_commit();
}

fn source_commit() {
    let git = |arguments: &[&str]| {
        Command::new("git")
            .args(arguments)
            .output()
            .ok()
            .filter(|item| item.status.success())
            .and_then(|value| String::from_utf8(value.stdout).ok())
            .map(|item| item.trim().to_owned())
            .filter(|item| !item.is_empty())
    };
    let branch = git(&["symbolic-ref", "-q", "HEAD"]);
    for name in ["HEAD", "packed-refs"].into_iter().chain(branch.as_deref()) {
        if let Some(file_path) =
            git(&["rev-parse", "--git-path", name]).filter(|item| Path::new(item).exists())
        {
            println!("cargo:rerun-if-changed={file_path}");
        }
    }
    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=VELO_SOURCE_COMMIT={commit}");
}

/// A replacement's stage names and dxc's target profiles.
const STAGES: [(&str, &str); 4] = [
    ("compute", "cs_6_6"),
    ("pixel", "ps_6_6"),
    ("vertex", "vs_6_6"),
    ("mesh", "ms_6_6"),
];

/// The target profile of a file named `<16 hex>.<stage>` (without its
/// extension); `None` for any other name.
fn profile(name: &str) -> Option<&'static str> {
    let (digest, stage) = name.split_once('.')?;
    // `<hash>.<stage>.hdr`: native HDR tone mapping replacement (`velo_gpu::tonemap`).
    let stage = stage
        .strip_suffix(".hdr")
        .or_else(|| stage.strip_suffix(".vignette"))
        .unwrap_or(stage);
    if digest.len() != 16
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    STAGES.iter().find(|(s, _)| *s == stage).map(|(_, p)| *p)
}

fn modified(file_path: &Path) -> Option<SystemTime> {
    fs::metadata(file_path)
        .and_then(|value| value.modified())
        .ok()
}

/// The newest include under `dir`, by modification time.
fn newest_include(folder: &Path, newest: &mut Option<SystemTime>) {
    let in_renodx = folder.components().any(|item| item.as_os_str() == "renodx");
    for record in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = record.path();
        if path.is_dir() {
            newest_include(&path, newest);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("hlsli" | "h")
        ) || (in_renodx
            && path.extension().and_then(|value| value.to_str()) == Some("hlsl"))
        {
            *newest = (*newest).max(modified(&path));
        }
    }
}

fn dxc() -> PathBuf {
    if let Some(named) = env::var_os("DXC").filter(|item| !item.is_empty()) {
        return named.into();
    }
    #[cfg(windows)]
    {
        let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut located: Vec<PathBuf> = fs::read_dir(kits)
            .into_iter()
            .flatten()
            .flatten()
            .map(|version| version.path().join("x64").join("dxc.exe"))
            .filter(|executable| executable.is_file())
            .collect();
        located.sort();
        if let Some(newest) = located.pop() {
            return newest;
        }
    }
    "dxc".into()
}

/// One file compiled; written beside the output and renamed, so a reader
/// never sees half a file, and on failure the old output stays.
fn compile(
    dxc: &Path,
    file_path: &Path,
    destination: &Path,
    profile: &str,
    heap_size: Option<u32>,
    opt_flag: &str,
    extra: &[&str],
    ieee_strict: bool,
) -> Result<(), String> {
    let piece = destination.with_extension("dxil.part");
    let mut command = Command::new(dxc);
    // `-Gis` (IEEE strictness) prevents dxc `-O3` from attaching LLVM `fast`
    // (`nnan ninf nsz`) flags to float ops in replacement shaders, preserving
    // console `v_mul_legacy_f32` (`0 * Inf/NaN -> 0`) and signed-zero guards.
    // Skipped for shaders using `min16*` types because DXIL validation forbids
    // `!dx.precise` on minprecision instructions.
    command.args([
        "-nologo",
        "-T",
        profile,
        "-E",
        "main",
        "-HV",
        "2021",
        opt_flag,
        "-Qstrip_reflect",
        "-Qstrip_debug",
    ]);
    if ieee_strict {
        command.arg("-Gis");
    }
    command.args(extra);
    // RenoDX shader library (`shaders/replace/renodx/`) requires native 16-bit types.
    if !extra.contains(&"-enable-16bit-types")
        && fs::read_to_string(file_path)
            .is_ok_and(|to_string| to_string.contains("#include \"renodx/"))
    {
        command.arg("-enable-16bit-types");
    }
    if env::var_os("CARGO_FEATURE_DIAGNOSTICS").is_none() {
        command.arg("-DVELO_DISABLE_RT_POSITION_TELEMETRY");
    }
    if let Some(size) = heap_size {
        // No -validator-version pin: dxc 1.8 (the current Windows SDK) rejects
        // 1.9, and the DXIL it emits is what every existing replacement uses.
        command.arg(format!("-DVELO_VIEW_HEAP_SIZE={size}u"));
    }
    let run = command
        .arg(file_path)
        .arg("-Fo")
        .arg(&piece)
        .output()
        .map_err(|error| {
            format!(
                "dxc ({}) did not start: {error}; name the compiler in DXC",
                dxc.display()
            )
        })?;
    if !run.status.success() {
        return Err(format!(
            "{}:\n{}",
            file_path.display(),
            String::from_utf8_lossy(&run.stderr)
        ));
    }
    fs::rename(&piece, destination).map_err(|error| format!("{}: {error}", destination.display()))
}

fn dxc_6_10(file_path: &Path) -> Option<PathBuf> {
    if let Some(named) = env::var_os("DXC_6_10").filter(|item| !item.is_empty()) {
        return Some(named.into());
    }
    let out = Command::new(file_path).arg("--version").output().ok()?;
    let contents = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for text_line in contents.lines().chain(stderr.lines()) {
        if let Some(remainder) = text_line.split("dxcompiler.dll:").nth(1) {
            let version = remainder.trim().split_whitespace().next().unwrap_or("");
            let mut pieces = version.split('.');
            if let (Some(maj), Some(minimum)) = (
                pieces.next().and_then(|piece| piece.parse::<u32>().ok()),
                pieces.next().and_then(|piece| piece.parse::<u32>().ok()),
            ) && (maj > 1 || (maj == 1 && minimum >= 10))
            {
                return Some(file_path.to_path_buf());
            }
        }
    }
    None
}

fn parallel_jobs() -> usize {
    if let Ok(value) = env::var("VELO_DXC_JOBS")
        && let Ok(n) = value.trim().parse::<usize>()
    {
        return n.clamp(1, 16);
    }
    thread::available_parallelism().map_or(2, |this_value| this_value.get().min(4))
}

fn replacements() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let shaders = repo.join("shaders");
    let sources = env::var_os("VELO_SHADERS_DIR")
        .filter(|item| !item.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| shaders.join("replace"));
    let output = repo.join("target").join("shader-replace");
    println!("cargo:rerun-if-changed={}", sources.display());
    println!("cargo:rerun-if-env-changed=VELO_SHADERS_DIR");
    println!("cargo:rerun-if-env-changed=DXC");
    println!("cargo:rerun-if-env-changed=DXC_6_10");
    println!("cargo:rerun-if-env-changed=VELO_DXC_JOBS");
    let Ok(entries) = fs::read_dir(&sources) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries.flatten().map(|item| item.path()).collect();
    files.sort();
    let has_sources = files.iter().any(|file_path| {
        file_path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|kind| matches!(kind, "hlsl" | "views" | "interface"))
    });
    if !has_sources {
        return;
    }
    println!("cargo:rerun-if-changed={}", shaders.display());
    println!("cargo:rerun-if-changed={}", output.display());
    fs::create_dir_all(&output).unwrap_or_else(|error| panic!("{}: {error}", output.display()));
    let mut include = None;
    newest_include(&shaders, &mut include);
    let mut failed: Vec<String> = Vec::new();
    let mut tasks: Vec<(
        &Path,
        PathBuf,
        String,
        Option<u32>,
        &'static str,
        &'static [&'static str],
        bool,
        bool,
    )> = Vec::new();
    let mut need_6_10 = false;
    for file_path in &files {
        let (Some(name), Some(kind)) = (
            file_path.file_stem().and_then(|value| value.to_str()),
            file_path.extension().and_then(|value| value.to_str()),
        ) else {
            continue;
        };
        if !matches!(kind, "hlsl" | "views" | "interface") {
            continue;
        }
        let Some(profile) = profile(name) else {
            failed.push(format!(
                "{}: not named <16 hex digits>.<compute|pixel|vertex|mesh>.{kind}",
                file_path.display()
            ));
            continue;
        };
        let origin = modified(file_path);
        if kind != "hlsl" {
            let destination = output.join(format!("{name}.{kind}"));
            if modified(&destination) < origin
                && let Err(error) = fs::copy(file_path, &destination)
            {
                failed.push(format!("{}: {error}", destination.display()));
            }
            continue;
        }
        let source = fs::read_to_string(file_path)
            .unwrap_or_else(|error| panic!("{}: {error}", file_path.display()));
        let extra = replace_build_flags::extra_flags(&source);
        let uses_layout = source
            .lines()
            .any(|text_line| text_line.trim() == "#include \"view_heap_layout.hlsli\"");
        let needs_nvidia_od = name == "191ecaed66eea3b1.compute";
        let uses_6_10 = source.contains("CommittedTriangleObjectPositions");
        let ieee_strict = !source.contains("min16") && !source.contains("#include \"renodx/");
        let variants: Vec<(PathBuf, Option<u32>, &str)> =
            [(output.clone(), uses_layout.then_some(1_000_000), "-O3")]
                .into_iter()
                .chain(uses_layout.then(|| (output.join("heap-2097152"), Some(2_097_152), "-O3")))
                .chain(needs_nvidia_od.then(|| {
                    (
                        output.join("nvidia-od"),
                        uses_layout.then_some(1_000_000),
                        "-Od",
                    )
                }))
                .chain((needs_nvidia_od && uses_layout).then(|| {
                    (
                        output.join("nvidia-od").join("heap-2097152"),
                        Some(2_097_152),
                        "-Od",
                    )
                }))
                .collect();
        for (folder, heap_size, opt_flag) in variants {
            fs::create_dir_all(&folder)
                .unwrap_or_else(|error| panic!("{}: {error}", folder.display()));
            let destination = folder.join(format!("{name}.dxil"));
            if modified(&destination)
                .is_some_and(|created| Some(created) >= origin && Some(created) >= include)
            {
                continue;
            }
            tasks.push((
                file_path.as_path(),
                destination,
                profile.to_owned(),
                heap_size,
                opt_flag,
                extra,
                false,
                ieee_strict,
            ));
        }
        if uses_6_10 {
            let profile_6_10 = profile.replace("_6_6", "_6_10");
            let variants_6_10: Vec<(PathBuf, Option<u32>)> =
                [(output.join("6_10"), uses_layout.then_some(1_000_000))]
                    .into_iter()
                    .chain(
                        uses_layout
                            .then(|| (output.join("6_10").join("heap-2097152"), Some(2_097_152))),
                    )
                    .collect();
            for (folder, heap_size) in variants_6_10 {
                let destination = folder.join(format!("{name}.dxil"));
                if modified(&destination)
                    .is_some_and(|created| Some(created) >= origin && Some(created) >= include)
                {
                    continue;
                }
                need_6_10 = true;
                tasks.push((
                    file_path.as_path(),
                    destination,
                    profile_6_10.clone(),
                    heap_size,
                    "-O3",
                    extra,
                    true,
                    ieee_strict,
                ));
            }
        }
    }
    if !tasks.is_empty() {
        let compiler = dxc();
        let compiler_6_10 = if need_6_10 { dxc_6_10(&compiler) } else { None };
        let mut active_jobs = Vec::with_capacity(tasks.len());
        for task in tasks {
            if task.6 {
                if compiler_6_10.is_some() {
                    if let Some(parent) = task.1.parent() {
                        fs::create_dir_all(parent)
                            .unwrap_or_else(|error| panic!("{}: {error}", parent.display()));
                    }
                    active_jobs.push(task);
                } else {
                    let _ = fs::remove_file(&task.1);
                    println!(
                        "cargo:warning={}: no shader model 6.10 compile (set DXC_6_10 to dxc 1.10 or newer)",
                        task.0.display()
                    );
                }
            } else {
                active_jobs.push(task);
            }
        }
        // Keep large compute shaders (e.g. >150 KiB such as 191ecaed66eea3b1)
        // serialized so peak compiler RAM never stacks across parallel workers (#249).
        const HEAVY_SHADER_BYTES: u64 = 150 * 1024;
        let (serial_jobs, parallel_jobs_list): (Vec<_>, Vec<_>) = active_jobs
            .into_iter()
            .partition(|(origin, _, _, _, _, _, _, _)| {
                fs::metadata(origin).is_ok_and(|value| value.len() > HEAVY_SHADER_BYTES)
            });
        for (origin, destination, profile, heap_size, opt_flag, extra, is_6_10, ieee_strict) in
            serial_jobs
        {
            let tool = if is_6_10 {
                compiler_6_10.as_deref().unwrap()
            } else {
                &compiler
            };
            if let Err(error) = compile(
                tool,
                origin,
                &destination,
                &profile,
                heap_size,
                opt_flag,
                extra,
                ieee_strict,
            ) {
                failed.push(error);
            }
        }
        if !parallel_jobs_list.is_empty() {
            let workers = parallel_jobs().min(parallel_jobs_list.len());
            let following = AtomicUsize::new(0);
            let compile_failed = Mutex::new(Vec::new());
            thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        loop {
                            let index = following.fetch_add(1, Ordering::Relaxed);
                            let Some(&(
                                origin,
                                ref destination,
                                ref profile,
                                heap_size,
                                opt_flag,
                                extra,
                                is_6_10,
                                ieee_strict,
                            )) = parallel_jobs_list.get(index)
                            else {
                                break;
                            };
                            let tool = if is_6_10 {
                                compiler_6_10.as_deref().unwrap()
                            } else {
                                &compiler
                            };
                            if let Err(error) = compile(
                                tool,
                                origin,
                                destination,
                                profile,
                                heap_size,
                                opt_flag,
                                extra,
                                ieee_strict,
                            ) {
                                compile_failed.lock().unwrap().push((index, error));
                            }
                        }
                    });
                }
            });
            let mut compile_failed = compile_failed.into_inner().unwrap();
            compile_failed.sort_by_key(|(index, _)| *index);
            failed.extend(compile_failed.into_iter().map(|(_, e)| e));
        }
    }
    assert!(
        failed.is_empty(),
        "replacement shaders:\n{}",
        failed.join("\n")
    );
}
