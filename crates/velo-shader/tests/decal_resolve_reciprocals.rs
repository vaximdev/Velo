use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::process::Command;
use std::thread::Builder;

use velo_shader::emit;

const DECAL_RESOLVE_VECTORIZED: &str = "c4183d3cbee28e8e";
const V063_DIGEST_PREFIX: &str = "d773f49f";

fn on_an_nvidia_windows_wave32_host() {
    emit::set_host_max_wave(32);
    emit::set_host_native_16bit(true);
    emit::sites::set_host_rt(true, false, false);
    emit::set_host_nvidia(true);
    emit::set_host_blackwell(false);
    emit::set_host_nvidia_windows(true);
    emit::set_host_amd(false);
    emit::set_view_heap_limit(999_999);
    emit::set_view_title_limit(1_000_000 - (2 + (1 << 17) + (1 << 18)));
}

fn translated(digest: &str) -> Vec<u8> {
    let folder =
        PathBuf::from(env::var_os("VELO_TEST_LDS_RACE_DIR").expect("VELO_TEST_LDS_RACE_DIR"));
    let raw_bytes = fs::read(folder.join(format!("{digest}.dxbc"))).expect("read container");
    Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            on_an_nvidia_windows_wave32_host();
            emit::translate(&raw_bytes).expect("translate").dxil
        })
        .expect("spawn")
        .join()
        .expect("join")
}

fn run(tool: &str, dxil: &[u8], marker: &str) -> String {
    let file_path = env::temp_dir().join(format!("velo-decal-rcp-{marker}-{}.dxil", process::id()));
    fs::write(&file_path, dxil).expect("write emitted DXIL");
    let arguments: &[&str] = if tool == "dxc" { &["-dumpbin"] } else { &[] };
    let result = Command::new(tool).args(arguments).arg(&file_path).output();
    fs::remove_file(&file_path).expect("remove emitted DXIL");
    let output = result.unwrap_or_else(|error| panic!("run {tool} from PATH: {error}"));
    assert!(
        output.status.success(),
        "{tool}: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 output")
}

fn definitions(contents: &str) -> HashMap<&str, &str> {
    contents
        .lines()
        .filter_map(|text_line| text_line.trim_start().split_once(" = "))
        .filter(|(name, _)| name.starts_with('%'))
        .map(|(name, remainder)| {
            (
                name,
                remainder
                    .split(" ; ")
                    .next()
                    .unwrap_or(remainder)
                    .trim_end(),
            )
        })
        .collect()
}

fn reciprocals<'a>(definitions: &HashMap<&'a str, &'a str>) -> Vec<(&'a str, &'a str)> {
    let mut output: Vec<(&str, &str)> = definitions
        .iter()
        .filter_map(|(name, remainder)| {
            let arguments = remainder.strip_prefix("fdiv ")?;
            let denom = arguments
                .strip_prefix("arcp ")
                .unwrap_or(arguments)
                .strip_prefix("float 1.000000e+00, ")?;
            Some((*name, denom))
        })
        .collect();
    output.sort_unstable();
    output
}

fn guarded(definitions: &HashMap<&str, &str>, quotient: &str, denom: &str) -> bool {
    let finite_of_denom = format!("call i1 @dx.op.isSpecialFloat.f32(i32 10, float {denom})");
    let nonzero_denom = format!("fcmp one float {denom}, 0.000000e+00");
    let keyed_on_denom = |condition: &str| {
        definitions
            .get(condition)
            .and_then(|definition| definition.strip_prefix("and i1 "))
            .is_some_and(|operations| {
                let operations: Vec<&str> = operations.split(", ").collect();
                operations.iter().any(|operation| {
                    definitions
                        .get(operation)
                        .is_some_and(|definition| *definition == finite_of_denom)
                }) && operations.iter().any(|operation| {
                    definitions
                        .get(operation)
                        .is_some_and(|definition| *definition == nonzero_denom)
                })
            })
    };
    definitions.values().any(|definition| {
        definition
            .strip_prefix("select i1 ")
            .is_some_and(|arguments| {
                let parts: Vec<&str> = arguments.split(", ").collect();
                matches!(parts[..], [cond, picked, "float 0.000000e+00"]
                if picked == format!("float {quotient}") && keyed_on_denom(cond))
            })
    })
}

#[test]
#[ignore = "needs VELO_TEST_LDS_RACE_DIR with the title container and dxc/dxv on PATH"]
fn decal_resolve_vectorized_guards_only_the_three_nan_risk_reciprocals() {
    let dxil = translated(DECAL_RESOLVE_VECTORIZED);
    run("dxv", &dxil, "dxv");
    let listing = run("dxc", &dxil, "dump");
    let defs = definitions(&listing);
    let everything = reciprocals(&defs);
    let safe: Vec<&str> = everything
        .iter()
        .filter(|(q, d)| guarded(&defs, q, d))
        .map(|(q, _)| *q)
        .collect();
    assert_eq!(
        everything.len(),
        15,
        "v_rcp_f32 sites in the decal resolve: {everything:?}"
    );
    assert_eq!(safe.len(), 3, "guarded reciprocals: {safe:?}");
    assert_eq!(
        everything.len() - safe.len(),
        12,
        "the decal mask ramps must stay raw IEEE 1/x"
    );
}

#[test]
fn translator_digest_moved_off_v063() {
    let hex: String = velo_shader::TRANSLATOR_DIGEST
        .iter()
        .map(|translator_digest| format!("{translator_digest:02x}"))
        .collect();
    assert!(
        !hex.starts_with(V063_DIGEST_PREFIX),
        "digest {hex} still matches v0.6.3"
    );
}
