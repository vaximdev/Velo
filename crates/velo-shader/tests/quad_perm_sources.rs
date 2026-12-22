use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::Command;

use velo_shader::emit::{
    set_host_amd, set_host_max_wave, set_host_native_16bit, set_host_nvidia,
    set_host_nvidia_windows, translate,
};

fn corpus_dir() -> PathBuf {
    env::var_os("VELO_CORPUS_DXBC_DIR")
        .map_or_else(|| PathBuf::from("./shader-corpus"), PathBuf::from)
}

const DXC: &str = "./dxc";

fn run(tool: &str, arguments: &[&str], dxil: &[u8], marker: &str) -> String {
    let scratch = env::temp_dir().join(format!(
        "velo_quad_perm_{}_{marker}_{tool}.dxil",
        process::id()
    ));
    fs::write(&scratch, dxil).unwrap();
    let out = Command::new(Path::new(DXC).join("bin").join(tool))
        .args(arguments)
        .arg(&scratch)
        .env("LD_LIBRARY_PATH", Path::new(DXC).join("lib"))
        .output()
        .unwrap();
    let _ = fs::remove_file(&scratch);
    assert!(
        out.status.success(),
        "{tool} {marker}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn tools_present() -> bool {
    let prepared = corpus_dir().is_dir() && Path::new(DXC).join("bin").join("dxv").exists();
    if !prepared {
        eprintln!("skipping corpus test: corpus or dxc missing");
    }
    prepared
}

fn validated_text(digest: &str) -> String {
    set_host_nvidia(true);
    set_host_nvidia_windows(true);
    set_host_amd(false);
    set_host_max_wave(32);
    set_host_native_16bit(true);
    let raw_bytes = fs::read(corpus_dir().join(format!("{digest}.dxbc"))).unwrap();
    let dxil = translate(&raw_bytes).unwrap().dxil;
    run("dxv", &[], &dxil, digest);
    run("dxc", &["-dumpbin"], &dxil, digest)
}

#[derive(Debug, PartialEq, Eq)]
struct LaneSources {
    tables: usize,
    exchanges: Vec<u32>,
}

fn lane_sources(contents: &str) -> LaneSources {
    let definitions: HashMap<&str, &str> = contents
        .lines()
        .filter_map(|text_line| text_line.trim().split_once(" = "))
        .collect();
    let tables = definitions
        .values()
        .filter(|rhs| {
            ["177", "78", "27"]
                .iter()
                .any(|item| rhs.starts_with(&format!("lshr i32 {item}, %")))
        })
        .count();
    let mut exchanges: Vec<u32> = contents
        .lines()
        .filter(|text_line| text_line.contains("@dx.op.waveReadLaneAt.i32(i32 117,"))
        .filter_map(|text_line| text_line.split(", i32 ").last()?.split(')').next())
        .filter_map(|index| definitions.get(index.trim()))
        .filter_map(|rhs| {
            rhs.strip_prefix("xor i32 %")?
                .split(", ")
                .nth(1)?
                .parse()
                .ok()
        })
        .filter(|&item| item < 4)
        .collect();
    exchanges.sort_unstable();
    LaneSources { tables, exchanges }
}

#[test]
fn quad_permutations_read_across_by_exchange() {
    if !tools_present() {
        return;
    }
    let contents = validated_text("5c6224a6bc3a4066");
    assert_eq!(
        lane_sources(&contents),
        LaneSources {
            tables: 0,
            exchanges: vec![1, 2]
        }
    );
}

#[test]
fn measured_regressors_keep_the_permutation_table() {
    if !tools_present() {
        return;
    }
    let contents = validated_text("2da4beb386509b77");
    assert_eq!(
        lane_sources(&contents),
        LaneSources {
            tables: 2,
            exchanges: vec![]
        }
    );
}
