//! Verification & corpus/SASS harness for `VELO_BLACKWELL_REG_OPT`
//! (`stock`, `no-ur`, `i32-ur`, `f32-i32-ur`, `ur-only`, `auto`/`1`).

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use velo_shader::emit::{
    blackwell_cliff_table_entries, blackwell_reg_table_digest, set_host_max_wave,
    set_host_native_16bit, set_host_nvidia, translate, with_blackwell_reg_opt,
    with_blackwell_reg_table,
};

const HOT_CLIFF_SHADERS: &[&str] = &[
    "adc5c689", // MS #1 foliage/water cliff (248-255r / 288B / 8w)
    "c89489af", // MS heavy foliage cliff (255r / 8w)
    "b7a81f5b", // MS primary G-buffer (152r / 12w, 5.07x blowup)
    "ba8d52f4", // MS G-buffer (151r / 12w, 4.44x blowup)
    "48e74d16", // PS tiled lighting #1 LMEM spiller (203 MB/f)
    "3e7e04c0", // CS RT Material Eval #1 (238-242r / 8w)
    "eb47e845", // CS RT Material Eval #1 (238-242r / 8w)
    "a53a7977", // CS RT Material Eval W64 (205r / 8w)
];

const CANDIDATE_PROFILES: &[&str] = &[
    "stock",
    "no-ur",
    "i32-ur",
    "f32-i32-ur",
    "ur-only",
    "sink-remat-high",
    "f32-ur-aggr",
    "ur-remat-combo",
];

