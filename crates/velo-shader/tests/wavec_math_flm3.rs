//! Wave C Lane 1 verification & telemetry harness for `VELO_FAST_FP` (`strict_fp_insts`)
//! and `VELO_FLM3_FAST` (sound `FLM3` + depth-3 finite-taint with `CLASS_CONE_MUL`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use velo_shader::emit::{
    FastFpMode, set_host_amd, set_host_max_wave, set_host_native_16bit, set_host_nvidia,
    set_host_nvidia_windows, translate, with_fast_fp, with_flm3_fast,
};

const WAVEC_TARGETS: &[&str] = &[
    "60aa3af5", "1cd9bc63", "a9a0b814", "48e74d16", "6318f669", "b3756505", "2af15279", "d4f7cbbb",
    "2dc364df", "34fb51b8", "940c2635", "f0c91b4d", "43e24028", "43fc2af1", "6697dff1", "191ecaed",
];

fn corpus_dir() -> PathBuf {
    PathBuf::from("./shader-corpus")
}

fn dxc_path() -> PathBuf {
    PathBuf::from("dxc")
}

fn dxv_path() -> PathBuf {
    PathBuf::from("dxv")
}

fn find_by_prefix(folder: &Path, prefix: &str) -> Option<(String, PathBuf)> {
    for record in fs::read_dir(folder).ok()? {
        let file_path = record.ok()?.path();
        let stem = file_path.file_stem()?.to_string_lossy().into_owned();
        if stem.starts_with(prefix) && file_path.extension().is_some_and(|value| value == "dxbc") {
            return Some((stem, file_path));
        }
    }
    None
}

fn init_nvidia_host() {
    set_host_nvidia(true);
    set_host_nvidia_windows(true);
    set_host_amd(false);
    set_host_max_wave(32);
    set_host_native_16bit(true);
}

