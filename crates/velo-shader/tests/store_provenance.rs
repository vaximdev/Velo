use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use velo_shader::emit::{StoreProvenance, translate};

#[path = "page_boundaries/page_boundary_input.rs"]
mod page_boundary_input;

#[test]
fn raw_memory_store_and_fault_ring_have_separate_provenance() {
    let v_mov = |target: u32, source: u32| 0x7E00_0200 | target << 17 | source;
    let address = [v_mov(0, 0), v_mov(1, 1)];
    let finish = 0xBF81_0000;
    let null = 125 << 16;
    let lower = |data_words: &[u32]| {
        let mut code = address.to_vec();
        code.extend_from_slice(data_words);
        code.push(finish);
        translate(&page_boundary_input::boundary_container(
            &code,
            6,
            4 << 1,
            [1, 1, 1],
        ))
        .unwrap()
        .store_provenance
    };
    let read = lower(&[0xDC00_8000 | 0x0D << 18, 4 << 24 | null]);
    assert_eq!(read.store_flags, StoreProvenance::STORES_FAULT_RING);
    assert!(read.accesses_resources);
    assert!(!read.writes_root_uav());
    let write = lower(&[
        v_mov(4, 129),
        v_mov(5, 129),
        0xDC00_8000 | 0x1D << 18,
        null | 4 << 8,
    ]);
    assert_eq!(
        write.store_flags,
        StoreProvenance::STORES_FAULT_RING | StoreProvenance::STORES_RAW_MEMORY_ADDR,
    );
}

fn paths(folder: &Path, extension: &str) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|record| record.unwrap().path())
        .filter(|file_path| file_path.extension().is_some_and(|ext| ext == extension))
        .collect();
    files.sort_unstable();
    files
}

#[test]
fn store_provenance_corpus() {
    if let Some(pack) = std::env::var_os("VELO_STORE_PROVENANCE_REPLACEMENTS") {
        let mut distribution = BTreeMap::new();
        let mut folders = vec![PathBuf::from(pack)];
        while let Some(folder) = folders.pop() {
            for record in fs::read_dir(folder).unwrap() {
                let record = record.unwrap();
                let type_id = record.file_type().unwrap();
                let file_path = record.path();
                if type_id.is_dir() && record.file_name() != "cache" {
                    folders.push(file_path);
                } else if type_id.is_file()
                    && file_path.extension().is_some_and(|ext| ext == "dxil")
                {
                    let stores = StoreProvenance::scan_dxil(&fs::read(file_path).unwrap());
                    *distribution.entry(stores.store_flags).or_insert(0) += 1;
                }
            }
        }
        assert!(!distribution.is_empty());
        println!("replacement DXIL flags: {distribution:x?}");
    }
    let Some(catalog) = std::env::var_os("VELO_STORE_PROVENANCE_CORPUS") else {
        return;
    };
    velo_shader::emit::set_host_native_16bit(true);
    velo_shader::emit::set_host_nvidia_windows(true);
    velo_shader::emit::set_host_max_wave(32);
    velo_shader::emit::set_host_nvidia(true);
    velo_shader::emit::set_view_heap_limit(999_999);
    velo_shader::emit::set_view_title_limit(1_000_000 - (2 + (1 << 17) + (1 << 18)));
    let files = paths(Path::new(&catalog), "dxbc");
    let following = AtomicUsize::new(0);
    let (mut distribution, mut errors) = (BTreeMap::new(), 0);
    let mut compute_examples = BTreeMap::<u16, String>::new();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..12)
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(256 << 20)
                    .spawn_scoped(scope, || {
                        let (mut counts, mut failed) = (BTreeMap::<u16, usize>::new(), 0);
                        let mut examples = BTreeMap::new();
                        while let Some(file_path) =
                            files.get(following.fetch_add(1, Ordering::Relaxed))
                        {
                            let name = file_path.file_stem().unwrap().to_str().unwrap();
                            match translate(&fs::read(file_path).unwrap()) {
                                Ok(shader) => {
                                    let stores = shader.store_provenance;
                                    if matches!(name, "792af18f4ca4c474" | "369cbe906ea72764") {
                                        assert!(
                                            stores.store_flags
                                                & StoreProvenance::STORES_FIXED_TABLE_BUF
                                                != 0,
                                            "{name}: {stores:x?}"
                                        );
                                        println!("{name}: {stores:x?}");
                                    }
                                    if shader.stage == velo_shader::HwStage::Cs {
                                        examples
                                            .entry(stores.store_flags)
                                            .or_insert_with(|| name.to_owned());
                                    }
                                    *counts.entry(stores.store_flags).or_default() += 1;
                                }
                                Err(error) => {
                                    if matches!(name, "792af18f4ca4c474" | "369cbe906ea72764") {
                                        panic!("{name}: {error}");
                                    }
                                    failed += 1;
                                }
                            }
                        }
                        (counts, failed, examples)
                    })
                    .unwrap()
            })
            .collect();
        for worker_thread in workers {
            let (counts, failed, examples) = worker_thread.join().unwrap();
            for (flag_bits, name) in examples {
                compute_examples
                    .entry(flag_bits)
                    .and_modify(|first| {
                        if name < *first {
                            first.clone_from(&name);
                        }
                    })
                    .or_insert(name);
            }
            errors += failed;
            for (flag_bits, total) in counts {
                *distribution.entry(flag_bits).or_insert(0) += total;
            }
        }
    });
    assert!(!distribution.is_empty());
    assert_eq!(distribution.values().sum::<usize>() + errors, files.len());
    println!("first compute hash per flag set: {compute_examples:x?}");
    println!(
        "translated catalog flags ({} inputs, {errors} translation errors): {distribution:x?}",
        files.len()
    );
}