fn corpus_dir() -> PathBuf {
    PathBuf::from("./shader-corpus")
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

fn dxv_validate(dxil: &[u8], marker: &str) -> Result<(), String> {
    let dxv = dxv_path();
    if !dxv.exists() {
        return Ok(());
    }
    let scratch = env::temp_dir().join(format!("velo_bwreg_{}_{marker}.dxil", process::id()));
    fs::write(&scratch, dxil).map_err(|error| format!("write {marker}: {error}"))?;
    let out = Command::new(&dxv)
        .arg(&scratch)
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

#[test]
fn hot_cliff_shaders_translate_and_pass_dxv_all_modes() {
    let folder = corpus_dir();
    if !folder.exists() {
        return;
    }
    set_host_nvidia(true);
    set_host_max_wave(32);
    set_host_native_16bit(true);

    let mut tested = 0usize;
    let mut changed_any = 0usize;
    for prefix in HOT_CLIFF_SHADERS {
        let Some((digest, file_path)) = find_by_prefix(&folder, prefix) else {
            panic!(
                "missing hot cliff shader prefix {prefix} in {}",
                folder.display()
            );
        };
        let raw_bytes = fs::read(&file_path).expect("read dxbc");
        let default_off = translate(&raw_bytes).expect("default translate");
        let stock =
            with_blackwell_reg_opt("stock", || translate(&raw_bytes)).expect("stock translate");
        let off = with_blackwell_reg_opt("off", || translate(&raw_bytes)).expect("off translate");
        assert_eq!(
            default_off.dxil, stock.dxil,
            "{digest}: env-off must be byte-identical to stock"
        );
        assert_eq!(
            off.dxil, stock.dxil,
            "{digest}: off must be byte-identical to stock"
        );

        let no_ur =
            with_blackwell_reg_opt("no-ur", || translate(&raw_bytes)).expect("no-ur translate");
        let i32_ur =
            with_blackwell_reg_opt("i32-ur", || translate(&raw_bytes)).expect("i32-ur translate");
        let everything =
            with_blackwell_reg_opt("all", || translate(&raw_bytes)).expect("all translate");
        let f32_i32_ur = with_blackwell_reg_opt("f32-i32-ur", || translate(&raw_bytes))
            .expect("f32-i32-ur translate");
        let ur_only =
            with_blackwell_reg_opt("ur-only", || translate(&raw_bytes)).expect("ur-only translate");
        let sink_remat_high = with_blackwell_reg_opt("sink-remat-high", || translate(&raw_bytes))
            .expect("sink-remat-high translate");
        let f32_ur_aggr = with_blackwell_reg_opt("f32-ur-aggr", || translate(&raw_bytes))
            .expect("f32-ur-aggr translate");
        let ur_remat_combo = with_blackwell_reg_opt("ur-remat-combo", || translate(&raw_bytes))
            .expect("ur-remat-combo translate");
        assert_eq!(
            everything.dxil, i32_ur.dxil,
            "{digest}: all must match i32-ur"
        );

        for (marker, dxil) in [
            ("stock", &stock.dxil),
            ("no_ur", &no_ur.dxil),
            ("i32_ur", &i32_ur.dxil),
            ("f32_i32_ur", &f32_i32_ur.dxil),
            ("ur_only", &ur_only.dxil),
            ("sink_remat_high", &sink_remat_high.dxil),
            ("f32_ur_aggr", &f32_ur_aggr.dxil),
            ("ur_remat_combo", &ur_remat_combo.dxil),
        ] {
            dxv_validate(dxil, &format!("{digest}_{marker}")).unwrap();
        }

        if i32_ur.dxil != stock.dxil || f32_i32_ur.dxil != stock.dxil {
            changed_any += 1;
        }
        tested += 1;
    }
    assert_eq!(tested, HOT_CLIFF_SHADERS.len());
    assert!(
        changed_any > 0,
        "VELO_BLACKWELL_REG_OPT must transform at least one hot cliff shader"
    );
}

#[test]
fn blackwell_cliff_table_all_entries_dxv_pass_and_sorted() {
    let entries = blackwell_cliff_table_entries();
    // Table must be strictly ascending by u64 hash for binary_search_by_key.
    for pair in entries.windows(2) {
        assert!(
            pair[0].0 < pair[1].0,
            "BLACKWELL_CLIFF_TABLE not strictly sorted: {:016x} >= {:016x}",
            pair[0].0,
            pair[1].0
        );
    }

    let folder = corpus_dir();
    if !folder.exists() || entries.is_empty() {
        return;
    }
    set_host_nvidia(true);
    set_host_max_wave(32);
    set_host_native_16bit(true);

    // Verify every single entry in BLACKWELL_CLIFF_TABLE passes dxv, matches its
    // explicit profile under both `auto` and `1`, and leaves default-OFF byte-identical.
    let threads = std::thread::available_parallelism()
        .map(|item| item.get().min(16))
        .unwrap_or(4);
    let following = AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::<String>::new());

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let index = following.fetch_add(1, Ordering::Relaxed);
                    if index >= entries.len() {
                        break;
                    }
                    let (digest, prof) = entries[index];
                    let hex = format!("{digest:016x}");
                    let file_path = folder.join(format!("{hex}.dxbc"));
                    let raw_bytes = match fs::read(&file_path) {
                        Ok(b) => b,
                        Err(error) => {
                            failures
                                .lock()
                                .unwrap()
                                .push(format!("{hex}: read {error}"));
                            continue;
                        }
                    };
                    let default_off = translate(&raw_bytes).expect("default translate");
                    let stock =
                        with_blackwell_reg_opt("stock", || translate(&raw_bytes)).expect("stock");
                    if default_off.dxil != stock.dxil {
                        failures
                            .lock()
                            .unwrap()
                            .push(format!("{hex}: env-off diverged from stock"));
                        continue;
                    }
                    let auto =
                        with_blackwell_reg_opt("auto", || translate(&raw_bytes)).expect("auto");
                    let single = with_blackwell_reg_opt("1", || translate(&raw_bytes)).expect("1");
                    let explicit =
                        with_blackwell_reg_opt(prof, || translate(&raw_bytes)).expect("explicit");
                    if auto.dxil != explicit.dxil {
                        failures
                            .lock()
                            .unwrap()
                            .push(format!("{hex}: auto != {prof}"));
                        continue;
                    }
                    if single.dxil != auto.dxil {
                        failures.lock().unwrap().push(format!("{hex}: 1 != auto"));
                        continue;
                    }
                    if explicit.dxil == stock.dxil {
                        failures
                            .lock()
                            .unwrap()
                            .push(format!("{hex}: dead table row ({prof} == stock)"));
                        continue;
                    }
                    if let Err(error) = dxv_validate(&auto.dxil, &format!("{hex}_auto")) {
                        failures.lock().unwrap().push(error);
                    }
                }
            });
        }
    });

    let errs = failures.into_inner().unwrap();
    assert!(
        errs.is_empty(),
        "BLACKWELL_CLIFF_TABLE validation failed ({}): {:?}",
        errs.len(),
        errs
    );
}

