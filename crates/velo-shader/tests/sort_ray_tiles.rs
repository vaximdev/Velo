use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::Builder;

use velo_shader::emit;

static LISTINGS: AtomicUsize = AtomicUsize::new(0);

const SORTS: [(&str, u32, u32, u32); 2] = [
    ("a1bf269d5b19f025", 640, 681, 937),
    ("b1317a69b11072be", 640, 640, 896),
];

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

fn corpus() -> PathBuf {
    PathBuf::from(env::var_os("VELO_TEST_LDS_RACE_DIR").expect("VELO_TEST_LDS_RACE_DIR"))
}

fn translated(container: &Path, fast_scan: bool) -> Vec<u8> {
    let raw_bytes = fs::read(container).expect("read container");
    Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            on_an_nvidia_windows_wave32_host();
            emit::with_f1_fast_scan(fast_scan, || {
                emit::translate(&raw_bytes).expect("translate").dxil
            })
        })
        .expect("spawn")
        .join()
        .expect("join")
}

fn listing(digest: &str) -> String {
    listing_with(digest, true)
}

fn listing_with(digest: &str, fast_scan: bool) -> String {
    disassembled(
        digest,
        translated(&corpus().join(format!("{digest}.dxbc")), fast_scan),
    )
}

fn disassembled(digest: &str, dxil: Vec<u8>) -> String {
    let unique = LISTINGS.fetch_add(1, Ordering::Relaxed);
    let file_path = env::temp_dir().join(format!(
        "velo-sort-ray-tiles-{digest}-{}-{unique}.dxil",
        process::id()
    ));
    fs::write(&file_path, dxil).expect("write emitted DXIL");
    let result = Command::new("dxc").arg("-dumpbin").arg(&file_path).output();
    fs::remove_file(&file_path).expect("remove emitted DXIL");
    let output = result.expect("run dxc from PATH");
    assert!(
        output.status.success(),
        "dxc -dumpbin: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("DXIL listing")
}

fn definitions(contents: &str) -> HashMap<&str, &str> {
    contents
        .lines()
        .filter_map(|text_line| text_line.trim_start().split_once(" = "))
        .filter(|(name, _)| name.starts_with('%'))
        .map(|(name, remainder)| (name, remainder.split(" ; ").next().unwrap_or(remainder)))
        .collect()
}

fn operands(contents: &str) -> Vec<&str> {
    contents
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '%' || c == '_' || c == '.'))
        .filter(|item| item.starts_with('%') && item.len() > 1)
        .collect()
}

fn clamped<'a>(definitions: &HashMap<&'a str, &'a str>, contents: &str, title: u32) -> bool {
    let Some(arguments) = contents.strip_prefix("select i1 ") else {
        return false;
    };
    let pieces: Vec<&str> = arguments.split(", ").collect();
    let [condition, index, zero] = pieces[..] else {
        return false;
    };
    let (Some(index), true) = (index.strip_prefix("i32 "), zero == "i32 0") else {
        return false;
    };
    definitions
        .get(condition)
        .is_some_and(|definition| *definition == format!("icmp ult i32 {index}, {title}"))
}

fn carried(contents: &str) -> Vec<&str> {
    match contents.strip_prefix("select i1 ") {
        Some(arguments) => arguments
            .split(", ")
            .skip(1)
            .filter_map(|item| item.strip_prefix("i32 "))
            .filter(|item| item.starts_with('%'))
            .collect(),
        None => operands(contents),
    }
}

fn group_derived<'a>(definitions: &HashMap<&'a str, &'a str>, title: u32) -> HashSet<&'a str> {
    let mut located: HashSet<&str> = definitions
        .iter()
        .filter(|(_, remainder)| remainder.contains("@dx.op.groupId"))
        .map(|(name, _)| *name)
        .collect();
    assert!(!located.is_empty(), "no group id");
    let mut earlier = 0;
    while located.len() != earlier {
        earlier = located.len();
        for (&name, &remainder) in definitions {
            let created = ["load ", "call ", "phi "]
                .iter()
                .all(|item| !remainder.starts_with(item))
                && !clamped(definitions, remainder, title);
            if created && carried(remainder).iter().any(|item| located.contains(item)) {
                located.insert(name);
            }
        }
    }
    located
}

