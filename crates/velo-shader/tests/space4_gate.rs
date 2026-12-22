//! Locks the Wave C `space4` promotion gate (PS 64-SRV + `PS_S2` + CS floor `700` +
//! zero R2 regressor regressions + `191ecaed` `Rule::LanePairs`) against real GTA VI
//! corpus DXBC containers.

use std::env;
use std::path::PathBuf;

fn corpus_dir() -> (PathBuf, bool) {
    if let Some(folder) = env::var_os("VELO_CORPUS_DXBC_DIR") {
        return (PathBuf::from(folder), true);
    }
    let default_cq = PathBuf::from("./shader-corpus");
    if default_cq.is_dir() {
        return (default_cq, false);
    }
    (PathBuf::from("fixtures/dxbc"), false)
}

#[test]
fn corpus_space4_promotes_heavy_winners_and_skips_tiny_or_overflow_regressors() {
    let (folder, explicit) = corpus_dir();
    let cs_winners = [
        "2dc364df5d3278b8", // sub473 GI (-126.3 us)
        "34fb51b8a0312e82", // sub473 GI
        "940c2635dc1312f4", // sub473 GI
        "f0c91b4d2578f5bf", // sub484 mat radix (-48.4 us)
        "e4a9f58e3acfcf7b", // sub543 decal (-22.8 us)
    ];
    let cs_floor_500_winners = [
        "577248728544d74b", // 974 insts, 18 views, 480x270 full-res dispatch
        "63381c3250b287fa", // 942 insts, 15 views, indirect
    ];
    let small_tiles = [("03c01507703d7449", 4, 3), ("117143a278e9a631", 2, 0)];
    let cs_regressors = [
        "3a79195f06d3ed85", // 274 skinning dispatches per mixed-load frame, despite high view reuse
        "e30970f1727063fd", // sub255 tiny CS (274 dispatches)
        "3cf39f4495b908d0", // sub255 low-view CS (63 dispatches)
        "6200a2bc2cf0e9e8", // sub608 tiny CS
        "e127e3469993ae80", // sub608 tiny CS
        "a53a7977fe762268", // sub608 overflowing 55-SRV uber-shader
        "c381deaed1adb29e", // sub455 low-view CS
        "11bbed94ee7a3243", // sub455 tiny CS
        "488b12f581b37bfc", // sub455 tiny CS
        "731a39171b568298", // sub116 536-inst CS (spilled 0->512B SMEM under floor 500)
    ];
    let ps_flagship_6318 = "6318f669e4f17d65"; // s492 fullscreen tonemap (sv=21, promo_cbv=3)
    let ps_winners = [
        ("1cd9bc634417a981", 40usize), // sub492 #1 tiled light (in=0, sv=46)
        ("60aa3af524b8e3d4", 40usize), // sub492 #2 tiled light (in=0, sv=48)
        ("a9a0b814cd938ec0", 40usize), // sub492 #3 tiled light (in=0, sv=46)
        ("48e74d16cbfa45e3", 35usize), // sub492 b1 tiled light (in=0, sv=41)
    ];
    let ps_mesh_skipped = [
        "b37565055f2f7d3b", // s580+603 176 draws/f (in=5)
        "a0f0a3c97bd2074d", // mesh 172 draws/f (in=10)
        "271a87c54ac648a5", // mesh 170 draws/f (in=6)
        "8ba01719b71d1d35", // mesh 88 draws/f (in=6)
        "2af15279e972b948", // s522 G-buffer (in=10)
        "d4f7cbbbf181e452", // s524 G-buffer (in=14)
    ];
    let shadow_191 = "191ecaed66eea3b1";

    let capped = [
        ("dbba7e080e26ec20", 4usize, true),
        ("231d2daa66789312", 4usize, true),
        ("d0130073bb6f7a7d", 4usize, true),
        ("61d7c3333b73892d", 4usize, true),
        ("3a6594961b9247e7", 4usize, true),
        ("1e4947eada3d9ee3", 4usize, true),
        ("a5dcdb5ab74beaeb", 7usize, true),
        ("eb47e845b2cb0eba", 8usize, true),
        ("2af15279e972b948", 8usize, false),
        ("d4f7cbbbf181e452", 8usize, false),
        ("3711fdad456538a1", 5usize, false),
        ("64ea0f3428db6a24", 5usize, false),
        ("072f5fe96efd27e1", 2usize, true),
        ("a4df980a1c65fdbe", 2usize, true),
        ("7fb216a0c6dee3a9", 2usize, true),
        ("1c02f8131c508c75", 2usize, true),
        ("2bf91065944bcff4", 2usize, true),
        ("3e7e04c03727b40c", 2usize, true),
        ("88f6e5d9344943be", 16usize, true),
        ("df1c34cb6d9dbcfa", 2usize, true),
    ];
    let missing: Vec<&str> = cs_winners
        .iter()
        .chain(cs_floor_500_winners.iter())
        .chain(cs_regressors.iter())
        .chain(small_tiles.iter().map(|(h, _, _)| h))
        .chain(std::iter::once(&ps_flagship_6318))
        .chain(ps_winners.iter().map(|(h, _)| h))
        .chain(ps_mesh_skipped.iter())
        .chain(std::iter::once(&shadow_191))
        .chain(std::iter::once(&"43e24028d4a1faef"))
        .chain(capped.iter().map(|(h, _, _)| h))
        .copied()
        .filter(|item| !folder.join(format!("{item}.dxbc")).is_file())
        .collect();
    if !missing.is_empty() {
        if explicit {
            panic!(
                "VELO_CORPUS_DXBC_DIR={} is missing required DXBCs: {missing:?}",
                folder.display()
            );
        }
        eprintln!(
            "NOTICE: skipping corpus_space4_promotes_heavy_winners_and_skips_tiny_or_overflow_regressors              (corpus absent at {}, missing {} files; set VELO_CORPUS_DXBC_DIR to enforce)",
            folder.display(),
            missing.len()
        );
        return;
    }

    velo_shader::emit::set_host_nvidia(true);
    velo_shader::emit::set_host_nvidia_windows(true);
    velo_shader::emit::set_host_max_wave(32);
    velo_shader::emit::set_host_native_16bit(true);

    for item in cs_winners.iter().chain(cs_floor_500_winners.iter()) {
        let raw_bytes = std::fs::read(folder.join(format!("{item}.dxbc"))).unwrap();
        if *item == "34fb51b8a0312e82" {
            use velo_shader::{Container, FourCC, emit};
            let run = |promote, enabled| {
                emit::with_cs_bank0(emit::CsBank0::resolve(true, true), || {
                    emit::with_static_view_promo(promote, || {
                        emit::with_wavec_opt(enabled, || emit::translate(&raw_bytes).unwrap())
                    })
                })
            };
            let heap = |host_shader: &emit::HostShader| {
                let parse_result = Container::parse(&host_shader.dxil).unwrap();
                let payload = parse_result.part(FourCC::SFI0).unwrap().data;
                u64::from_le_bytes(payload.try_into().unwrap()) & 0x200_0000 != 0
            };
            let on = run(true, true);
            let off = run(true, false);
            assert_eq!(on.static_views, off.static_views);
            for (register, record) in [(0, 23), (2, 22)] {
                assert!(on.static_views.iter().any(|static_view| {
                    static_view.uav
                        && static_view.reg == register
                        && static_view.entry_idx == record
                        && static_view.shape == 2
                        && static_view.comp_ty == 9
                        && static_view.comp_count == 4
                }));
            }
            assert!(!heap(&on));
            assert!(heap(&off));
            assert!(heap(&run(false, true)));
        }
        let output = velo_shader::emit::with_static_view_promo(true, || {
            velo_shader::emit::translate(&raw_bytes).unwrap()
        });
        assert!(
            output.static_views.len() >= 12
                && output.static_views.len()
                    <= velo_shader::emit::MAX_STATIC_SRVS_CS + velo_shader::emit::MAX_STATIC_UAVS,
            "CS winner {item} must promote to space4 (got {} static_views)",
            output.static_views.len()
        );
    }

    for (h, srvs, uavs) in small_tiles {
        let raw_bytes = std::fs::read(folder.join(format!("{h}.dxbc"))).unwrap();
        let translate = |on| {
            velo_shader::emit::with_static_view_promo(on, || {
                velo_shader::emit::translate(&raw_bytes)
                    .unwrap()
                    .static_views
            })
        };
        let views = translate(true);
        assert_eq!(
            views.iter().filter(|this_view| !this_view.uav).count(),
            srvs,
            "{h}"
        );
        assert_eq!(
            views.iter().filter(|this_view| this_view.uav).count(),
            uavs,
            "{h}"
        );
        assert!(translate(false).is_empty(), "{h}");
        let high = velo_shader::emit::with_cs_space4_min_insts(2048, || translate(true));
        assert!(high.is_empty(), "{h}");
    }

    for cs_regressor in cs_regressors {
        let raw_bytes = std::fs::read(folder.join(format!("{cs_regressor}.dxbc"))).unwrap();
        let output = velo_shader::emit::with_static_view_promo(true, || {
            velo_shader::emit::translate(&raw_bytes).unwrap()
        });
        assert!(
            output.static_views.is_empty(),
            "tiny/low-view/overflow regressor {cs_regressor} must skip space4 (got {} static_views)",
            output.static_views.len()
        );
    }

    // Flagship fullscreen tonemap 6318f669: MUST promote all 21 static views + 3 PS_S2 promo CBVs!
    {
        let raw_bytes = std::fs::read(folder.join(format!("{ps_flagship_6318}.dxbc"))).unwrap();
        let output = velo_shader::emit::with_static_view_promo(true, || {
            velo_shader::emit::with_ps_space4(true, || {
                velo_shader::emit::translate(&raw_bytes).unwrap()
            })
        });
        println!(
            "6318f669: sv={} (srv={}, uav={}) promo_cbv={} flat={}",
            output.static_views.len(),
            output
                .static_views
                .iter()
                .filter(|static_view| !static_view.uav)
                .count(),
            output
                .static_views
                .iter()
                .filter(|static_view| static_view.uav)
                .count(),
            output.promo_cbvs.len(),
            output.flat_tables.len(),
        );
        assert!(
            output.static_views.len() >= 21
                && output.static_views.len() <= velo_shader::emit::MAX_STATIC_SRVS_PS,
            "flagship PS 6318f669 must promote >=21 views to space4 (got {})",
            output.static_views.len()
        );
        assert!(
            output.promo_cbvs.len() >= 3,
            "flagship PS 6318f669 must promote >=3 PS_S2 CBVs on NVIDIA Windows (got {})",
            output.promo_cbvs.len()
        );
        let ps_off = velo_shader::emit::with_ps_space4(false, || {
            velo_shader::emit::translate(&raw_bytes).unwrap()
        });
        assert!(
            ps_off.static_views.is_empty(),
            "VELO_PS_SPACE4=0 must disable 6318f669 space4"
        );
    }

    for (h, minimum_sv) in ps_winners {
        let raw_bytes = std::fs::read(folder.join(format!("{h}.dxbc"))).unwrap();
        let output = velo_shader::emit::with_static_view_promo(true, || {
            velo_shader::emit::with_ps_space4(true, || {
                velo_shader::emit::translate(&raw_bytes).unwrap()
            })
        });
        let srv_count = output
            .static_views
            .iter()
            .filter(|static_view| !static_view.uav)
            .count();
        assert!(
            output.static_views.len() >= minimum_sv
                && srv_count <= velo_shader::emit::MAX_STATIC_SRVS_PS,
            "PS winner {h} must promote >= {minimum_sv} views within 64-SRV cap (got total={}, srv={srv_count})",
            output.static_views.len()
        );
    }

    // On other adapters retain the previous input-count gate.
    for item in ps_mesh_skipped {
        let raw_bytes = std::fs::read(folder.join(format!("{item}.dxbc"))).unwrap();
        let output = velo_shader::emit::with_static_view_promo(true, || {
            velo_shader::emit::with_ps_space4(true, || {
                velo_shader::emit::translate(&raw_bytes).unwrap()
            })
        });
        assert!(
            output.static_views.is_empty(),
            "3D mesh PS {item} (>3 interpolants) must skip space4 by default to prevent per-draw CopyDescriptors churn (got {})",
            output.static_views.len()
        );
        assert!(
            !output.promo_cbvs.is_empty(),
            "3D mesh PS {item} must still keep PS_S2 promo CBVs (got 0)"
        );
    }

    // Exercise the native Blackwell gate in this test so the host flags cannot
    // race another test in this process.
    use velo_shader::emit;
    emit::set_host_blackwell(true);
    for (h, limit, compute) in capped {
        let raw_bytes = std::fs::read(folder.join(format!("{h}.dxbc"))).unwrap();
        let output = emit::translate(&raw_bytes).unwrap();
        assert_eq!(output.static_views.len(), limit, "{h}");
        for (index, static_view) in output.static_views.iter().enumerate() {
            assert_eq!(usize::from(static_view.reg), index, "{h}");
            assert!(
                !static_view.uav && (!compute || static_view.shape != 11),
                "{h}: {static_view:?}"
            );
            assert!(
                output
                    .slot_views
                    .contains(&(static_view.table_slot, static_view.entry_idx.into())),
                "{h}"
            );
        }
        if !compute {
            assert!(!output.promo_cbvs.is_empty(), "{h} must retain PS_S2");
            let off = emit::with_ps_space4(false, || emit::translate(&raw_bytes).unwrap());
            assert!(off.static_views.is_empty(), "{h}");
        }
    }
    for item in ["a53a7977fe762268", "43e24028d4a1faef", "b37565055f2f7d3b"] {
        let raw_bytes = std::fs::read(folder.join(format!("{item}.dxbc"))).unwrap();
        assert!(
            emit::translate(&raw_bytes).unwrap().static_views.is_empty(),
            "{item}"
        );
    }

    // Confirm 191ecaed66eea3b1 stays excluded from CS space4 (33 SRVs > 32) and translates cleanly under LanePairs.
    let shadow_bytes = std::fs::read(folder.join(format!("{shadow_191}.dxbc"))).unwrap();
    let shadow_out = velo_shader::emit::translate(&shadow_bytes).unwrap();
    assert!(
        !shadow_out.dxil.is_empty(),
        "191ecaed must translate cleanly under LanePairs"
    );
    assert!(
        shadow_out.static_views.is_empty(),
        "191ecaed (33 SRVs) must stay excluded from CS space4 (got {})",
        shadow_out.static_views.len()
    );
}