#[test]
fn blackwell_reg_table_override_routes_auto_and_updates_digest() {
    let folder = corpus_dir();
    if !folder.exists() {
        return;
    }
    set_host_nvidia(true);
    set_host_max_wave(32);
    set_host_native_16bit(true);

    let (digest, file_path) = find_by_prefix(&folder, "c89489af").expect("anchor c89489af");
    let raw_bytes = fs::read(&file_path).expect("read dxbc");
    let stock = with_blackwell_reg_opt("stock", || translate(&raw_bytes)).expect("stock");
    let combo = with_blackwell_reg_opt("ur-remat-combo", || translate(&raw_bytes)).expect("combo");
    assert_ne!(
        combo.dxil, stock.dxil,
        "{digest}: ur-remat-combo must differ from stock"
    );
    dxv_validate(&combo.dxil, &format!("{digest}_override_combo")).unwrap();

    assert!(blackwell_reg_table_digest().is_none());
    let tsv = format!(
        "# test override
{digest}	ur-remat-combo
"
    );
    with_blackwell_reg_table(Some(&tsv), || {
        assert!(blackwell_reg_table_digest().is_some());
        let auto = with_blackwell_reg_opt("auto", || translate(&raw_bytes)).expect("auto");
        assert_eq!(
            auto.dxil, combo.dxil,
            "{digest}: override table must route auto -> ur-remat-combo"
        );
    });
    assert!(blackwell_reg_table_digest().is_none());
}

#[test]
#[ignore = "Wave 6G 120-shader x 5-profile DXIL + dxv sweep exporter; run with --ignored"]
fn export_w6g_hot_120_dxil_sweep() {
    let folder = corpus_dir();
    assert!(folder.exists(), "corpus dir missing: {}", folder.display());
    let list_path =
        env::var("VELO_W6G_LIST").unwrap_or_else(|_| "/tmp/w6g_hot_hashes.txt".to_string());
    let out_folder =
        PathBuf::from(env::var("VELO_W6G_OUT_DIR").unwrap_or_else(|_| "./sass-sweep".to_string()));
    let dxil_folder = out_folder.join("dxil");
    fs::create_dir_all(&dxil_folder).expect("create dxil out dir");

    let hashes: Vec<String> = fs::read_to_string(&list_path)
        .expect("read hash list")
        .lines()
        .map(str::trim)
        .filter(|item| item.len() == 16)
        .map(ToOwned::to_owned)
        .collect();
    assert!(!hashes.is_empty(), "empty hash list");

    set_host_nvidia(true);
    set_host_max_wave(32);
    set_host_native_16bit(true);

    let threads = std::thread::available_parallelism()
        .map(|item| item.get().min(24))
        .unwrap_or(8);
    let following = AtomicUsize::new(0);
    let table_rows = std::sync::Mutex::new(Vec::<String>::new());
    let dxv_fails = AtomicUsize::new(0);
    let unique_written = AtomicUsize::new(0);

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let index = following.fetch_add(1, Ordering::Relaxed);
                    if index >= hashes.len() {
                        break;
                    }
                    let digest = &hashes[index];
                    let file_path = folder.join(format!("{digest}.dxbc"));
                    let raw_bytes = match fs::read(&file_path) {
                        Ok(b) => b,
                        Err(error) => {
                            eprintln!("SKIP {digest}: read {error}");
                            continue;
                        }
                    };
                    // Deduplicate byte-identical profiles per shader to avoid redundant Vulkan compiles.
                    let mut visited: HashMap<Vec<u8>, String> = HashMap::new();
                    let mut local_rows = Vec::new();
                    for &prof in CANDIDATE_PROFILES {
                        let safe = prof.replace('-', "_");
                        match with_blackwell_reg_opt(prof, || translate(&raw_bytes)) {
                            Ok(t) => {
                                let dxv_ok = if let Some(existing) = visited.get(&t.dxil) {
                                    local_rows.push(format!(
                                        "{digest}\t{:?}\t{prof}\t1\t{}\t{existing}\tdedup",
                                        t.stage,
                                        t.dxil.len()
                                    ));
                                    continue;
                                } else {
                                    dxv_validate(&t.dxil, &format!("{digest}_{safe}")).is_ok()
                                };
                                if dxv_ok {
                                    let fname = format!("{digest}.{safe}.dxil");
                                    fs::write(dxil_folder.join(&fname), &t.dxil)
                                        .expect("write dxil");
                                    unique_written.fetch_add(1, Ordering::Relaxed);
                                    visited.insert(t.dxil.clone(), fname.clone());
                                    local_rows.push(format!(
                                        "{digest}\t{:?}\t{prof}\t1\t{}\t{fname}\tunique",
                                        t.stage,
                                        t.dxil.len()
                                    ));
                                } else {
                                    dxv_fails.fetch_add(1, Ordering::Relaxed);
                                    local_rows.push(format!(
                                        "{digest}\t{:?}\t{prof}\t0\t{}\t\tdxv_fail",
                                        t.stage,
                                        t.dxil.len()
                                    ));
                                }
                            }
                            Err(error) => {
                                dxv_fails.fetch_add(1, Ordering::Relaxed);
                                local_rows
                                    .push(format!("{digest}\t?\t{prof}\t0\t0\t\terr:{error}"));
                            }
                        }
                    }
                    table_rows.lock().unwrap().extend(local_rows);
                }
            });
        }
    });

    let mut all_rows = table_rows.into_inner().unwrap();
    all_rows.sort();
    let mut output = String::from("hash\tstage\tprofile\tdxv_ok\tdxil_bytes\tfile\tkind\n");
    for all_row in &all_rows {
        output.push_str(all_row);
        output.push('\n');
    }
    fs::write(out_folder.join("manifest.tsv"), output).expect("write manifest");
    eprintln!(
        "W6G SWEEP EXPORT DONE: shaders={} rows={} unique_dxil={} dxv_fails={}",
        hashes.len(),
        all_rows.len(),
        unique_written.load(Ordering::Relaxed),
        dxv_fails.load(Ordering::Relaxed)
    );
}

