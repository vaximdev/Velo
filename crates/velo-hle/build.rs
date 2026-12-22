use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

const TARGET_TRIPLE_VARS: &[&str] = &["CC", "CFLAGS", "AR"];

const DECODER_SOURCES: &[&str] = &[
    "celt/bands.c",
    "celt/celt.c",
    "celt/celt_decoder.c",
    "celt/celt_lpc.c",
    "celt/cwrs.c",
    "celt/entcode.c",
    "celt/entdec.c",
    "celt/entenc.c",
    "celt/kiss_fft.c",
    "celt/laplace.c",
    "celt/mathops.c",
    "celt/mdct.c",
    "celt/modes.c",
    "celt/pitch.c",
    "celt/quant_bands.c",
    "celt/rate.c",
    "celt/vq.c",
    "silk/CNG.c",
    "silk/LPC_analysis_filter.c",
    "silk/LPC_fit.c",
    "silk/LPC_inv_pred_gain.c",
    "silk/NLSF2A.c",
    "silk/NLSF_decode.c",
    "silk/NLSF_stabilize.c",
    "silk/NLSF_unpack.c",
    "silk/PLC.c",
    "silk/bwexpander.c",
    "silk/bwexpander_32.c",
    "silk/code_signs.c",
    "silk/dec_API.c",
    "silk/decode_core.c",
    "silk/decode_frame.c",
    "silk/decode_indices.c",
    "silk/decode_parameters.c",
    "silk/decode_pitch.c",
    "silk/decode_pulses.c",
    "silk/decoder_set_fs.c",
    "silk/gain_quant.c",
    "silk/init_decoder.c",
    "silk/lin2log.c",
    "silk/log2lin.c",
    "silk/pitch_est_tables.c",
    "silk/resampler.c",
    "silk/resampler_private_AR2.c",
    "silk/resampler_private_IIR_FIR.c",
    "silk/resampler_private_down_FIR.c",
    "silk/resampler_private_up2_HQ.c",
    "silk/resampler_rom.c",
    "silk/shell_coder.c",
    "silk/sort.c",
    "silk/stereo_MS_to_LR.c",
    "silk/stereo_decode_pred.c",
    "silk/sum_sqr_shift.c",
    "silk/table_LSF_cos.c",
    "silk/tables_LTP.c",
    "silk/tables_NLSF_CB_NB_MB.c",
    "silk/tables_NLSF_CB_WB.c",
    "silk/tables_gain.c",
    "silk/tables_other.c",
    "silk/tables_pitch_lag.c",
    "silk/tables_pulses_per_block.c",
    "src/opus.c",
    "src/opus_decoder.c",
];

const X86_BASELINE_SOURCES: &[&str] = &[
    "celt/x86/x86_celt_map.c",
    "celt/x86/pitch_sse.c",
    "celt/x86/vq_sse2.c",
];

const X86_AVX2_SOURCES: &[&str] = &["celt/x86/pitch_avx.c"];

const X86_V3_FEATURES: &[(&str, &str)] = &[
    ("avx", "-mavx"),
    ("avx2", "-mavx2"),
    ("fma", "-mfma"),
    ("f16c", "-mf16c"),
    ("bmi1", "-mbmi"),
    ("bmi2", "-mbmi2"),
    ("lzcnt", "-mlzcnt"),
    ("movbe", "-mmovbe"),
    ("popcnt", "-mpopcnt"),
    ("sse4.1", "-msse4.1"),
    ("sse4.2", "-msse4.2"),
    ("ssse3", "-mssse3"),
];

const MDCT_DISPATCH: &str = r#"
#define clt_mdct_backward_c velo_mdct_base
#include "celt/mdct.c"
#undef clt_mdct_backward_c
#define ARGS const mdct_lookup *l, kiss_fft_scalar *in, kiss_fft_scalar *out, \
             const opus_val16 *window, int overlap, int shift, int stride, int arch