#[test]
#[ignore = "full 2,527-shader corpus dxv gate + stock vs wc2 DXIL/metrics dump; run with --release -- --ignored --nocapture"]
fn full_2527_corpus_space4_dxv_and_sass_dump() {
    use std::process::Command;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (folder, _) = corpus_dir();
    let dxv = PathBuf::from("dxv");
    assert!(folder.is_dir(), "missing corpus dir {}", folder.display());
    assert!(dxv.is_file(), "missing dxv at {}", dxv.display());

    velo_shader::emit::set_host_nvidia(true);
    velo_shader::emit::set_host_nvidia_windows(true);
    velo_shader::emit::set_host_max_wave(32);
    velo_shader::emit::set_host_native_16bit(true);

    // 1. Optional stock vs wc2 DXIL dump + stats for the 12 Wave C target shaders.
    if let Ok(dump_root) = env::var("VELO_WC2_DUMP_DIR") {
        let dump_root = PathBuf::from(dump_root);
        let stock_folder = dump_root.join("stock");
        let wc2_folder = dump_root.join("wc2");
        std::fs::create_dir_all(&stock_folder).unwrap();
        std::fs::create_dir_all(&wc2_folder).unwrap();
        let targets = [
            "6318f669e4f17d65",
            "1cd9bc634417a981",
            "60aa3af524b8e3d4",
            "a9a0b814cd938ec0",
            "48e74d16cbfa45e3",
            "b37565055f2f7d3b",
            "2af15279e972b948",
            "d4f7cbbbf181e452",
            "43e24028d4a1faef",
            "43fc2af1f70920f1",
            "577248728544d74b",
            "63381c3250b287fa",
        ];
        println!("=== TARGET METRICS (stock vs wc2) ===");
        for target in targets {
            let raw_bytes = std::fs::read(folder.join(format!("{target}.dxbc"))).unwrap();
            let stock = velo_shader::emit::with_ps_space4(false, || {
                velo_shader::emit::with_e3_gfx_uldc_ps_s2_cap(0, || {
                    velo_shader::emit::with_cs_space4_min_insts(1000, || {
                        velo_shader::emit::translate(&raw_bytes).unwrap()
                    })
                })
            });
            let wc2 = velo_shader::emit::with_ps_space4(true, || {
                velo_shader::emit::with_e3_gfx_uldc_ps_s2_cap(4, || {
                    velo_shader::emit::with_cs_space4_min_insts(500, || {
                        velo_shader::emit::translate(&raw_bytes).unwrap()
                    })
                })
            });
            std::fs::write(stock_folder.join(format!("{target}.dxil")), &stock.dxil).unwrap();
            std::fs::write(wc2_folder.join(format!("{target}.dxil")), &wc2.dxil).unwrap();
            println!(
                "{target} stage={:?} stock(dxil={},sv={},promo={},flat={}) wc2(dxil={},sv={}[srv={},uav={}],promo={},flat={})",
                wc2.stage,
                stock.dxil.len(),
                stock.static_views.len(),
                stock.promo_cbvs.len(),
                stock.flat_tables.len(),
                wc2.dxil.len(),
                wc2.static_views.len(),
                wc2.static_views
                    .iter()
                    .filter(|static_view| !static_view.uav)
                    .count(),
                wc2.static_views
                    .iter()
                    .filter(|static_view| static_view.uav)
                    .count(),
                wc2.promo_cbvs.len(),
                wc2.flat_tables.len(),
            );
        }
    }

    // 2. Full 2,527-shader corpus translate + dxv validation under wc2 defaults.
    let mut files: Vec<PathBuf> = std::fs::read_dir(&folder)
        .unwrap()
        .filter_map(|this_folder| {
            let path_result = this_folder.ok()?.path();
            path_result
                .extension()
                .is_some_and(|x| x == "dxbc")
                .then_some(path_result)
        })
        .collect();
    files.sort();
    let total = files.len();
    let following = AtomicUsize::new(0);
    let passed = AtomicUsize::new(0);
    let ps_promoted = AtomicUsize::new(0);
    let ps_with_uav = AtomicUsize::new(0);
    let cs_promoted = AtomicUsize::new(0);
    let fails: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism()
        .map(|item| item.get().min(24))
        .unwrap_or(8);

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let index = following.fetch_add(1, Ordering::Relaxed);
                if index >= total {
                    break;
                }
                let file_path = &files[index];
                let stem = file_path.file_stem().unwrap().to_string_lossy().into_owned();
                let raw_bytes = match std::fs::read(file_path) {
                    Ok(b) => b,
                    Err(error) => {
                        fails.lock().unwrap().push(format!("{stem}: read {error}"));
                        continue;
                    }
                };
                let out = match velo_shader::emit::translate(&raw_bytes) {
                    Ok(o) => o,
                    Err(error) => {
                        fails.lock().unwrap().push(format!("{stem}: translate {error:?}"));
                        continue;
                    }
                };
                if !out.static_views.is_empty() {
                    match out.stage {
                        velo_shader::HwStage::Ps => {
                            ps_promoted.fetch_add(1, Ordering::Relaxed);
                            if out.static_views.iter().any(|static_view| static_view.uav) {
                                ps_with_uav.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        velo_shader::HwStage::Cs => {
                            cs_promoted.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                }
                let scratch = env::temp_dir().join(format!("wc2_dxv_{}_{stem}.dxil", std::process::id()));
                if let Err(error) = std::fs::write(&scratch, &out.dxil) {
                    fails.lock().unwrap().push(format!("{stem}: write {error}"));
                    continue;
                }
                let resource = Command::new(&dxv).arg(&scratch).output();
                let _ = std::fs::remove_file(&scratch);
                match resource {
                    Ok(this_resource) if this_resource.status.success() => {
                        passed.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(this_resource) => {
                        // Mirror blackwell_reg_opt.rs: skip pre-existing standalone MS dxv failures
                        // when stock (PS space4 OFF, PS_S2=0, CS floor=1000) produces byte-identical DXIL.
                        let stock = velo_shader::emit::with_ps_space4(false, || {
                            velo_shader::emit::with_e3_gfx_uldc_ps_s2_cap(0, || {
                                velo_shader::emit::with_cs_space4_min_insts(1000, || {
                                    velo_shader::emit::translate(&raw_bytes).ok()
                                })
                            })
                        });
                        if stock.is_some_and(|current_state| current_state.dxil == out.dxil) {
                            passed.fetch_add(1, Ordering::Relaxed);
                        } else {
                            fails.lock().unwrap().push(format!(
                                "{stem}: stage={:?} sv={} promo={} flat={} dxv REGRESSION: stdout={} stderr={}",
                                out.stage,
                                out.static_views.len(),
                                out.promo_cbvs.len(),
                                out.flat_tables.len(),
                                String::from_utf8_lossy(&this_resource.stdout).trim(),
                                String::from_utf8_lossy(&this_resource.stderr).trim(),
                            ));
                        }
                    }
                    Err(error) => {
                        fails.lock().unwrap().push(format!("{stem}: dxv exec {error}"));
                    }
                }
            });
        }
    });

    let fails = fails.into_inner().unwrap();
    println!(
        "FULL CORPUS DXV: {}/{} passed, {} failed | ps_space4_promoted={} (ps_with_uav={}), cs_space4_promoted={}",
        passed.load(Ordering::Relaxed),
        total,
        fails.len(),
        ps_promoted.load(Ordering::Relaxed),
        ps_with_uav.load(Ordering::Relaxed),
        cs_promoted.load(Ordering::Relaxed),
    );
    assert!(
        fails.is_empty(),
        "corpus dxv failures ({}): {:?}",
        fails.len(),
        &fails[..fails.len().min(10)]
    );
}