#[test]
#[ignore = "full 2,527-shader corpus + dxv gate; run explicitly with --ignored"]
fn full_2527_corpus_blackwell_reg_opt_dxv_gate() {
    let folder = corpus_dir();
    assert!(folder.exists(), "corpus dir missing: {}", folder.display());
    set_host_nvidia(true);
    set_host_max_wave(32);
    set_host_native_16bit(true);

    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(&folder)
        .unwrap()
        .filter_map(|this_folder| this_folder.ok().map(|item| item.path()))
        .filter(|item| item.extension().is_some_and(|value| value == "dxbc"))
        .map(|item| {
            (
                item.file_stem().unwrap().to_string_lossy().into_owned(),
                item,
            )
        })
        .collect();
    entries.sort_by(|first, second| first.0.cmp(&second.0));
    let total = entries.len();
    assert_eq!(total, 2527, "expected full 2,527-shader corpus");

    let threads = std::thread::available_parallelism()
        .map(|item| item.get().min(24))
        .unwrap_or(8);
    let following = AtomicUsize::new(0);
    let ok_count = AtomicUsize::new(0);
    let changed_count = AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::<String>::new());

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let index = following.fetch_add(1, Ordering::Relaxed);
                    if index >= total {
                        break;
                    }
                    let (ref digest, ref file_path) = entries[index];
                    let raw_bytes = match fs::read(file_path) {
                        Ok(second) => second,
                        Err(error) => {
                            failures
                                .lock()
                                .unwrap()
                                .push(format!("{digest}: read {error}"));
                            continue;
                        }
                    };
                    let base = match with_blackwell_reg_opt("off", || translate(&raw_bytes)) {
                        Ok(h) => h,
                        Err(error) => {
                            failures
                                .lock()
                                .unwrap()
                                .push(format!("{digest}: base err {error}"));
                            continue;
                        }
                    };
                    let option = match with_blackwell_reg_opt("all", || translate(&raw_bytes)) {
                        Ok(h) => h,
                        Err(error) => {
                            failures
                                .lock()
                                .unwrap()
                                .push(format!("{digest}: opt err {error}"));
                            continue;
                        }
                    };
                    if option.dxil != base.dxil {
                        changed_count.fetch_add(1, Ordering::Relaxed);
                    }
                    if let Err(error) = dxv_validate(&option.dxil, digest) {
                        if dxv_validate(&base.dxil, &format!("{digest}_base")).is_ok() {
                            failures.lock().unwrap().push(format!("REGRESSION {error}"));
                            continue;
                        }
                    }
                    ok_count.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });

    let errs = failures.into_inner().unwrap();
    let passed = ok_count.load(Ordering::Relaxed);
    let modified = changed_count.load(Ordering::Relaxed);
    eprintln!(
        "FULL CORPUS GATE: {passed}/{total} PASS dxv | changed={modified} | failures={}",
        errs.len()
    );
    for this_error in errs.iter().take(20) {
        eprintln!("  FAIL: {this_error}");
    }
    assert!(errs.is_empty(), "{} corpus shaders failed", errs.len());
    assert_eq!(passed, 2527);
}
