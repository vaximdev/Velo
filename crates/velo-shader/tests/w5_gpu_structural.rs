//! Verification of default-OFF structural translator passes (`W5-RAYQUERY-DEAD-LDS` and `W5-T253-BYPASS`).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use velo_shader::emit;
use velo_shader::{Container, DxilProgram, FourCC};

static TEMP_FILES: AtomicUsize = AtomicUsize::new(0);

fn blake3_hex(raw_bytes: &[u8]) -> String {
    blake3::hash(raw_bytes).to_hex().to_string()
}

fn find_tool(name: &str) -> Option<PathBuf> {
    if let Some(tools) = env::var_os("VELO_TOOLS") {
        let path_buffer = PathBuf::from(tools);
        for sub in [
            path_buffer.join("dxc/bin").join(name),
            path_buffer.join("bin").join(name),
            path_buffer.join("ubuntu/usr/lib/llvm-21/bin").join(name),
            path_buffer.join("ubuntu/usr/bin").join(name),
        ] {
            if sub.is_file() {
                return Some(sub);
            }
        }
    }
    env::var_os("PATH").and_then(|paths| {
        env::split_paths(&paths)
            .map(|item| item.join(name))
            .find(|item| item.is_file())
    })
}

fn validate_with_dxv(dxil_container: &[u8], label: &str) {
    let parse_result = Container::parse(dxil_container)
        .unwrap_or_else(|error| panic!("{label}: bad DXBC: {error}"));
    let dxil = parse_result
        .part(FourCC::DXIL)
        .unwrap_or_else(|| panic!("{label}: missing DXIL"));
    let prog =
        DxilProgram::parse(dxil.data).unwrap_or_else(|error| panic!("{label}: bad DXIL: {error}"));
    assert!(prog.bitcode.len() > 4, "{label}: empty bitcode");

    let Some(dxv) = find_tool("dxv") else {
        return;
    };
    let scratch = env::temp_dir().join(format!(
        "velo-w5-dxv-{}-{}-{}.dxil",
        process::id(),
        blake3_hex(dxil_container)[..12].to_owned(),
        TEMP_FILES.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&scratch, dxil_container).unwrap();
    let out = Command::new(dxv).arg(&scratch).output().unwrap();
    let _ = fs::remove_file(&scratch);
    assert!(
        out.status.success(),
        "{label}: dxv failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn disassemble_bitcode_ll(dxil_container: &[u8]) -> Option<String> {
    let dxc = find_tool("dxc")?;
    let scratch_dxil = env::temp_dir().join(format!(
        "velo-w5-dump-{}-{}-{}.dxil",
        process::id(),
        blake3_hex(dxil_container)[..12].to_owned(),
        TEMP_FILES.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&scratch_dxil, dxil_container).ok()?;
    let mut command = Command::new(&dxc);
    if let Some(lib_folder) = dxc
        .parent()
        .and_then(|value| value.parent())
        .map(|item| item.join("lib"))
        && lib_folder.is_dir()
    {
        command.env("LD_LIBRARY_PATH", lib_folder);
    }
    let out = command.arg("-dumpbin").arg(&scratch_dxil).output().ok()?;
    let _ = fs::remove_file(&scratch_dxil);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn w5_rayquery_dead_lds_sound_or_bounds_and_translated_containers() {
    let dead_cs = &include_bytes!("rayquery-dead-lds/dead_lds_cs.bin")[..];
    let dead_off = emit::with_write_only_lds_strip(false, || {
        emit::with_rayquery_dead_lds(false, || emit::translate(dead_cs).unwrap())
    });
    let dead_on = emit::with_rayquery_dead_lds(true, || emit::translate(dead_cs).unwrap());
    validate_with_dxv(&dead_off.dxil, "dead_lds_cs_off");
    validate_with_dxv(&dead_on.dxil, "dead_lds_cs_on");
    assert_ne!(dead_off.dxil, dead_on.dxil);
    if let (Some(ll_off), Some(ll_on)) = (
        disassemble_bitcode_ll(&dead_off.dxil),
        disassemble_bitcode_ll(&dead_on.dxil),
    ) {
        assert!(
            ll_off.contains("[512 x i32]"),
            "expected [512 x i32] in OFF:\n{ll_off}"
        );
        assert!(
            !ll_on.contains("addrspace(3)"),
            "expected 0 B LDS in ON:\n{ll_on}"
        );
    }

    let sparse_cs = &include_bytes!("rayquery-dead-lds/sparse_lds_cs.bin")[..];
    let sparse_off = emit::with_rayquery_dead_lds(false, || emit::translate(sparse_cs).unwrap());
    let sparse_on = emit::with_rayquery_dead_lds(true, || emit::translate(sparse_cs).unwrap());
    validate_with_dxv(&sparse_off.dxil, "sparse_lds_cs_off");
    validate_with_dxv(&sparse_on.dxil, "sparse_lds_cs_on");
    assert_ne!(sparse_off.dxil, sparse_on.dxil);
    if let Some(ll_on) = disassemble_bitcode_ll(&sparse_on.dxil) {
        assert!(
            ll_on.contains("@lds = external addrspace(3) global [1 x i32]"),
            "expected Case 2 compaction of @lds to [1 x i32]:\n{ll_on}"
        );
    }

    let bounded_cs = &include_bytes!("rayquery-dead-lds/bounded_or_lds_cs.bin")[..];
    let bounded_off = emit::with_rayquery_dead_lds(false, || emit::translate(bounded_cs).unwrap());
    let bounded_on = emit::with_rayquery_dead_lds(true, || emit::translate(bounded_cs).unwrap());
    validate_with_dxv(&bounded_off.dxil, "bounded_or_lds_cs_off");
    validate_with_dxv(&bounded_on.dxil, "bounded_or_lds_cs_on");
    assert_ne!(bounded_off.dxil, bounded_on.dxil);
    if cfg!(unix) {
        assert!(
            disassemble_bitcode_ll(&bounded_on.dxil).is_some(),
            "dxc -dumpbin available on Linux"
        );
    }
    if let Some(ll_on) = disassemble_bitcode_ll(&bounded_on.dxil) {
        assert!(
            ll_on.contains("@lds = external addrspace(3) global [4 x i32]"),
            "B2 regression: (min(x, 4) | 4) + 400 must compact @lds to [4 x i32] (404..=407), NOT [1 x i32]:\n{ll_on}"
        );
    }
}

#[test]
fn w5_rayquery_dead_lds_fixtures_cancel_the_lds_readback_with_the_stored_literal() {
    for (name, guest) in [
        (
            "sparse_lds_cs",
            &include_bytes!("rayquery-dead-lds/sparse_lds_cs.bin")[..],
        ),
        (
            "bounded_or_lds_cs",
            &include_bytes!("rayquery-dead-lds/bounded_or_lds_cs.bin")[..],
        ),
    ] {
        let container = Container::parse(guest).unwrap();
        let dxil = container.part(FourCC::DXIL).unwrap().data;
        let contents: Vec<String> = velo_shader::native_programs(dxil)
            .unwrap()
            .iter()
            .flat_map(|item| velo_shader::gfx10::decode(&item.patched_code()).unwrap())
            .map(|item| item.text(false))
            .collect();
        assert!(
            contents
                .iter()
                .any(|content| content == "v_xor_b32 v5, lit(0x12345600), v5"),
            "{name} must xor its LDS readback with the stored literal:\n{contents:#?}"
        );
        assert!(
            !contents.iter().any(|content| content.contains("v255")),
            "{name} reads the never-written v255:\n{contents:#?}"
        );
    }
}

#[test]
fn lds_nothing_reads_is_stripped_by_default_and_read_lds_is_left_whole() {
    assert!(emit::write_only_lds_strip_enabled());
    let retained = |raw_bytes: &[u8]| {
        emit::with_write_only_lds_strip(false, || emit::translate(raw_bytes).unwrap()).dxil
    };
    let dead_cs = &include_bytes!("rayquery-dead-lds/dead_lds_cs.bin")[..];
    let stripped = emit::translate(dead_cs).unwrap().dxil;
    validate_with_dxv(&stripped, "dead_lds_cs_default");
    assert_ne!(stripped, retained(dead_cs));
    assert_eq!(
        stripped,
        emit::with_rayquery_dead_lds(true, || emit::translate(dead_cs).unwrap()).dxil
    );
    let ll = disassemble_bitcode_ll(&stripped).expect("dxc -dumpbin");
    assert!(
        !ll.contains("addrspace(3)"),
        "LDS nothing reads is still there:\n{ll}"
    );
    let entire = disassemble_bitcode_ll(&retained(dead_cs)).expect("dxc -dumpbin");
    assert!(
        entire.contains("[512 x i32]"),
        "the strip's switch does not bring the LDS back:\n{entire}"
    );
    for read in [
        &include_bytes!("rayquery-dead-lds/sparse_lds_cs.bin")[..],
        &include_bytes!("rayquery-dead-lds/bounded_or_lds_cs.bin")[..],
    ] {
        assert_eq!(emit::translate(read).unwrap().dxil, retained(read));
    }
}

#[test]
fn w5_stage_b2_defaults_opt_in_and_lds_preload_validates() {
    assert!(
        !emit::rayquery_dead_lds_enabled(),
        "Epoch 2 keeps W5-RAYQUERY-DEAD-LDS opt-in by default"
    );
    assert!(
        !emit::w5_e2_lds_preload_enabled(),
        "Epoch 2 keeps W5-E2-LDS-PRELOAD opt-in by default"
    );

    let dead_cs = &include_bytes!("rayquery-dead-lds/dead_lds_cs.bin")[..];
    let definition = emit::translate(dead_cs).unwrap();
    let off = emit::with_rayquery_dead_lds(false, || emit::translate(dead_cs).unwrap());
    let enabled = emit::with_rayquery_dead_lds(true, || emit::translate(dead_cs).unwrap());
    assert_eq!(
        definition.dxil, off.dxil,
        "default matches explicit rayquery_dead_lds=false"
    );
    assert!(
        !enabled.dxil.is_empty(),
        "explicit rayquery_dead_lds=true still translates"
    );

    let Some(root) = env::var_os("VELO_ORACLE_DIR").map(PathBuf::from) else {
        return;
    };
    emit::set_host_max_wave(32);
    emit::set_view_heap_limit(999999);
    emit::set_view_title_limit(606782);
    for stem in ["wave64_sum", "lds_barrier", "native_fp16", "desc_waterfall"] {
        let file_path = root.join("shaders").join(format!("{stem}.bin"));
        if !file_path.is_file() {
            continue;
        }
        let guest = fs::read(&file_path).unwrap();
        let definition = emit::translate(&guest).unwrap();
        let off = emit::with_w5_e2_lds_preload(false, || emit::translate(&guest).unwrap());
        let enabled = emit::with_w5_e2_lds_preload(true, || emit::translate(&guest).unwrap());
        assert_eq!(
            definition.dxil, off.dxil,
            "{stem}: default matches w5_e2_lds_preload=false"
        );
        validate_with_dxv(&off.dxil, &format!("{stem}_e2_off"));
        validate_with_dxv(&enabled.dxil, &format!("{stem}_e2_on"));
    }
}
