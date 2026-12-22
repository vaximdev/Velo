use std::fs;
use std::path::{Path, PathBuf};

const HOME: &str = "det.rs";

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn names_std_hash_collection(later: &str) -> bool {
    let named = |contents: &str| {
        let trim_start_result = contents.trim_start();
        ["HashMap", "HashSet"].iter().any(|item| {
            trim_start_result
                .strip_prefix(item)
                .is_some_and(|remainder| !remainder.starts_with(is_ident))
        })
    };
    match later.strip_prefix('{') {
        Some(list) => list[..list.find('}').unwrap_or(list.len())]
            .split(',')
            .any(named),
        None => named(later),
    }
}

fn violations(source: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    for (location, _) in source.match_indices("std::collections::") {
        if names_std_hash_collection(&source[location + "std::collections::".len()..]) {
            lines.push(source[..location].lines().count().max(1));
        }
    }
    for (location, _) in source.match_indices("RandomState") {
        let earlier = source[..location].chars().next_back();
        let later = source[location + "RandomState".len()..].chars().next();
        if !earlier.is_some_and(is_ident) && !later.is_some_and(is_ident) {
            lines.push(source[..location].lines().count().max(1));
        }
    }
    lines.sort_unstable();
    lines.dedup();
    lines
}

fn rust_files(folder: &Path, paths: &mut Vec<PathBuf>) {
    for record in fs::read_dir(folder).unwrap() {
        let file_path = record.unwrap().path();
        if file_path.is_dir() {
            rust_files(&file_path, paths);
        } else if file_path.extension().is_some_and(|value| value == "rs") {
            paths.push(file_path);
        }
    }
}

#[test]
fn translator_never_hashes_with_a_per_process_random_seed() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&source, &mut files);
    files.sort();
    let located: Vec<String> = files
        .iter()
        .filter(|file| file.strip_prefix(&source).unwrap() != Path::new(HOME))
        .flat_map(|file| {
            let relative = file.strip_prefix(&source).unwrap().display().to_string();
            violations(&fs::read_to_string(file).unwrap())
                .into_iter()
                .map(move |item| format!("src/{relative}:{item}"))
        })
        .collect();
    assert!(
        located.is_empty(),
        "std HashMap/HashSet/RandomState iterate in a per-process random order; use velo_shader::det instead:\n{}",
        located.join("\n")
    );
}

#[test]
fn scanner_flags_every_spelling_of_a_random_state_collection() {
    for bad in [
        "use std::collections::HashMap;",
        "use std::collections::{BTreeMap, HashSet};",
        "use std::collections::{\n    HashMap,\n    BTreeSet,\n};",
        "let m: std::collections::HashMap<u32, u32> = Default::default();",
        "let s = std::collections::HashSet::<u32>::new();",
        "let r = std::hash::RandomState::new();",
        "use std::collections::hash_map::RandomState;",
    ] {
        assert_eq!(violations(bad).len(), 1, "missed: {bad}");
    }
}

#[test]
fn scanner_accepts_deterministic_collections() {
    for good in [
        "use std::collections::{BTreeMap, BTreeSet, VecDeque};",
        "use std::collections::hash_map::Entry;",
        "use crate::det::{HashMap, HashSet};",
        "let m: crate::det::HashMap<u32, u32> = Default::default();",
        "type Map<K, V> = crate::det::HashMapWith<K, V, BuildHasherDefault<Fx>>;",
        "use std::collections::HashMapLike;",
        "struct NotRandomStateful;",
    ] {
        assert!(violations(good).is_empty(), "false positive: {good}");
    }
}
