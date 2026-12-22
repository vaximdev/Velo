use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use velo_shader::emit::hdr_join::{BLITS, PROGRAMS};

fn composite_variants() -> Vec<String> {
    let file_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../velo-gpu/src/tonemap.rs");
    let contents = fs::read_to_string(file_path).unwrap();
    let list = contents
        .split("COMPOSITE_VARIANTS: &[&str] = &[")
        .nth(1)
        .expect("the composite list");
    let list = list.split("];").next().unwrap();
    let hashes: Vec<String> = list
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    assert!(!hashes.is_empty(), "no composite variants listed");
    for digest in &hashes {
        assert!(
            digest.len() == 16 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{digest}"
        );
    }
    hashes
}

fn includes(source: &str) -> Vec<&str> {
    source
        .lines()
        .filter_map(|text_line| text_line.trim().strip_prefix("#include \""))
        .filter_map(|remainder| remainder.split_once('"').map(|(name, _)| name))
        .collect()
}

fn check_includes(file_path: &Path, checked: &mut HashSet<PathBuf>) {
    let file_path = file_path
        .canonicalize()
        .unwrap_or_else(|error| panic!("{}: {error}", file_path.display()));
    if checked.insert(file_path.clone()) {
        let source = fs::read_to_string(&file_path).unwrap();
        for name in includes(&source) {
            check_includes(&file_path.parent().unwrap().join(name), checked);
        }
    }
}

#[test]
fn runtime_hdr_covers_the_composites_and_output_blits() {
    let mut expected: Vec<_> = composite_variants()
        .iter()
        .map(|digest| u64::from_str_radix(digest, 16).unwrap())
        .collect();
    expected.sort_unstable();
    let mut actual = PROGRAMS.to_vec();
    actual.sort_unstable();
    assert_eq!(actual.len(), 12);
    assert_eq!(actual, expected);
    assert_eq!(BLITS, &[0x76cf21306691cd0c, 0x6c948c6e56430fb7]);

    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/hdr");
    check_includes(&folder.join("join_probe.hlsl"), &mut Default::default());
    let content = include_str!("../src/emit/join/hdr_join.ll");
    assert!(
        content
            .lines()
            .next()
            .unwrap()
            .contains("-HV 2021 -O3 -Gis")
    );
    assert!(!content.contains(" fast "));
}
