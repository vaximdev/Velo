//! Integration test proving `VELO_SHADER_TUNE_JSON` + `ShaderTuneVec` satisfies
//! strict `Cache: PARTIAL` per-hash isolation in `velo_shader::emit::rules_for`.

use std::env;
use std::path::PathBuf;

fn corpus_dir() -> PathBuf {
    env::var_os("VELO_CORPUS_DXBC_DIR")
        .map_or_else(|| PathBuf::from("fixtures/dxbc"), PathBuf::from)
}

#[test]
fn tune_json_changes_only_target_hash_cache_key() {
    let corpus = corpus_dir();
    let target_p = corpus.join("4a399c417a239bc8.dxbc");
    let other_p = corpus.join("59b1ba494f18c894.dxbc");
    if !target_p.is_file() || !other_p.is_file() {
        eprintln!("skipping tune_json_changes_only_target_hash_cache_key: corpus missing");
        return;
    }
    let target_bytes = std::fs::read(&target_p).unwrap();
    let other_bytes = std::fs::read(&other_p).unwrap();

    // Baseline check when VELO_SHADER_TUNE_JSON is unset vs set in child process.
    let k_target = velo_shader::emit::rules_for(&target_bytes);
    let k_other = velo_shader::emit::rules_for(&other_bytes);

    if env::var("VELO_SHADER_TUNE_JSON").is_ok() {
        println!("TUNED target={} other={}", hex(&k_target), hex(&k_other));
    } else {
        let scratch = env::temp_dir().join("velo_tune_partial_cache_test.json");
        std::fs::write(
            &scratch,
            r#"{"shaders": {"4a399c417a239bc8": {"native_f16": "Off", "sink_lca": "CbvOnly"}}}"#,
        )
        .unwrap();
        let executable = env::current_exe().unwrap();
        let out = std::process::Command::new(executable)
            .arg("tune_json_changes_only_target_hash_cache_key")
            .arg("--nocapture")
            .env("VELO_SHADER_TUNE_JSON", &scratch)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&scratch);
        assert!(
            out.status.success(),
            "child test failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let text_line = stdout
            .lines()
            .find(|this_line| this_line.starts_with("TUNED "))
            .expect("missing TUNED line");
        let pieces: Vec<&str> = text_line.split_whitespace().collect();
        let tuned_target = pieces[1].strip_prefix("target=").unwrap();
        let tuned_other = pieces[2].strip_prefix("other=").unwrap();
        assert_ne!(
            tuned_target,
            hex(&k_target),
            "target hash rules_for MUST change when tuned"
        );
        assert_eq!(
            tuned_other,
            hex(&k_other),
            "untuned hash rules_for MUST remain bit-identical (Cache: PARTIAL)"
        );
    }
}

fn hex(raw_bytes: &[u8]) -> String {
    raw_bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn pressure_hoist_override_is_partial_cache_isolated() {
    let corpus = corpus_dir();
    let target_p = corpus.join("4a399c417a239bc8.dxbc");
    let other_p = corpus.join("59b1ba494f18c894.dxbc");
    if !target_p.is_file() || !other_p.is_file() {
        eprintln!("skipping pressure_hoist_override_is_partial_cache_isolated: corpus missing");
        return;
    }
    let target_bytes = std::fs::read(&target_p).unwrap();
    let other_bytes = std::fs::read(&other_p).unwrap();

    if env::var("VELO_PH_TEST_CHILD").is_ok() {
        let k_target = velo_shader::emit::rules_for(&target_bytes);
        let k_other = velo_shader::emit::rules_for(&other_bytes);
        println!("PH_TUNED target={} other={}", hex(&k_target), hex(&k_other));
        return;
    }

    let run_child = |json: Option<&str>| -> (String, String) {
        let scratch =
            env::temp_dir().join(format!("velo_ph_partial_cache_{}.json", std::process::id()));
        let executable = env::current_exe().unwrap();
        let mut command = std::process::Command::new(executable);
        command
            .arg("--exact")
            .arg("pressure_hoist_override_is_partial_cache_isolated")
            .arg("--nocapture")
            .env("VELO_PH_TEST_CHILD", "1")
            .env_remove("VELO_SHADER_TUNE_JSON");
        if let Some(this_json) = json {
            std::fs::write(&scratch, this_json).unwrap();
            command.env("VELO_SHADER_TUNE_JSON", &scratch);
        }
        let out = command.output().unwrap();
        let _ = std::fs::remove_file(&scratch);
        assert!(
            out.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let text_line = stdout
            .lines()
            .find(|this_line| this_line.starts_with("PH_TUNED "))
            .expect("missing PH_TUNED");
        let pieces: Vec<&str> = text_line.split_whitespace().collect();
        (
            pieces[1].strip_prefix("target=").unwrap().to_owned(),
            pieces[2].strip_prefix("other=").unwrap().to_owned(),
        )
    };

    let (t_base, o_base) = run_child(None);
    let (t_true, o_true) = run_child(Some(
        r#"{"shaders": {"4a399c417a239bc8": {"pressure_hoist": true}}}"#,
    ));
    let (t_false, o_false) = run_child(Some(
        r#"{"shaders": {"4a399c417a239bc8": {"pressure_hoist": false}}}"#,
    ));
    let (t_empty, o_empty) = run_child(Some(r#"{"shaders": {"4a399c417a239bc8": {}}}"#));

    assert_ne!(
        t_true, t_base,
        "pressure_hoist=true must change target rules_for"
    );
    assert_ne!(
        t_false, t_base,
        "pressure_hoist=false must change target rules_for"
    );
    assert_ne!(
        t_true, t_false,
        "pressure_hoist true vs false must yield distinct digests"
    );
    assert_eq!(
        t_empty, t_base,
        "absent pressure_hoist override must keep baseline digest"
    );
    assert_eq!(
        o_true, o_base,
        "untuned hash must remain bit-identical under pressure_hoist=true"
    );
    assert_eq!(
        o_false, o_base,
        "untuned hash must remain bit-identical under pressure_hoist=false"
    );
    assert_eq!(
        o_empty, o_base,
        "untuned hash must remain bit-identical under empty entry"
    );
}
