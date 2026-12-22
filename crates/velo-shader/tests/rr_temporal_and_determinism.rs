//! Stage 2 regression tests for:
//! 1. `1aa247ed3653b616` deterministic wave32 NVIDIA translation (`20x` repeats -> identical BLAKE3 + bytes).

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use velo_shader::emit;

use velo_shader::emit::{HostShader, RrRtBlend};

fn corpus_dir() -> PathBuf {
    env::var_os("VELO_CORPUS_DXBC_DIR")
        .map_or_else(|| PathBuf::from("fixtures/dxbc"), PathBuf::from)
}
const DET_HASH: &str = "1aa247ed3653b616";
const RESOLVE_OPAQUE: &str = "71883e40620a567a";
const RESOLVE_ALPHA: &str = "34992f2b65a789a5";
const SPATIAL_STD: &str = "63381c3250b287fa";
const SPATIAL_FULL: &str = "ff6fdf23ce0b9048";
const TARGETS: [&str; 4] = [RESOLVE_OPAQUE, RESOLVE_ALPHA, SPATIAL_STD, SPATIAL_FULL];
const VARIANTS: [(&str, RrRtBlend); 4] = [
    ("off", RrRtBlend::Off),
    ("strip0", RrRtBlend::Strip(0.0)),
    ("strip05", RrRtBlend::Strip(0.5)),
    ("raw", RrRtBlend::Raw),
];
const HOSTS: [&str; 2] = ["w32", "w64"];
const ENV_ARMS: [Option<&str>; 5] = [None, Some("off"), Some("0"), Some("0.5"), Some("raw")];

fn set_w32nv_host() {
    emit::set_host_native_16bit(true);
    emit::set_host_nvidia_windows(true);
    emit::set_host_max_wave(32);
    emit::set_host_nvidia(true);
    emit::set_view_heap_limit(999_999);
    emit::set_view_title_limit(1_000_000 - (2 + (1 << 17) + (1 << 18)));
}

#[test]
fn shader_1aa247ed3653b616_is_deterministic_20x_on_wave32_nvidia() {
    let file_path = corpus_dir().join(format!("{DET_HASH}.dxbc"));
    if !file_path.is_file() {
        eprintln!(
            "skipping corpus determinism check: {} missing",
            file_path.display()
        );
        return;
    }
    set_w32nv_host();
    let raw_bytes = fs::read(&file_path).unwrap();
    let first = emit::translate(&raw_bytes).unwrap();
    let first_hash = blake3::hash(&first.dxil).to_hex().to_string();
    for run in 1..20 {
        let following = emit::translate(&raw_bytes).unwrap();
        let next_hash = blake3::hash(&following.dxil).to_hex().to_string();
        assert_eq!(
            next_hash, first_hash,
            "non-deterministic DXIL on {DET_HASH} at repeat {run}"
        );
        assert_eq!(following.dxil, first.dxil);
    }
}

fn same_root_abi(host_shader: &HostShader, this_host_shader: &HostShader) -> bool {
    host_shader.stage == this_host_shader.stage
        && host_shader.user_data == this_host_shader.user_data
        && host_shader.samplers == this_host_shader.samplers
        && host_shader.static_samplers == this_host_shader.static_samplers
        && host_shader.global_sampler_regs == this_host_shader.global_sampler_regs
        && host_shader.root_cbvs == this_host_shader.root_cbvs
        && host_shader.root_srvs == this_host_shader.root_srvs
        && host_shader.root_uavs == this_host_shader.root_uavs
        && host_shader.flat_tables == this_host_shader.flat_tables
        && host_shader.promo_cbvs == this_host_shader.promo_cbvs
        && host_shader.root_indexed_views == this_host_shader.root_indexed_views
        && host_shader.half_views == this_host_shader.half_views
        && host_shader.slot_views == this_host_shader.slot_views
}

fn hex(raw_bytes: &[u8]) -> String {
    blake3::hash(raw_bytes).to_hex().to_string()
}