fn lds_index(contents: &str) -> Option<&str> {
    (contents.starts_with("getelementptr ") && contents.contains("@lds, i32 0, i32 %"))
        .then(|| contents.rsplit(", i32 ").next())
        .flatten()
}

fn uses<'a>(contents: &'a str, name: &str) -> Vec<&'a str> {
    contents
        .lines()
        .map(str::trim_start)
        .filter(|item| operands(item.split_once(" = ").map_or(*item, |(_, r)| r)).contains(&name))
        .collect()
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn the_sorts_scan_their_histograms_with_host_wave_operations_behind_a_meeting() {
    for (digest, _, dwords, _) in SORTS {
        let contents = listing(digest);
        let (scans, unmet) = host_scans(&contents);
        assert!(scans > 0, "{digest}: no host scan");
        assert_eq!(unmet, 0, "{digest}: a scan no meeting stands before");
        assert!(
            contents.contains(&format!(
                "@lds = external addrspace(3) global [{dwords} x i32]"
            )),
            "{digest}: LDS size"
        );
    }
}

fn host_scans(contents: &str) -> (usize, usize) {
    let mut met = false;
    let (mut scans, mut unmet) = (0, 0);
    for text_line in contents.lines() {
        if text_line.starts_with("; <label>:") {
            met = false;
        } else if text_line.contains("call void @dx.op.barrier(i32 80, i32 ") {
            met = true;
        } else if text_line.contains("call ")
            && [
                "@dx.op.wavePrefixOp",
                "@dx.op.waveActiveOp",
                "@dx.op.waveActiveBit",
            ]
            .iter()
            .any(|operation| text_line.contains(operation))
        {
            scans += 1;
            unmet += usize::from(!met);
        }
    }
    (scans, unmet)
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn a_host_scan_after_a_lane_loop_stands_behind_a_meeting_of_its_own_block() {
    for digest in ["1f1fbd86759b3da2", "0f9382de73901605", "926c46bab3b86bd6"] {
        let (through_lds, elsewhere) = host_scans(&listing_with(digest, false));
        let (scans, unmet) = host_scans(&listing(digest));
        assert!(scans > through_lds, "{digest}: no scan left LDS");
        assert_eq!(
            unmet, elsewhere,
            "{digest}: a scan after a lane loop without a meeting before it"
        );
    }
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn the_stand_in_triangle_is_made_only_off_the_path_that_reads_the_copied_one() {
    let contents = listing("6d7fe7745ab9c6d8");
    let (mut stand_instruction, mut with_the_hit) = (0, 0);
    for block in contents.split("; <label>:") {
        let directions = block
            .matches("@dx.op.rayQuery_StateVector.f32(i32 212,")
            .count();
        stand_instruction += directions;
        if directions > 0 && block.contains("@dx.op.rayQuery_StateScalar.i32(i32 184,") {
            with_the_hit += 1;
        }
    }
    assert!(stand_instruction > 0, "no stand-in triangle");
    assert_eq!(
        with_the_hit, 0,
        "a stand-in triangle made before the hit is known"
    );
    assert!(
        contents
            .matches("@dx.op.rayQuery_StateScalar.i32(i32 209,")
            .count()
            <= 7,
        "a geometry read twice in a query"
    );
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn the_first_thread_fills_the_classification_table_in_a_few_blocks() {
    let digest = "b8f3f7979d6bbc50";
    let dxil = |fixed: bool| {
        let raw_bytes = fs::read(corpus().join(format!("{digest}.dxbc"))).expect("read container");
        Builder::new()
            .stack_size(256 << 20)
            .spawn(move || {
                on_an_nvidia_windows_wave32_host();
                emit::with_fixed_lds_stores(fixed, || {
                    emit::translate(&raw_bytes).expect("translate").dxil
                })
            })
            .expect("spawn")
            .join()
            .expect("translate thread")
    };
    let (gathered, apart) = (
        disassembled(digest, dxil(true)),
        disassembled(digest, dxil(false)),
    );
    let (blocks, stores) = (
        |contents: &str| contents.matches("; <label>:").count(),
        |contents: &str| contents.matches("store i32 ").count(),
    );
    assert_eq!(
        stores(&gathered),
        stores(&apart),
        "{digest}: a store lost or made"
    );
    assert!(
        blocks(&apart) > 1500,
        "{digest}: its stores were not one branch each"
    );
    assert!(
        blocks(&gathered) < 60,
        "{digest}: {} blocks",
        blocks(&gathered)
    );
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn a_scan_past_a_loop_whose_limit_is_folded_leaves_lds() {
    let digest = "7168dd781ca7efb9";
    let (fast, through_lds) = (listing(digest), listing_with(digest, false));
    assert!(
        fast.contains("@lds = external addrspace(3) global [161 x i32]"),
        "{digest}: LDS size"
    );
    assert!(
        through_lds.contains("@lds = external addrspace(3) global [225 x i32]"),
        "{digest}: LDS size through LDS"
    );
    assert!(
        fast.contains("call i32 @dx.op.waveActiveOp"),
        "{digest}: no host wave scan"
    );
    assert!(
        !through_lds.contains("@dx.op.waveActiveOp"),
        "{digest}: wave scan through LDS"
    );
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn the_sorts_scan_their_histograms_through_lds_when_asked() {
    for (digest, _, _, dwords) in SORTS {
        let contents = listing_with(digest, false);
        let calls: Vec<&str> = contents
            .lines()
            .filter(|text_line| {
                text_line.contains("call ")
                    && (text_line.contains("@dx.op.wavePrefixOp")
                        || text_line.contains("@dx.op.waveActiveOp"))
            })
            .collect();
        assert!(calls.is_empty(), "{digest}: {calls:?}");
        assert!(
            contents.contains(&format!(
                "@lds = external addrspace(3) global [{dwords} x i32]"
            )),
            "{digest}: LDS size"
        );
        assert!(
            contents.contains("call void @dx.op.barrier(i32 80, i32 9)"),
            "{digest}: no meeting"
        );
    }
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn the_sorts_loop_limits_leave_through_the_loops_exits() {
    for (digest, _, _, _) in SORTS {
        let contents = listing(digest);
        let defs = definitions(&contents);
        let limits: Vec<&str> = defs
            .iter()
            .filter(|(_, remainder)| {
                remainder.starts_with("icmp ")
                    && (remainder.ends_with(", 4096") || remainder.ends_with(", 4095"))
                    && remainder.contains(" i32 %")
            })
            .map(|(name, _)| *name)
            .collect();
        assert!(!limits.is_empty(), "{digest}: no loop limit");
        for limit in limits {
            let branches: Vec<&str> = uses(&contents, limit)
                .into_iter()
                .filter(|item| item.starts_with("br "))
                .collect();
            assert!(
                branches.is_empty(),
                "{digest}: {limit} branches on its own: {branches:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn the_sorts_group_indexed_lds_stays_inside_the_titles_dwords() {
    for (digest, title, _, _) in SORTS {
        let contents = listing(digest);
        let defs = definitions(&contents);
        let derived = group_derived(&defs, title);
        let outside: Vec<&str> = defs
            .values()
            .filter_map(|definition| lds_index(definition))
            .filter(|index| derived.contains(index))
            .collect();
        assert!(outside.is_empty(), "{digest}: {outside:?}");
        let guarded = defs
            .values()
            .filter_map(|definition| lds_index(definition))
            .filter(|item| {
                defs.get(item)
                    .is_some_and(|definition| clamped(&defs, definition, title))
            })
            .count();
        assert!(guarded > 0, "{digest}: no clamped title index");
    }
}