fn dxv_validate(dxil: &[u8], marker: &str) -> Result<(), String> {
    let dxv = dxv_path();
    if !dxv.exists() {
        return Ok(());
    }
    let scratch = env::temp_dir().join(format!("velo_wc1_{}_{marker}.dxil", process::id()));
    fs::write(&scratch, dxil).map_err(|error| format!("write {marker}: {error}"))?;
    let out = Command::new(&dxv)
        .arg(&scratch)
        .env("LD_LIBRARY_PATH", "")
        .output()
        .map_err(|error| format!("exec dxv {marker}: {error}"))?;
    let _ = fs::remove_file(&scratch);
    if !out.status.success() {
        return Err(format!(
            "dxv FAIL {marker}: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

#[derive(Default, Debug)]
struct IrMetrics {
    ir_insts: usize,
    fmul_fast: usize,
    fmul_total: usize,
    fadd_fast: usize,
    fadd_total: usize,
    fsub_fast: usize,
    fsub_total: usize,
    fmf_nsz_arcp: usize,
    fcmp_oeq0: usize,
    selects: usize,
}

fn dump_ir_metrics(dxil: &[u8], marker: &str) -> Result<(IrMetrics, String), String> {
    let dxc = dxc_path();
    let scratch = env::temp_dir().join(format!("velo_wc1_ir_{}_{marker}.dxil", process::id()));
    fs::write(&scratch, dxil).map_err(|error| format!("write {marker}: {error}"))?;
    let out = Command::new(&dxc)
        .args(["-dumpbin", scratch.to_str().unwrap()])
        .env("LD_LIBRARY_PATH", "")
        .output()
        .map_err(|error| format!("exec dxc {marker}: {error}"))?;
    let _ = fs::remove_file(&scratch);
    if !out.status.success() {
        return Err(format!(
            "dxc -dumpbin FAIL {marker}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let contents = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut ir_metrics = IrMetrics::default();
    let mut in_main = false;
    for text_line in contents.lines() {
        let trim_result = text_line.trim();
        if trim_result.starts_with("define void @main()") {
            in_main = true;
            continue;
        }
        if in_main && trim_result == "}" {
            in_main = false;
            continue;
        }
        if !in_main
            || trim_result.is_empty()
            || trim_result.starts_with(";")
            || trim_result.ends_with(":")
        {
            continue;
        }
        ir_metrics.ir_insts += 1;
        if trim_result.contains(" = fmul ") {
            ir_metrics.fmul_total += 1;
            if trim_result.contains(" = fmul fast ") {
                ir_metrics.fmul_fast += 1;
            }
            if trim_result.contains(" nsz arcp ") {
                ir_metrics.fmf_nsz_arcp += 1;
            }
        } else if trim_result.contains(" = fadd ") {
            ir_metrics.fadd_total += 1;
            if trim_result.contains(" = fadd fast ") {
                ir_metrics.fadd_fast += 1;
            }
            if trim_result.contains(" nsz arcp ") {
                ir_metrics.fmf_nsz_arcp += 1;
            }
        } else if trim_result.contains(" = fsub ") {
            ir_metrics.fsub_total += 1;
            if trim_result.contains(" = fsub fast ") {
                ir_metrics.fsub_fast += 1;
            }
            if trim_result.contains(" nsz arcp ") {
                ir_metrics.fmf_nsz_arcp += 1;
            }
        }
        if trim_result.contains("fcmp oeq float") && trim_result.contains(", 0.000000e+00") {
            ir_metrics.fcmp_oeq0 += 1;
        }
        if trim_result.contains(" = select ") {
            ir_metrics.selects += 1;
        }
    }
    Ok((ir_metrics, contents))
}

#[test]
fn wavec_key_shaders_dramatic_oeq0_and_fast_fp_reduction() {
    let folder = corpus_dir();
    if !folder.exists() || !dxc_path().exists() {
        eprintln!("skipping corpus test: corpus or dxc missing");
        return;
    }
    init_nvidia_host();
    let fast_flm_targets = [
        "60aa3af5", "1cd9bc63", "a9a0b814", "48e74d16", "b3756505", "f0c91b4d", "191ecaed",
    ];
    let sound_pinned = ["2dc364df", "34fb51b8", "940c2635"];
    for prefix in fast_flm_targets.iter().chain(sound_pinned.iter()) {
        let (stem, file_path) = find_by_prefix(&folder, prefix).expect(prefix);
        let raw_bytes = fs::read(&file_path).unwrap();

        let off = with_fast_fp(FastFpMode::Off, || {
            with_flm3_fast(false, || translate(&raw_bytes).unwrap())
        });
        let full = with_fast_fp(FastFpMode::Full, || {
            with_flm3_fast(true, || translate(&raw_bytes).unwrap())
        });
        dxv_validate(&full.dxil, &format!("{prefix}_full")).unwrap();

        let (m_off, _) = dump_ir_metrics(&off.dxil, &format!("{prefix}_off")).unwrap();
        let (m_full, ir_full) = dump_ir_metrics(&full.dxil, &format!("{prefix}_full")).unwrap();
        eprintln!(
            "{stem}: insts {} -> {} | oeq0 {} -> {} | select {} -> {} | fmul_fast {} -> {}/{}",
            m_off.ir_insts,
            m_full.ir_insts,
            m_off.fcmp_oeq0,
            m_full.fcmp_oeq0,
            m_off.selects,
            m_full.selects,
            m_off.fmul_fast,
            m_full.fmul_fast,
            m_full.fmul_total
        );
        if sound_pinned.contains(prefix) {
            assert_eq!(
                m_full.fcmp_oeq0, m_off.fcmp_oeq0,
                "{prefix}: SOUND_LEGACY_MULS shader must keep exact sound oeq0 count"
            );
        } else if *prefix == "60aa3af5" {
            // Quad pruning removes four sites in both arms. Pin the new absolute count
            // and reduction ratio (426 → 108 guards, previously 554 → 131).
            let samples = ir_full
                .lines()
                .filter(|text_line| {
                    text_line.contains("call ")
                        && (text_line.contains("@dx.op.sample")
                            || text_line.contains("@dx.op.textureGather"))
                })
                .count();
            assert!(
                samples <= 44,
                "{prefix}: expected at most 44 samples, got {samples}"
            );
            assert!(
                m_full.fcmp_oeq0 <= 108 && m_full.fcmp_oeq0 * 426 <= m_off.fcmp_oeq0 * 108,
                "{prefix}: expected at least the 426 -> 108 reduction after quad pruning, got {} -> {}",
                m_off.fcmp_oeq0,
                m_full.fcmp_oeq0
            );
        } else {
            assert!(
                m_full.fcmp_oeq0 * 4 <= m_off.fcmp_oeq0,
                "{prefix}: expected >=75% oeq0 reduction, got {} -> {}",
                m_off.fcmp_oeq0,
                m_full.fcmp_oeq0
            );
        }
        assert!(
            m_full.fmul_fast > 0 && m_off.fmul_fast == 0,
            "{prefix}: expected fmul fast 0 -> >0, got {} -> {}",
            m_off.fmul_fast,
            m_full.fmul_fast
        );
    }
}

#[test]
#[ignore = "dumps 16 Wave C targets + IR metrics across all modes for sm_120 SASS runner"]
fn wavec_dump_16_targets_for_sm120() {
    let folder = corpus_dir();
    assert!(folder.exists(), "corpus dir missing");
    init_nvidia_host();

    let out_root = PathBuf::from("/tmp/wc1-math-diag");
    let dxil_folder = out_root.join("dxil");
    let _ = fs::remove_dir_all(&out_root);
    fs::create_dir_all(&dxil_folder).unwrap();

    let modes: &[(&str, FastFpMode, bool)] = &[
        ("stock_sound", FastFpMode::Off, false),
        ("fast_safe_flm_off", FastFpMode::Safe, false),
        ("fast_full_flm_off", FastFpMode::Full, false),
        ("fast_off_flm_on", FastFpMode::Off, true),
        ("fast_safe_flm_on", FastFpMode::Safe, true),
        ("fast_full_flm_on", FastFpMode::Full, true),
    ];

    let mut batch_items = Vec::new();
    let mut summary = String::new();
    summary.push_str("hash\tvariant\tdxil_bytes\tir_insts\tfmul_fast\tfmul_tot\tfadd_fast\tfsub_fast\tnsz_arcp\toeq0\tselect\n");

    for &prefix in WAVEC_TARGETS {
        let (stem, file_path) =
            find_by_prefix(&folder, prefix).unwrap_or_else(|| panic!("missing target {prefix}"));
        let raw_bytes = fs::read(&file_path).unwrap();
        let mut variants = Vec::new();

        for &(vname, fp_mode, flm_fast) in modes {
            let hs = with_fast_fp(fp_mode, || {
                with_flm3_fast(flm_fast, || translate(&raw_bytes).unwrap())
            });
            dxv_validate(&hs.dxil, &format!("{prefix}_{vname}")).unwrap();
            let (m, contents) = dump_ir_metrics(&hs.dxil, &format!("{prefix}_{vname}")).unwrap();
            if prefix == "6318f669" && (vname == "fast_safe_flm_on" || vname == "fast_full_flm_on")
            {
                // Save sample IR lines for fast_safe vs fast_full inspection
                let sample: Vec<&str> = contents
                    .lines()
                    .filter(|text_line| {
                        text_line.contains(" = fmul ") || text_line.contains(" = fadd ")
                    })
                    .take(10)
                    .collect();
                eprintln!("=== 6318f669 {vname} sample ===\n{}", sample.join("\n"));
            }
            let fname = format!("{stem}.{vname}.dxil");
            fs::write(dxil_folder.join(&fname), &hs.dxil).unwrap();
            variants.push(format!(
                "        {{\"name\": \"{vname}\", \"dxil\": \"C:/velo-ci/wc1-math-sass/dxil/{fname}\"}}"
            ));
            summary.push_str(&format!(
                "{prefix}\t{vname}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                hs.dxil.len(),
                m.ir_insts,
                m.fmul_fast,
                m.fmul_total,
                m.fadd_fast,
                m.fsub_fast,
                m.fmf_nsz_arcp,
                m.fcmp_oeq0,
                m.selects
            ));
        }

        batch_items.push(format!(
            "    {{\n      \"id\": \"{stem}\",\n      \"variants\": [\n{}\n      ]\n    }}",
            variants.join(",\n")
        ));
    }

    let batch_json = format!(
        "{{\n  \"baseline_variant\": \"stock_sound\",\n  \"items\": [\n{}\n  ]\n}}\n",
        batch_items.join(",\n")
    );
    fs::write(out_root.join("batch.json"), batch_json).unwrap();
    fs::write(out_root.join("ir_metrics.tsv"), &summary).unwrap();
    eprintln!("{summary}");
}

#[test]
#[ignore = "full 2,527-shader corpus + dxv gate across full and safe modes"]
fn wavec_full_2527_corpus_dxv_gate() {
    let folder = corpus_dir();
    assert!(folder.exists(), "corpus dir missing");
    assert!(dxv_path().exists(), "dxv binary missing");
    init_nvidia_host();

    let mut files: Vec<PathBuf> = fs::read_dir(&folder)
        .unwrap()
        .filter_map(|this_folder| this_folder.ok().map(|item| item.path()))
        .filter(|item| item.extension().is_some_and(|value| value == "dxbc"))
        .collect();
    files.sort();
    let total = files.len();
    assert_eq!(total, 2527, "expected full 2,527-shader corpus");

    let mode_text = env::var("WAVEC_CORPUS_MODE").unwrap_or_else(|_| "full".to_owned());
    let (fp_mode, flm_fast) = match mode_text.as_str() {
        "safe" => (FastFpMode::Safe, true),
        "sound" => (FastFpMode::Off, false),
        _ => (FastFpMode::Full, true),
    };

    let threads = std::thread::available_parallelism()
        .map(|item| item.get().min(16))
        .unwrap_or(8);
    let index = AtomicUsize::new(0);
    let atomic_usize = AtomicUsize::new(0);
    let preexisting = AtomicUsize::new(0);
    let errs: std::sync::Mutex<BTreeMap<String, String>> = std::sync::Mutex::new(BTreeMap::new());

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let add = index.fetch_add(1, Ordering::Relaxed);
                    if add >= total {
                        break;
                    }
                    let file_path = &files[add];
                    let stem = file_path
                        .file_stem()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    let raw_bytes = fs::read(file_path).unwrap();
                    let resource = with_fast_fp(fp_mode, || {
                        with_flm3_fast(flm_fast, || translate(&raw_bytes))
                    });
                    match resource {
                        Ok(hs) => match dxv_validate(&hs.dxil, &format!("{mode_text}_{stem}")) {
                            Ok(()) => {
                                atomic_usize.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(error) => {
                                let base = with_fast_fp(FastFpMode::Off, || {
                                    with_flm3_fast(false, || translate(&raw_bytes))
                                });
                                if let Ok(bhs) = base
                                    && dxv_validate(&bhs.dxil, &format!("base_{stem}")).is_err()
                                {
                                    preexisting.fetch_add(1, Ordering::Relaxed);
                                    atomic_usize.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    errs.lock()
                                        .unwrap()
                                        .insert(stem, format!("REGRESSION {error}"));
                                }
                            }
                        },
                        Err(error) => {
                            errs.lock()
                                .unwrap()
                                .insert(stem, format!("translate err: {error}"));
                        }
                    }
                }
            });
        }
    });

    let errs = errs.into_inner().unwrap();
    let ok_n = atomic_usize.load(Ordering::Relaxed);
    let pre_n = preexisting.load(Ordering::Relaxed);
    eprintln!(
        "WAVEC CORPUS DXV ({mode_text}): {ok_n}/{total} PASS (dxv_ok={}, preexisting_base_fail={pre_n}), {} REGRESSIONS",
        ok_n - pre_n,
        errs.len()
    );
    for (k, v) in errs.iter().take(20) {
        eprintln!("  FAIL {k}: {v}");
    }
    assert!(errs.is_empty(), "{} corpus shaders failed", errs.len());
}
