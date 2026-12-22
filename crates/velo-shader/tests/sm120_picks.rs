use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use velo_shader::emit::{
    rules_for, set_host_blackwell, set_host_max_wave, set_host_native_16bit, set_host_nvidia,
    set_host_nvidia_windows, translate,
};

const PICKED: [(&str, &str); 4] = [
    ("6d7fe7745ab9c6d8", r#"{"sink_lca": "Off"}"#),
    ("a1bf269d5b19f025", r#"{"sink_lca": "Off"}"#),
    (
        "c4183d3cbee28e8e",
        r#"{"licm_mode": "Off", "sink_lca": "Off"}"#,
    ),
    ("f0c91b4d2578f5bf", r#"{"sink_lca": "Off"}"#),
];
const STOCK: [&str; 2] = ["136986812880cead", "a1b20bc47e3c9597"];
const ROWS: usize = PICKED.len() + STOCK.len();
const CHILD: &str = "VELO_SM120_PICKS_TEST_CHILD";
const TEST: &str = "picked_shaders_take_their_measured_form_on_blackwell_alone";

fn corpus_dir() -> PathBuf {
    env::var_os("VELO_CORPUS_DXBC_DIR")
        .map_or_else(|| PathBuf::from("fixtures/dxbc"), PathBuf::from)
}

fn hashes() -> impl Iterator<Item = &'static str> {
    PICKED.iter().map(|&(digest, _)| digest).chain(STOCK)
}

fn hex(raw_bytes: &[u8]) -> String {
    raw_bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn translated(blackwell: bool) -> Vec<String> {
    set_host_nvidia(true);
    set_host_nvidia_windows(true);
    set_host_max_wave(32);
    set_host_native_16bit(true);
    set_host_blackwell(blackwell);
    hashes()
        .map(|digest| {
            let container = fs::read(corpus_dir().join(format!("{digest}.dxbc"))).unwrap();
            let shader = translate(&container).unwrap();
            format!(
                "{digest}:{}:{}",
                hex(&shader.dxil),
                hex(&rules_for(&container))
            )
        })
        .collect()
}

fn tuned_like_the_picks() -> PathBuf {
    let table_rows: Vec<String> = PICKED
        .iter()
        .map(|(digest, vector)| format!(r#""{digest}": {vector}"#))
        .collect();
    let file_path =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sm120_picks_as_tune_rows.json");
    let table = format!(
        r#"{{"schema": "velo.shader_tune_table.v1", "version": 1, "shaders": {{{}}}}}"#,
        table_rows.join(", ")
    );
    fs::write(&file_path, table).unwrap();
    file_path
}

fn child(switches: &[(&str, &str)]) -> Vec<String> {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .env_remove("VELO_SM120_PICKS")
        .env_remove("VELO_SHADER_SINK_LCA")
        .env_remove("VELO_SHADER_TUNE_JSON")
        .envs(switches.iter().copied());
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let table_rows: Vec<String> = stdout
        .lines()
        .filter_map(|text_line| text_line.strip_prefix("ROW "))
        .map(str::to_owned)
        .collect();
    assert_eq!(table_rows.len(), 2 * ROWS, "{} rows", table_rows.len());
    table_rows
}

fn dxil(table_row: &str) -> &str {
    table_row.rsplit_once(':').unwrap().0
}

fn key(table_row: &str) -> &str {
    table_row.rsplit_once(':').unwrap().1
}

#[test]
fn picked_shaders_take_their_measured_form_on_blackwell_alone() {
    if hashes().any(|digest| !corpus_dir().join(format!("{digest}.dxbc")).is_file()) {
        eprintln!("skipping {TEST}: corpus missing");
        return;
    }
    if env::var_os(CHILD).is_some() {
        for table_row in translated(true).into_iter().chain(translated(false)) {
            println!("ROW {table_row}");
        }
        return;
    }
    let tune_rows = tuned_like_the_picks();
    let picked = child(&[]);
    let switched_off = child(&[("VELO_SM120_PICKS", "0")]);
    let tuned = child(&[
        ("VELO_SM120_PICKS", "0"),
        ("VELO_SHADER_TUNE_JSON", tune_rows.to_str().unwrap()),
    ]);
    let never_sunk = child(&[("VELO_SHADER_SINK_LCA", "0")]);
    let (on_blackwell, elsewhere) = picked.split_at(ROWS);
    for index in 0..PICKED.len() {
        assert_ne!(
            dxil(&on_blackwell[index]),
            dxil(&switched_off[index]),
            "the pick changes the shader"
        );
        assert_ne!(
            key(&on_blackwell[index]),
            key(&switched_off[index]),
            "the pick changes the key"
        );
        assert_eq!(
            dxil(&on_blackwell[index]),
            dxil(&tuned[index]),
            "the picked shader is the one its tune row makes"
        );
        assert_ne!(
            key(&on_blackwell[index]),
            key(&tuned[index]),
            "the pick is keyed apart from a tune row"
        );
        assert_eq!(
            elsewhere[index],
            switched_off[ROWS + index],
            "off Blackwell the switch changes nothing"
        );
    }
    for index in PICKED.len()..ROWS {
        assert_eq!(
            elsewhere[index],
            switched_off[ROWS + index],
            "off Blackwell the switch changes nothing"
        );
        assert_eq!(
            on_blackwell[index], switched_off[index],
            "the switch leaves a shader off the table alone"
        );
        assert_eq!(
            on_blackwell[index], tuned[index],
            "the tune rows leave a shader off the table alone"
        );
        assert_ne!(
            dxil(&on_blackwell[index]),
            dxil(&never_sunk[index]),
            "a shader off the table is still sunk"
        );
    }
}