void velo_mdct_avx2(ARGS);
void clt_mdct_backward_c(ARGS) {
    if (arch >= 4)
        velo_mdct_avx2(l, in, out, window, overlap, shift, stride, arch);
    else
        velo_mdct_base(l, in, out, window, overlap, shift, stride, arch);
}
"#;

const MDCT_AVX2: &str = r#"
#define clt_mdct_backward_c velo_mdct_avx2
#define clt_mdct_forward_c velo_mdct_forward_avx2
#define opus_fft_impl velo_fft_impl_avx2
#define opus_fft_c velo_fft_avx2
#define opus_ifft_c velo_ifft_avx2
#include "celt/kiss_fft.c"
#include "celt/mdct.c"
"#;

const CPU_PROBE: &str = r#"
#define opus_select_arch velo_cpu_arch
#include "celt/x86/x86cpu.c"
#undef opus_select_arch
int opus_select_arch(void) {
    int arch = velo_cpu_arch();
    if (arch >= 4) {
        int regs[4];
        __cpuid(regs, 1);
        if (!(regs[2] & (1 << 27)) || (_xgetbv(0) & 6) != 6)
            return 3;
    }
    return arch;
}
"#;

struct Unit {
    source: PathBuf,
    extra: Vec<&'static str>,
}

fn target_var(name: &str) -> Option<String> {
    let target = env::var("TARGET").unwrap_or_default();
    let keys = [
        format!("{name}_{target}"),
        format!("{name}_{}", target.replace('-', "_")),
        format!("TARGET_{name}"),
        name.to_owned(),
    ];
    keys.iter().find_map(|lookup_key| {
        env::var(lookup_key)
            .ok()
            .filter(|item| !item.trim().is_empty())
    })
}

struct Compiler {
    program: String,
    prefix: Vec<String>,
}

