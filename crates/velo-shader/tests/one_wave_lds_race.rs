use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::Builder;

use velo_shader::emit;

static LISTINGS: AtomicUsize = AtomicUsize::new(0);

const MEETING: &str = "call void @dx.op.barrier(i32 80, i32 9)";

const FIXED: [(&str, usize); 7] = [
    ("002e93a6cc2aa355", 1),
    ("0e64f14fae060d04", 5),
    ("559d9f0184e15fe3", 4),
    ("96ccb14ef981fd85", 5),
    ("d3c330847c597f3c", 1),
    ("dbdbf36298727135", 1),
    ("ecbdc68c0c21db6f", 1),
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

fn translated(container: &Path) -> Vec<u8> {
    let raw_bytes = fs::read(container).expect("read container");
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

fn listing(digest: &str) -> String {
    let dxil = translated(&corpus().join(format!("{digest}.dxbc")));
    let unique = LISTINGS.fetch_add(1, Ordering::Relaxed);
    let file_path = env::temp_dir().join(format!(
        "velo-lds-race-{digest}-{}-{unique}.dxil",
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

fn lds_access(text_line: &str) -> bool {
    text_line.contains("addrspace(3)") && !text_line.contains("getelementptr")
}

fn lds_write(text_line: &str) -> bool {
    lds_access(text_line)
        && (text_line.trim_start().starts_with("store ")
            || text_line.contains("atomicrmw ")
            || text_line.contains("cmpxchg "))
}

fn lds_read(text_line: &str) -> bool {
    lds_access(text_line)
        && (text_line.contains(" = load ")
            || text_line.contains(" = atomicrmw ")
            || text_line.contains(" = cmpxchg "))
}

fn meetings(lines: &[&str]) -> Vec<usize> {
    lines
        .iter()
        .enumerate()
        .filter(|(_, text_line)| text_line.contains(MEETING))
        .map(|(index, _)| index)
        .collect()
}

fn next_lds_access_in_block<'a>(lines: &[&'a str], origin: usize) -> Option<&'a str> {
    lines[origin + 1..]
        .iter()
        .take_while(|text_line| !text_line.trim().is_empty())
        .find(|text_line| lds_access(text_line))
        .copied()
}

fn pointer_of(access: &str) -> &str {
    access
        .rsplit("addrspace(3)* ")
        .next()
        .and_then(|value| value.split(',').next())
        .expect("LDS pointer")
}

fn address_of<'a>(lines: &[&'a str], pointer: &str) -> Option<&'a str> {
    let definition = format!("  {pointer} = getelementptr ");
    lines
        .iter()
        .find(|text_line| text_line.starts_with(&definition))
        .and_then(|this_lines| this_lines.split_once(" = "))
        .map(|(_, address)| address)
}

const MERGE_READS: [&str; 5] = [
    "002e93a6cc2aa355",
    "0e64f14fae060d04",
    "559d9f0184e15fe3",
    "96ccb14ef981fd85",
    "dbdbf36298727135",
];

const SLOT_512: [&str; 2] = ["002e93a6cc2aa355", "dbdbf36298727135"];

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn every_one_wave_lds_race_meets_between_its_write_and_its_read() {
    for (digest, expected) in FIXED {
        let contents = listing(digest);
        let lines: Vec<&str> = contents.lines().collect();
        let location = meetings(&lines);
        assert_eq!(location.len(), expected, "{digest}: {location:?}");
        for item in location {
            assert!(
                lines[..item].iter().any(|this_line| lds_write(this_line)),
                "{digest}: no LDS write before the meeting on line {item}"
            );
            assert!(
                lines[item..].iter().any(|this_line| lds_read(this_line)),
                "{digest}: no LDS read after the meeting on line {item}"
            );
        }
    }
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn the_shadow_checkerboard_meets_at_the_merge_before_reading_its_lane_zero_slot() {
    let contents = listing("559d9f0184e15fe3");
    let lines: Vec<&str> = contents.lines().collect();
    let merge = meetings(&lines)
        .into_iter()
        .find(|&item| {
            lines[item + 1].contains("addrspace(3)* @lds, i32 0, i32 0")
                && lines[item + 2].contains(" = load i32, i32 addrspace(3)* ")
        })
        .expect("a meeting right before the read of LDS dword 0");
    let label = lines[merge - 1];
    assert!(label.starts_with("; <label>:"), "{label}");
    let predicates = label.split_once("preds = ").expect("merge predecessors").1;
    assert!(predicates.split(", ").count() > 1, "{label}");
}

#[test]
#[ignore = "requires VELO_TEST_LDS_RACE_DIR with the title's containers and dxc on PATH"]
fn merge_meetings_come_right_before_the_lds_read_in_their_block() {
    for digest in MERGE_READS {
        let contents = listing(digest);
        let lines: Vec<&str> = contents.lines().collect();
        let reads: Vec<&str> = meetings(&lines)
            .into_iter()
            .filter_map(|item| next_lds_access_in_block(&lines, item))
            .collect();
        assert!(
            reads.iter().any(|this_read| lds_read(this_read)),
            "{digest}: no meeting directly ahead of an LDS read: {reads:?}"
        );
        assert!(
            reads.iter().all(|this_read| lds_read(this_read)),
            "{digest}: a meeting directly ahead of an LDS write: {reads:?}"
        );
        if SLOT_512.contains(&digest) {
            let read = reads
                .iter()
                .find(|this_read| lds_read(this_read))
                .expect("read");
            let address = address_of(&lines, pointer_of(read)).expect("read address");
            assert!(
                address.ends_with("@lds, i32 0, i32 512"),
                "{digest}: {address}"
            );
            let stored = lines.iter().any(|text_line| {
                lds_write(text_line)
                    && text_line.trim_start().starts_with("store ")
                    && address_of(&lines, pointer_of(text_line)) == Some(address)
            });
            assert!(stored, "{digest}: no store to the slot the merge reads");
        }
    }
}