fn child(dump: &Path) {
    if env::var("VELO_RR_TEST_CHILD").as_deref() == Ok("w32") {
        set_w32nv_host();
    }
    for name in TARGETS {
        let raw_bytes = fs::read(corpus_dir().join(format!("{name}.dxbc"))).unwrap();
        let stock = emit::translate(&raw_bytes).unwrap();
        let rules = emit::rules_for(&raw_bytes);
        fs::write(dump.join(format!("{name}.stock.dxil")), &stock.dxil).unwrap();
        println!(
            "ROW {name} stock {} {} {} true",
            stock.dxil.len(),
            hex(&stock.dxil),
            hex(&rules)
        );
        for (variant, blend) in VARIANTS {
            let stripped = emit::translate_rr_stripped(&raw_bytes, blend).unwrap();
            let rules = emit::rules_for_rr_stripped(&raw_bytes, blend);
            fs::write(dump.join(format!("{name}.{variant}.dxil")), &stripped.dxil).unwrap();
            println!(
                "ROW {name} {variant} {} {} {} {}",
                stripped.dxil.len(),
                hex(&stripped.dxil),
                hex(&rules),
                same_root_abi(&stock, &stripped)
            );
        }
        let again = emit::translate(&raw_bytes).unwrap();
        assert_eq!(
            again.dxil, stock.dxil,
            "{name}: a stripped translation leaked into the stock one"
        );
        assert_eq!(
            emit::rules_for(&raw_bytes),
            rules,
            "{name}: stripped rules leaked into stock"
        );
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    len: usize,
    dxil: String,
    rules: String,
    abi: bool,
}

type Rows = BTreeMap<(String, String), Row>;

fn run_arm(dump: &Path, host: &str, blend: Option<&str>) -> Rows {
    fs::create_dir_all(dump).unwrap();
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .arg("--exact")
        .arg("rr_stripped_siblings_behave_on_corpus_targets")
        .arg("--nocapture")
        .env("VELO_RR_TEST_CHILD", host)
        .env("VELO_RR_TEST_DUMP", dump)
        .env_remove("VELO_RR_RT_BLEND");
    if let Some(value) = blend {
        command.env("VELO_RR_RT_BLEND", value);
    }
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "child {host} {blend:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut table_rows = Rows::new();
    for text_line in String::from_utf8(out.stdout).unwrap().lines() {
        let Some(remainder) = text_line.strip_prefix("ROW ") else {
            continue;
        };
        let pieces: Vec<_> = remainder.split_whitespace().collect();
        assert_eq!(pieces.len(), 6, "{text_line}");
        table_rows.insert(
            (pieces[0].to_owned(), pieces[1].to_owned()),
            Row {
                len: pieces[2].parse().unwrap(),
                dxil: pieces[3].to_owned(),
                rules: pieces[4].to_owned(),
                abi: pieces[5] == "true",
            },
        );
    }
    assert_eq!(table_rows.len(), TARGETS.len() * (1 + VARIANTS.len()));
    table_rows
}

fn row<'a>(table_rows: &'a Rows, name: &str, variant: &str) -> &'a Row {
    &table_rows[&(name.to_owned(), variant.to_owned())]
}

fn assert_variants(host: &str, table_rows: &Rows) {
    for name in TARGETS {
        let stock = row(table_rows, name, "stock");
        assert_eq!(
            row(table_rows, name, "off"),
            stock,
            "{host} {name}: off must be stock"
        );
        for (variant, _) in VARIANTS {
            assert!(
                row(table_rows, name, variant).abi,
                "{host} {name} {variant}: root ABI differs from stock"
            );
        }
    }
    for variant in ["strip0", "strip05", "raw"] {
        assert_eq!(
            row(table_rows, RESOLVE_ALPHA, variant),
            row(table_rows, RESOLVE_ALPHA, "stock"),
            "{host}: {variant} touched {RESOLVE_ALPHA}"
        );
    }

    let stock = row(table_rows, RESOLVE_OPAQUE, "stock");
    let strip0 = row(table_rows, RESOLVE_OPAQUE, "strip0");
    let strip05 = row(table_rows, RESOLVE_OPAQUE, "strip05");
    assert_eq!(
        row(table_rows, RESOLVE_OPAQUE, "raw"),
        strip0,
        "{host}: raw and the default strip share the cap-0 resolve"
    );
    assert_ne!(
        strip0.dxil, stock.dxil,
        "{host}: cap 0 must change {RESOLVE_OPAQUE}"
    );
    assert_ne!(
        strip05.dxil, stock.dxil,
        "{host}: cap 0.5 must change {RESOLVE_OPAQUE}"
    );
    assert_ne!(
        strip05.dxil, strip0.dxil,
        "{host}: cap 0.5 and cap 0 must differ"
    );
    assert!(
        strip0.len < stock.len,
        "{host}: cap 0 must drop the dead history of {RESOLVE_OPAQUE}"
    );
    let digests = [&stock.rules, &strip0.rules, &strip05.rules];
    assert_ne!(
        digests[0], digests[1],
        "{host}: cache keys of stock and cap 0 collide"
    );
    assert_ne!(
        digests[0], digests[2],
        "{host}: cache keys of stock and cap 0.5 collide"
    );
    assert_ne!(
        digests[1], digests[2],
        "{host}: cache keys of cap 0 and cap 0.5 collide"
    );

    for name in [SPATIAL_STD, SPATIAL_FULL] {
        let stock = row(table_rows, name, "stock");
        let spatial = row(table_rows, name, "strip0");
        assert_eq!(
            row(table_rows, name, "strip05"),
            spatial,
            "{host} {name}: the spatial strip does not depend on the cap"
        );
        assert_eq!(
            row(table_rows, name, "raw"),
            spatial,
            "{host} {name}: the spatial strip does not depend on the cap"
        );
        assert_ne!(
            spatial.dxil, stock.dxil,
            "{host} {name}: the spatial strip must change the filter"
        );
        assert!(
            spatial.len < stock.len,
            "{host} {name}: the spatial strip must drop the filter loop"
        );
        assert_ne!(
            spatial.rules, stock.rules,
            "{host} {name}: cache keys of stock and spatial strip collide"
        );
        assert_ne!(
            spatial.rules, strip0.rules,
            "{host}: spatial and temporal strip cache keys collide"
        );
    }
}