impl Compiler {
    fn parse(contents: &str) -> Option<Self> {
        let mut data_words = contents.split_whitespace().map(str::to_owned);
        Some(Self {
            program: data_words.next()?,
            prefix: data_words.collect(),
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.prefix);
        command
    }
}

fn is_clang_cl(compiler: &Compiler) -> bool {
    compiler
        .command()
        .arg("--version")
        .output()
        .is_ok_and(|out| {
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("clang")
        })
}

fn debug_info() -> bool {
    !matches!(
        std::env::var("DEBUG").as_deref(),
        Ok("0" | "false" | "none") | Err(_)
    )
}

fn target_features() -> Vec<String> {
    env::var("CARGO_CFG_TARGET_FEATURE")
        .unwrap_or_default()
        .split(',')
        .map(str::to_owned)
        .collect()
}

struct Config {
    compiler: Compiler,
    cflags: Vec<OsString>,
    prefix_maps: Vec<(PathBuf, &'static str)>,
    avx2_everywhere: bool,
    isa: Vec<&'static str>,
}

fn prefix_maps(
    compiler: &Compiler,
    root: &Path,
    out_folder: &Path,
    cflags: &[OsString],
) -> Vec<(PathBuf, &'static str)> {
    let mut maps = vec![
        (root.to_path_buf(), "opus-1.5.2"),
        (out_folder.to_path_buf(), "velo-opus"),
    ];
    if let Ok(out) = compiler
        .command()
        .arg("/clang:-print-resource-dir")
        .output()
        && out.status.success()
    {
        let folder = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !folder.is_empty() {
            maps.push((PathBuf::from(folder), "clang"));
        }
    }
    for pair in cflags.windows(2) {
        if matches!(pair[0].to_str(), Some("/imsvc" | "-imsvc")) {
            maps.push((PathBuf::from(&pair[1]), "sdk"));
        }
    }
    maps
}

fn base_flags(root: &Path, config: &Config) -> Vec<OsString> {
    let mut flag_bits = config.cflags.clone();
    let crt = if target_features().iter().any(|item| item == "crt-static") {
        "/MT"
    } else {
        "/MD"
    };
    for flag in [
        "/nologo",
        "/c",
        "/O2",
        "/GS-",
        "/W0",
        crt,
        "/clang:-O3",
        "/clang:-ffp-contract=fast",
        "/clang:-fno-math-errno",
        "/clang:-gno-codeview-command-line",
    ] {
        flag_bits.push(flag.into());
    }
    for (origin, destination) in &config.prefix_maps {
        let mut flag = OsString::from("/clang:-ffile-prefix-map=");
        flag.push(origin.as_os_str());
        flag.push("=");
        flag.push(destination);
        flag_bits.push(flag);
    }
    flag_bits.push("/clang:-fdebug-compilation-dir=.".into());
    if debug_info() {
        flag_bits.push("/Z7".into());
    }
    for define in [
        "OPUS_BUILD",
        "USE_ALLOCA",
        "HAVE_LRINTF",
        "HAVE_LRINT",
        "FLOAT_APPROX",
        "OPUS_HAVE_RTCD",
        "CPU_INFO_BY_C",
        "OPUS_X86_MAY_HAVE_SSE",
        "OPUS_X86_MAY_HAVE_SSE2",
        "OPUS_X86_PRESUME_SSE",
        "OPUS_X86_PRESUME_SSE2",
        "OPUS_X86_MAY_HAVE_SSE4_1",
        "OPUS_X86_MAY_HAVE_AVX2",
    ] {
        flag_bits.push(format!("-D{define}").into());
    }
    if config.avx2_everywhere {
        flag_bits.push("-DOPUS_X86_PRESUME_SSE4_1".into());
        flag_bits.push("-DOPUS_X86_PRESUME_AVX2".into());
    }
    if env::var("CARGO_CFG_DEBUG_ASSERTIONS").is_ok() {
        flag_bits.push("-DENABLE_HARDENING".into());
    }
    for folder in ["include", ".", "celt", "silk", "silk/float", "src"] {
        let mut flag = OsString::from("-I");
        flag.push(root.join(folder).as_os_str());
        flag_bits.push(flag);
    }
    flag_bits.extend(config.isa.iter().map(OsString::from));
    flag_bits
}

fn compile_all(root: &Path, out_folder: &Path, units: &[Unit], config: &Config) -> Vec<PathBuf> {
    let names: Vec<String> = units
        .iter()
        .map(|unit| {
            let relative = unit
                .source
                .strip_prefix(root)
                .or_else(|_| unit.source.strip_prefix(out_folder))
                .unwrap();
            format!(
                "{}.obj",
                relative.to_string_lossy().replace(['/', '\\'], "_")
            )
        })
        .collect();
    let flag_bits = base_flags(root, config);
    let following = AtomicUsize::new(0);
    let tasks = env::var("NUM_JOBS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(4usize)
        .clamp(1, 32);
    let failure = Mutex::new(None::<String>);
    thread::scope(|scope| {
        for _ in 0..tasks {
            scope.spawn(|| {
                loop {
                    let add = following.fetch_add(1, Ordering::Relaxed);
                    let Some(unit) = units.get(add) else { break };
                    let out = config
                        .compiler
                        .command()
                        .current_dir(out_folder)
                        .args(&flag_bits)
                        .args(&unit.extra)
                        .arg(&unit.source)
                        .arg(format!("/Fo{}", names[add]))
                        .output();
                    let failed = match out {
                        Ok(out) if out.status.success() => None,
                        Ok(out) => Some(format!(
                            "{}: {}{}",
                            unit.source.display(),
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        )),
                        Err(error) => Some(format!("{}: {error}", unit.source.display())),
                    };
                    if let Some(notice) = failed {
                        failure.lock().unwrap().get_or_insert(notice);
                        break;
                    }
                }
            });
        }
    });
    if let Some(notice) = failure.into_inner().unwrap() {
        panic!("libopus: {notice}");
    }
    names.iter().map(|name| out_folder.join(name)).collect()
}

fn archive(objects: &[PathBuf], lib: &Path) {
    let archiver = target_var("AR").unwrap_or_else(|| "llvm-lib".to_owned());
    let _ = fs::remove_file(lib);
    let stem = Path::new(&archiver)
        .file_stem()
        .map(|item| item.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut command = Command::new(&archiver);
    if stem == "lib" || stem == "llvm-lib" {
        let mut os_string = OsString::from("/OUT:");
        os_string.push(lib.as_os_str());
        command.arg("/nologo").arg(os_string);
    } else {
        command.arg("crs").arg(lib);
    }
    let status = command
        .args(objects)
        .status()
        .unwrap_or_else(|error| panic!("libopus: {archiver}: {error}"));
    assert!(status.success(), "libopus: {archiver} failed");
}

fn build_opus(compiler: Compiler, out_folder: &Path) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("third-party")
        .join("opus-1.5.2");
    let root = root.canonicalize().unwrap_or(root);
    println!("cargo:rerun-if-changed={}", root.display());
    assert!(
        root.join("include").join("opus.h").exists(),
        "libopus: no sources at {}",
        root.display()
    );
    let features = target_features();
    let avx2_everywhere = features.iter().any(|this_feature| this_feature == "avx2")
        && features.iter().any(|this_feature| this_feature == "fma");
    let isa: Vec<&'static str> = if avx2_everywhere {
        X86_V3_FEATURES
            .iter()
            .filter(|(feature, _)| features.iter().any(|this_feature| this_feature == feature))
            .map(|&(_, flag)| flag)
            .collect()
    } else {
        Vec::new()
    };
    let generated = |name: &str, contents: &str| {
        let file_path = out_folder.join(name);
        if fs::read_to_string(&file_path).ok().as_deref() != Some(contents) {
            fs::write(&file_path, contents).unwrap();
        }
        file_path
    };
    let plain = |source: PathBuf| Unit {
        source,
        extra: Vec::new(),
    };
    let avx2 = |source: PathBuf| Unit {
        source,
        extra: vec!["-mavx", "-mavx2", "-mfma"],
    };
    let mut units: Vec<Unit> = DECODER_SOURCES
        .iter()
        .filter(|src| avx2_everywhere || **src != "celt/mdct.c")
        .map(|src| plain(root.join(src)))
        .collect();
    units.extend(X86_BASELINE_SOURCES.iter().map(|src| plain(root.join(src))));
    units.extend(X86_AVX2_SOURCES.iter().map(|src| avx2(root.join(src))));
    if !avx2_everywhere {
        units.push(plain(generated("cpu_probe.c", CPU_PROBE)));
        units.push(plain(generated("mdct_dispatch.c", MDCT_DISPATCH)));
        units.push(avx2(generated("mdct_avx2.c", MDCT_AVX2)));
    }
    let cflags: Vec<OsString> = target_var("CFLAGS")
        .unwrap_or_default()
        .split_whitespace()
        .map(OsString::from)
        .collect();
    let config = Config {
        prefix_maps: prefix_maps(&compiler, &root, out_folder, &cflags),
        compiler,
        cflags,
        avx2_everywhere,
        isa,
    };
    let objects = compile_all(&root, out_folder, &units, &config);
    archive(&objects, &out_folder.join("opus.lib"));
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(native_opus)");
    println!("cargo:rerun-if-changed=build.rs");
    for variable in TARGET_TRIPLE_VARS {
        println!("cargo:rerun-if-env-changed={variable}");
        println!("cargo:rerun-if-env-changed=TARGET_{variable}");
        println!("cargo:rerun-if-env-changed={variable}_x86_64_pc_windows_msvc");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("x86_64")
    {
        return;
    }
    let cc = target_var("CC").unwrap_or_else(|| "clang-cl".to_owned());
    let Some(compiler) = Compiler::parse(&cc).filter(is_clang_cl) else {
        println!("cargo:warning=libopus: {cc} is not clang-cl; the pure-Rust Opus decoder is used");
        return;
    };
    let out_folder = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    build_opus(compiler, &out_folder);
    println!("cargo:rustc-cfg=native_opus");
    println!("cargo:rustc-link-search=native={}", out_folder.display());
    println!("cargo:rustc-link-lib=static=opus");
}
