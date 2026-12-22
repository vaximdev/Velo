use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::thread::Builder;
use velo_shader::emit;

const TEST_NAME: &str = "corpus_translation_is_byte_identical_across_processes";
const CHILD_OUT: &str = "VELO_DETERMINISM_CHILD_OUT";
const CHILD_THREADS: &str = "VELO_DETERMINISM_CHILD_THREADS";
const CHILD_REVERSE: &str = "VELO_DETERMINISM_CHILD_REVERSE";

fn set_host(name: &str) {
    match name {
        "w32nv" => {
            emit::set_host_native_16bit(true);
            emit::set_host_nvidia_windows(true);
            emit::set_host_max_wave(32);
            emit::set_host_nvidia(true);
            emit::set_view_heap_limit(999_999);
            emit::set_view_title_limit(1_000_000 - (2 + (1 << 17) + (1 << 18)));
        }
        "w64" => {
            emit::set_host_native_16bit(true);
            emit::set_host_max_wave(64);
            emit::set_host_nvidia(false);
        }
        "default" => {}
        another => panic!("VELO_DETERMINISM_HOST={another}"),
    }
}

fn corpus(folder: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(folder)
        .unwrap_or_else(|error| panic!("{}: {error}", folder.display()))
        .filter_map(Result::ok)
        .map(|item| item.path())
        .filter(|item| item.extension().and_then(|value| value.to_str()) == Some("dxbc"))
        .collect();
    entries.sort();
    entries
}

fn translate_all(entries: &[PathBuf], threads: usize) -> Vec<String> {
    let following = AtomicUsize::new(0);
    let lines = Mutex::new(Vec::with_capacity(entries.len()));
    thread::scope(|s| {
        for _ in 0..threads {
            Builder::new()
                .stack_size(256 << 20)
                .spawn_scoped(s, || {
                    loop {
                        let add = following.fetch_add(1, Ordering::Relaxed);
                        let Some(file_path) = entries.get(add) else {
                            break;
                        };
                        let stem = file_path
                            .file_stem()
                            .unwrap()
                            .to_string_lossy()
                            .into_owned();
                        let text_line = match emit::translate(&fs::read(file_path).unwrap()) {
                            Ok(output) => format!(
                                "{stem}\tOK\t{}\t{}",
                                output.dxil.len(),
                                blake3::hash(&output.dxil).to_hex()
                            ),
                            Err(error) => format!("{stem}\tERR\t0\t{error}"),
                        };
                        lines.lock().unwrap().push(text_line);
                    }
                })
                .unwrap();
        }
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    lines
}

fn run_child(file_path: &Path, threads: usize, reverse: bool) -> Child {
    Command::new(env::current_exe().unwrap())
        .args([TEST_NAME, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_OUT, file_path)
        .env(CHILD_THREADS, threads.to_string())
        .env(CHILD_REVERSE, if reverse { "1" } else { "0" })
        .spawn()
        .expect("spawn determinism child")
}

#[test]
fn corpus_translation_is_byte_identical_across_processes() {
    let Some(folder) = env::var_os("VELO_DETERMINISM_CORPUS").map(PathBuf::from) else {
        eprintln!("skipping cross-process determinism: VELO_DETERMINISM_CORPUS unset");
        return;
    };
    set_host(
        env::var("VELO_DETERMINISM_HOST")
            .as_deref()
            .unwrap_or("default"),
    );
    let mut entries = corpus(&folder);
    if let Some(output) = env::var_os(CHILD_OUT) {
        if env::var(CHILD_REVERSE).as_deref() == Ok("1") {
            entries.reverse();
        }
        let threads = env::var(CHILD_THREADS)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1);
        fs::write(output, translate_all(&entries, threads).join("\n") + "\n").unwrap();
        return;
    }
    assert!(
        !entries.is_empty(),
        "no .dxbc files in {}",
        folder.display()
    );
    let scratch = env::temp_dir().join(format!("velo-determinism-{}", std::process::id()));
    fs::create_dir_all(&scratch).unwrap();
    let outs = [scratch.join("a.tsv"), scratch.join("b.tsv")];
    let mut children = [run_child(&outs[0], 12, false), run_child(&outs[1], 5, true)];
    for child in &mut children {
        assert!(child.wait().unwrap().success(), "determinism child failed");
    }
    let [left, right] = outs.map(|out| fs::read_to_string(out).unwrap());
    let (texts, this_texts): (Vec<&str>, Vec<&str>) =
        (left.lines().collect(), right.lines().collect());
    assert_eq!(texts.len(), entries.len(), "first process skipped shaders");
    assert_eq!(
        this_texts.len(),
        entries.len(),
        "second process skipped shaders"
    );
    let differing: Vec<String> = texts
        .iter()
        .zip(&this_texts)
        .filter(|(contents, this_text)| contents != this_text)
        .map(|(contents, this_text)| format!("{contents}\n  vs {this_text}"))
        .collect();
    fs::remove_dir_all(&scratch).ok();
    assert!(
        differing.is_empty(),
        "{} of {} shaders differ across processes:\n{}",
        differing.len(),
        texts.len(),
        differing.join("\n")
    );
    eprintln!(
        "cross-process determinism: {} shaders byte-identical",
        texts.len()
    );
}