fn dump_ll(dxc: &str, file_path: &Path) -> String {
    let out = Command::new(dxc)
        .arg("-dumpbin")
        .arg(file_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "dxc -dumpbin failed for {}",
        file_path.display()
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn store_shapes(contents: &str) -> Vec<String> {
    let mut shapes: Vec<String> = contents
        .lines()
        .filter(|text_line| text_line.contains("call void @dx.op.") && text_line.contains("Store"))
        .map(|text_line| {
            let callee = text_line
                .split("@dx.op.")
                .nth(1)
                .and_then(|value| value.split('(').next())
                .unwrap_or("");
            let bit_mask = text_line
                .rsplit(", i8 ")
                .next()
                .and_then(|value| value.split(')').next())
                .unwrap_or("");
            format!("{callee}/{bit_mask}")
        })
        .collect();
    shapes.sort();
    shapes
}

fn collect_fsub_rhs(contents: &str) -> HashMap<String, String> {
    contents
        .lines()
        .filter(|text_line| text_line.contains("= fsub "))
        .filter_map(|text_line| {
            let (lhs, rhs) = text_line.split_once('=')?;
            let after_float = rhs.split_once(" float ")?.1;
            let (_hist, curr) = after_float.split_once(',')?;
            let curr_tok = curr.split(';').next()?.trim();
            Some((lhs.trim().to_owned(), curr_tok.to_owned()))
        })
        .collect()
}

fn parse_fmad_args(contents: &str) -> Option<(String, String, String)> {
    let arguments = contents.split("dx.op.tertiary.f32(i32 46,").nth(1)?;
    let arguments = arguments.split(')').next()?;
    let pieces: Vec<&str> = arguments.split(',').collect();
    if pieces.len() < 3 {
        return None;
    }
    let difference_tok = pieces[0].trim().strip_prefix("float ")?.trim().to_owned();
    let weight_tok = pieces[1].trim().strip_prefix("float ")?.trim().to_owned();
    let addend_tok = pieces[2].trim().strip_prefix("float ")?.trim().to_owned();
    Some((difference_tok, weight_tok, addend_tok))
}

fn count_lerp_fmads(contents: &str) -> usize {
    let fsub_rhs = collect_fsub_rhs(contents);
    contents
        .lines()
        .filter_map(parse_fmad_args)
        .filter(|(difference, _w, addend)| {
            fsub_rhs.get(difference).map(String::as_str) == Some(addend.as_str())
        })
        .count()
}

fn fmin_05_lines(contents: &str) -> Vec<String> {
    contents
        .lines()
        .filter(|text_line| {
            text_line.contains("dx.op.binary.f32(i32 36,")
                && text_line.contains("float 5.000000e-01)")
        })
        .filter_map(|text_line| {
            text_line
                .trim()
                .split('=')
                .next()
                .map(|item| item.trim().to_owned())
        })
        .collect()
}

fn lerp_clamps(contents: &str) -> Vec<(String, usize)> {
    let fsub_rhs = collect_fsub_rhs(contents);
    fmin_05_lines(contents)
        .into_iter()
        .filter_map(|ssa| {
            let count_result = contents
                .lines()
                .filter_map(parse_fmad_args)
                .filter(|(difference, weight, addend)| {
                    weight == &ssa
                        && fsub_rhs.get(difference).map(String::as_str) == Some(addend.as_str())
                })
                .count();
            (count_result > 0).then_some((ssa, count_result))
        })
        .collect()
}

fn assert_ir(host: &str, dxc: &str, dump: &Path) {
    let dxv = Path::new(dxc)
        .parent()
        .map(|item| item.join("dxv"))
        .filter(|item| item.is_file())
        .unwrap_or_else(|| PathBuf::from("dxv"));
    let ll = |name: &str, variant: &str| dump_ll(dxc, &dump.join(format!("{name}.{variant}.dxil")));
    for name in [RESOLVE_OPAQUE, SPATIAL_STD, SPATIAL_FULL] {
        let stock_ll = ll(name, "stock");
        let stock_stores = store_shapes(&stock_ll);
        assert!(
            !stock_stores.is_empty(),
            "{host} {name}: stock has no UAV stores"
        );
        for variant in ["stock", "strip0", "strip05"] {
            let file_path = dump.join(format!("{name}.{variant}.dxil"));
            let out = Command::new(&dxv)
                .arg(&file_path)
                .output()
                .unwrap_or_else(|error| panic!("failed to run dxv ({dxv:?}): {error}"));
            assert!(
                out.status.success()
                    && String::from_utf8_lossy(&out.stdout).contains("Validation succeeded"),
                "{host} {name} {variant}: dxv failed: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                store_shapes(&ll(name, variant)),
                stock_stores,
                "{host} {name} {variant}: UAV stores differ from stock"
            );
        }
    }

    let stock = ll(RESOLVE_OPAQUE, "stock");
    let capped = ll(RESOLVE_OPAQUE, "strip05");
    let stripped = ll(RESOLVE_OPAQUE, "strip0");
    assert!(
        lerp_clamps(&stock).is_empty(),
        "{host}: stock {RESOLVE_OPAQUE} has an FMin(0.5) feeding lerp FMads"
    );
    assert_eq!(
        fmin_05_lines(&capped).len(),
        fmin_05_lines(&stock).len() + 1,
        "{host}: cap 0.5 must insert exactly one shared FMin(weight, 0.5)"
    );
    let clamps = lerp_clamps(&capped);
    assert_eq!(
        clamps.len(),
        1,
        "{host}: cap 0.5 must have exactly one FMin(weight, 0.5) feeding lerp FMads: {clamps:?}"
    );
    assert_eq!(
        clamps[0].1, 3,
        "{host}: the shared FMin(weight, 0.5) must feed all 3 RGB resolve FMads"
    );
    let (lerps_stock, lerps_stripped) = (count_lerp_fmads(&stock), count_lerp_fmads(&stripped));
    assert!(
        lerps_stripped + 3 <= lerps_stock,
        "{host}: cap 0 must drop at least the 3 RGB lerp FMads (stock={lerps_stock}, cap0={lerps_stripped})"
    );
}

#[test]
fn rr_stripped_siblings_behave_on_corpus_targets() {
    if let Some(dump) = env::var_os("VELO_RR_TEST_DUMP")
        && env::var_os("VELO_RR_TEST_CHILD").is_some()
    {
        child(Path::new(&dump));
        return;
    }
    if !TARGETS
        .iter()
        .all(|name| corpus_dir().join(format!("{name}.dxbc")).is_file())
    {
        eprintln!(
            "skipping corpus RR check: {} missing",
            corpus_dir().display()
        );
        return;
    }

    let scratch_folder = env::temp_dir().join(format!("velo_rr_test_{}", std::process::id()));
    for host in HOSTS {
        let arms: Vec<(Option<&str>, Rows)> = ENV_ARMS
            .iter()
            .enumerate()
            .map(|(index, blend)| {
                (
                    *blend,
                    run_arm(
                        &scratch_folder.join(host).join(index.to_string()),
                        host,
                        *blend,
                    ),
                )
            })
            .collect();
        let (_, first) = &arms[0];
        for (blend, table_rows) in &arms[1..] {
            assert_eq!(
                table_rows, first,
                "{host}: VELO_RR_RT_BLEND={blend:?} changed a translation or its rules"
            );
        }
        assert_variants(host, first);
        if let Ok(dxc) = env::var("DXC_6_10") {
            assert_ir(host, &dxc, &scratch_folder.join(host).join("0"));
        }
    }
    let _ = fs::remove_dir_all(&scratch_folder);
}
