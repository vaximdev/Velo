use std::cell::RefCell;
use std::fs;
use std::process;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

use super::*;

const PSO: &str = "0123456789abcdef0123456789abcdef";
const A: WindowsIdentity = WindowsIdentity {
    adapter: [0xA1; 32],
    driver: 10,
    pix: false,
};
const BLOB_A: &[u8] = b"driver blob made by A";
const BLOB_B: &[u8] = b"driver blob made by B";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        // The clock alone is not enough: tests that start on other threads
        // in the same tick got one folder, and the first to end deleted it
        // under the others (a blob read back as compiled). The count makes
        // each name this process's own.
        static MADE: AtomicU64 = AtomicU64::new(0);
        let sequence = MADE.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let file_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!(
                "velo-pso-test-{}-{nonce}-{sequence}",
                process::id()
            ));
        fs::create_dir_all(&file_path).unwrap();
        Self(file_path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Tests run on many threads, and each `Scratch` has to be its own: two
/// tests that start in the same clock tick must not share (and then delete)
/// one folder.
#[test]
fn scratch_folders_made_at_once_on_many_threads_are_all_different() {
    const THREADS: usize = 16;
    for _ in 0..50 {
        let begin = std::sync::Barrier::new(THREADS);
        let paths: Vec<PathBuf> = thread::scope(|s| {
            let created: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        begin.wait();
                        let scratch = Scratch::new();
                        let file_path = scratch.0.clone();
                        std::mem::forget(scratch);
                        file_path
                    })
                })
                .collect();
            created
                .into_iter()
                .map(|this_created| this_created.join().unwrap())
                .collect()
        });
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        for file_path in &unique {
            let _ = fs::remove_dir_all(file_path);
        }
        assert_eq!(
            unique.len(),
            paths.len(),
            "two scratch folders got one name"
        );
    }
}

#[test]
fn idle_hydration_only_calls_the_driver_for_a_valid_in_budget_disk_blob() {
    for (use_packfile, loose) in [(false, true), (true, true), (true, false)] {
        let scratch = Scratch::new();
        let store =
            Store::new_with_packfile(&scratch.0, Scope::NativeWindows(Some(A)), use_packfile);
        let folder = store.entries.as_ref().unwrap();
        let load = |limit: &mut usize, idle: fn() -> bool, accept| {
            cached_only(limit, idle, || {
                pipeline_in(
                    Some(&store),
                    PSO,
                    "graphics",
                    |payload| {
                        assert_eq!(payload, Some(BLOB_A));
                        if accept {
                            Ok(())
                        } else {
                            Err(E_INVALIDARG.into())
                        }
                    },
                    |_| panic!("idle work must not compile a blob"),
                )
            })
        };
        let mut limit = BLOB_A.len() * 2;
        assert_eq!(load(&mut limit, || true, true).unwrap_err().code(), E_ABORT);
        if let Some(pack) = &store.pack
            && !loose
        {
            assert!(keep(&store, PSO, BLOB_A, false));
            pack.flush_blocking();
        } else {
            write_indexed(folder, None, PSO, BLOB_A, false);
        }
        let mut too_small = BLOB_A.len() - 1;
        assert_eq!(
            load(&mut too_small, || true, true).unwrap_err().code(),
            E_ABORT
        );
        assert_eq!(too_small, BLOB_A.len() - 1);
        assert_eq!(
            load(&mut limit, || false, true).unwrap_err().code(),
            E_ABORT
        );
        assert_eq!(limit, BLOB_A.len() * 2);
        assert_eq!(
            load(&mut limit, || true, false).unwrap_err().code(),
            E_ABORT
        );
        assert_eq!(limit, BLOB_A.len());
        assert!(load(&mut limit, || true, true).is_ok());
        assert_eq!(limit, 0);
        assert_eq!(load(&mut limit, || true, true).unwrap_err().code(), E_ABORT);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call<T> {
    Accepted(T),
    Rejected(T),
    Compiled,
}

#[derive(Default)]
struct Driver(RefCell<Vec<Call<Vec<u8>>>>);

impl Driver {
    fn request(&self, store: &Store, raw_bytes: &[u8], warmup: bool) -> bool {
        let (result, warmed) = unless_on_disk(warmup, || {
            pipeline_in(
                Some(store),
                PSO,
                "graphics",
                |cached| {
                    let mut calls = self.0.borrow_mut();
                    match cached {
                        Some(cached) if cached == raw_bytes => {
                            calls.push(Call::Accepted(cached.to_vec()))
                        }
                        Some(cached) => {
                            calls.push(Call::Rejected(cached.to_vec()));
                            return Err(E_INVALIDARG.into());
                        }
                        None => calls.push(Call::Compiled),
                    }
                    Ok(Arc::<[u8]>::from(raw_bytes))
                },
                |pipeline_state| Ok(pipeline_state.clone()),
            )
        });
        let skipped = warmed.passed;
        if skipped {
            assert_eq!(result.unwrap_err().code(), E_ABORT);
        } else {
            assert_eq!(&*result.unwrap(), raw_bytes);
        }
        skipped
    }

    fn assert_calls(&self, expected: &[Call<&[u8]>]) {
        let calls = self.0.take();
        let actual: Vec<_> = calls
            .iter()
            .map(|call| match call {
                Call::Accepted(blob) => Call::Accepted(blob.as_slice()),
                Call::Rejected(blob) => Call::Rejected(blob.as_slice()),
                Call::Compiled => Call::Compiled,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

fn disk(root: &Path, identity: WindowsIdentity) -> Store {
    Store::new(root, Scope::NativeWindows(Some(identity)))
}

fn entry(store: &Store) -> PathBuf {
    path_of(store.entries.as_deref().unwrap(), PSO)
}

fn await_persistence(store: &Store, blob: &[u8]) {
    let file_path = entry(store);
    let raw_bytes = [header(blob).as_slice(), blob].concat();
    let began = Instant::now();
    loop {
        if fs::read(&file_path).is_ok_and(|actual| actual == raw_bytes) {
            break;
        }
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "entry did not reach disk: {file_path:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn warm_once(store: &Store, blob: &'static [u8]) -> Warmed {
    let (created, warmed) = unless_on_disk(true, || {
        pipeline_in(
            Some(store),
            PSO,
            "graphics",
            |_| Ok(Arc::<[u8]>::from(blob)),
            |pipeline_state| Ok(pipeline_state.clone()),
        )
    });
    assert_eq!(&*created.unwrap(), blob);
    warmed
}

fn warm_with(
    store: Option<&Store>,
    cached_blob: impl FnOnce(&Arc<[u8]>) -> windows::core::Result<Arc<[u8]>>,
) -> Warmed {
    warm_kind(store, "graphics", cached_blob)
}

fn warm_kind(
    store: Option<&Store>,
    category: &str,
    cached_blob: impl FnOnce(&Arc<[u8]>) -> windows::core::Result<Arc<[u8]>>,
) -> Warmed {
    let (created, warmed) = unless_on_disk(true, || {
        pipeline_in(
            store,
            PSO,
            category,
            |_| Ok(Arc::<[u8]>::from(BLOB_A)),
            cached_blob,
        )
    });
    assert_eq!(&*created.unwrap(), BLOB_A);
    warmed
}

#[test]
fn a_warmup_whose_blob_was_empty_failed_or_had_no_store_is_reported_unkept() {
    let scratch = Scratch::new();
    let store = Store::new_with_packfile(&scratch.0, Scope::NativeWindows(Some(A)), true);
    let unkept = Warmed {
        passed: false,
        kept: 0,
        refused: 1,
    };

    assert_eq!(warm_with(Some(&store), |_| Ok(Arc::from(&[][..]))), unkept);
    assert!(!store.on_disk(PSO));
    let failed = windows::core::Error::from(windows::Win32::Foundation::E_FAIL);
    assert_eq!(warm_with(Some(&store), |_| Err(failed)), unkept);
    assert!(!store.on_disk(PSO));
    assert_eq!(
        warm_with(None, |pipeline_state| Ok(pipeline_state.clone())),
        unkept
    );

    assert_eq!(
        warm_with(Some(&store), |pipeline_state| Ok(pipeline_state.clone())),
        Warmed {
            passed: false,
            kept: 1,
            refused: 0
        }
    );
    assert!(store.on_disk(PSO));
}

#[test]
fn a_blob_the_memory_cache_cannot_hold_is_reported_unkept() {
    let mut store = Store::new(Path::new("unused"), Scope::NativeWindows(None));
    store.memory_cap = BLOB_A.len() - 1;
    assert_eq!(
        warm_with(Some(&store), |pipeline_state| Ok(pipeline_state.clone())),
        Warmed {
            passed: false,
            kept: 0,
            refused: 1
        }
    );
    assert!(!store.on_disk(PSO));

    store.memory_cap = BLOB_A.len();
    assert_eq!(
        warm_with(Some(&store), |pipeline_state| Ok(pipeline_state.clone())),
        Warmed {
            passed: false,
            kept: 1,
            refused: 0
        }
    );
    assert!(store.on_disk(PSO));
}

#[test]
fn a_compute_warmup_created_from_its_stored_blob_counts_as_kept() {
    let scratch = Scratch::new();
    let store = Store::new_with_packfile(&scratch.0, Scope::NativeWindows(Some(A)), true);
    let retained = Warmed {
        passed: false,
        kept: 1,
        refused: 0,
    };
    assert_eq!(
        warm_kind(Some(&store), "compute", |pipeline_state| Ok(
            pipeline_state.clone()
        )),
        retained
    );
    let unused = windows::core::Error::from(windows::Win32::Foundation::E_FAIL);
    assert_eq!(
        warm_kind(Some(&store), "compute", |_| Err(unused)),
        retained
    );
}

#[test]
fn a_packfile_persists_only_while_writable_and_its_writer_has_not_failed() {
    assert!(pack_persists(false, false));
    assert!(!pack_persists(true, false));
    assert!(!pack_persists(false, true));
    assert!(!pack_persists(true, true));
}

#[test]
fn only_a_store_that_can_write_its_packfile_persists_blobs() {
    let scratch = Scratch::new();
    let holder = Store::new_with_packfile(&scratch.0, Scope::NativeWindows(Some(A)), true);
    let reader = Store::new_with_packfile(&scratch.0, Scope::NativeWindows(Some(A)), true);
    assert!(holder.persists());
    assert!(!reader.persists());
    assert!(Store::new(Path::new("unused"), Scope::NativeWindows(None)).persists());
}

#[test]
fn a_blob_the_packfile_refuses_is_reported_so_its_warmup_pipeline_is_not_released() {
    let scratch = Scratch::new();
    let holder = Store::new_with_packfile(&scratch.0, Scope::NativeWindows(Some(A)), true);
    let reader = Store::new_with_packfile(&scratch.0, Scope::NativeWindows(Some(A)), true);
    assert!(!holder.pack.as_ref().unwrap().read_only());
    assert!(reader.pack.as_ref().unwrap().read_only());

    assert_eq!(
        warm_once(&reader, BLOB_A),
        Warmed {
            passed: false,
            kept: 0,
            refused: 1
        }
    );
    assert!(!reader.on_disk(PSO));
    assert_eq!(
        warm_once(&holder, BLOB_A),
        Warmed {
            passed: false,
            kept: 1,
            refused: 0
        }
    );
    assert!(holder.on_disk(PSO));
}

#[test]
fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips() {
    use super::super::make::Pending;

    let scratch = Scratch::new();
    let driver = Driver::default();
    let first_run = disk(&scratch.0, A);
    assert!(!driver.request(&first_run, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&first_run, BLOB_A);
    drop(first_run);

    let store = disk(&scratch.0, A);
    let default = Pending::new(Vec::new(), None);
    assert!(driver.request(&store, BLOB_A, default.needs_blob_only(false)));
    driver.assert_calls(&[]);
    assert!(default.release_if_unasked(false));

    let resident = Pending::new(Vec::new(), None);
    assert!(!driver.request(&store, BLOB_A, resident.needs_blob_only(true)));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert!(!resident.release_if_unasked(true));
}

fn a_b_a(identity_b: WindowsIdentity) {
    let scratch = Scratch::new();
    let driver = Driver::default();

    let disk_result = disk(&scratch.0, A);
    assert!(
        !driver.request(&disk_result, BLOB_A, true),
        "A's initial warmup must miss"
    );
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&disk_result, BLOB_A);
    drop(disk_result);

    let result = disk(&scratch.0, identity_b);
    assert!(
        !result.on_disk(PSO),
        "A's on-disk blob must not be a warmup hit for B"
    );
    assert!(!driver.request(&result, BLOB_B, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&result, BLOB_B);
    drop(result);

    // Reopen with empty in-memory queues. Both entries must survive on disk.
    let disk_result = disk(&scratch.0, A);
    let result = disk(&scratch.0, identity_b);
    for (store, blob) in [(&disk_result, BLOB_A), (&result, BLOB_B)] {
        assert!(
            driver.request(store, blob, true),
            "warmup must find this configuration's file"
        );
        driver.assert_calls(&[]);
        assert!(!driver.request(store, blob, false));
        driver.assert_calls(&[Call::Accepted(blob)]);
    }
}

#[test]
fn adapter_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        adapter: [0xB2; 32],
        ..A
    });
}

#[test]
fn driver_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { driver: 20, ..A });
}

#[test]
fn pix_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { pix: true, ..A });
}

#[test]
fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let legacy_blobs = [
        ("blobs", b"legacy default blob".as_slice()),
        ("blobs-pix", b"legacy PIX blob".as_slice()),
    ];
    for (folder, blob) in legacy_blobs {
        write(&scratch.0.join(folder), PSO, blob, false);
    }

    let memory = Store::new(&scratch.0, Scope::NativeWindows(None));
    assert!(memory.entries.is_none());
    assert!(!driver.request(&memory, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(driver.request(&memory, BLOB_A, true));
    assert!(!driver.request(&memory, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(memory);

    let next_process = Store::new(&scratch.0, Scope::NativeWindows(None));
    assert!(!next_process.on_disk(PSO));
    assert_eq!(
        fs::read_dir(&scratch.0).unwrap().count(),
        legacy_blobs.len()
    );
    assert!(!driver.request(&next_process, BLOB_B, false));
    driver.assert_calls(&[Call::Compiled]);

    for pix in [false, true] {
        let store = disk(&scratch.0, WindowsIdentity { pix, ..A });
        assert!(!driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, BLOB_A);
    }
    for (folder, blob) in legacy_blobs {
        assert_eq!(
            fs::read(path_of(&scratch.0.join(folder), PSO)).unwrap(),
            [header(blob).as_slice(), blob].concat()
        );
    }
}

#[test]
fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let identity_b = WindowsIdentity { driver: 20, ..A };
    for (identity, blob) in [(A, BLOB_A), (identity_b, BLOB_B)] {
        let store = disk(&scratch.0, identity);
        driver.request(&store, blob, false);
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, blob);
    }

    let disk_result = disk(&scratch.0, A);
    let file_path = entry(&disk_result);
    let mut broken = fs::read(&file_path).unwrap();
    broken[HEADER] ^= 1;
    fs::write(&file_path, broken).unwrap();
    assert!(
        disk_result.on_disk(PSO),
        "prewarm stat still sees a file of the expected size"
    );
    driver.request(&disk_result, BLOB_A, false);
    driver.assert_calls(&[Call::Compiled]); // The failed checksum stopped the driver call.
    await_persistence(&disk_result, BLOB_A);
    drop(disk_result);

    let disk_result = disk(&scratch.0, A);
    driver.request(&disk_result, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    let incompatible = b"intact blob the test driver will reject";
    write(
        disk_result.entries.as_deref().unwrap(),
        PSO,
        incompatible,
        true,
    );
    driver.request(&disk_result, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&disk_result, BLOB_A);
    drop(disk_result);

    let disk_result = disk(&scratch.0, A);
    let result = disk(&scratch.0, identity_b);
    driver.request(&disk_result, BLOB_A, false);
    driver.request(&result, BLOB_B, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_B)]);
}

#[test]
fn wine_preserves_existing_blob_paths_and_reads() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let build = "0123456789abcdef";
    for (pix, vkd3d, folder) in [
        (false, None, "blobs"),
        (false, Some(build), "blobs-0123456789abcdef"),
        (true, Some(build), "blobs-pix"),
    ] {
        let legacy = scratch.0.join(folder);
        write(&legacy, PSO, BLOB_A, false);
        let store = Store::new(&scratch.0, Scope::Wine { pix, vkd3d });
        assert_eq!(store.entries.as_deref(), Some(legacy.as_path()));
        assert!(driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[]);
        driver.request(&store, BLOB_A, false);
        driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    }
}

#[test]
fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
    assert!(blobs_switch(None));
    assert!(blobs_switch(Some("1")));
    assert!(blobs_switch(Some("")));
    assert!(!blobs_switch(Some("0")));
    assert!(!blobs_switch(Some(" 0 ")));
    assert!(!blobs_switch(Some("OFF")));
}

/// The only user of [`in_play`] among the tests, so no other test writes
/// these counters.
#[test]
fn in_play_splits_creations_from_their_blob_and_compiled() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let driver = Driver::default();
    let (before_from_blob, before_compiled) = in_play_counts();

    // No entry yet: compiled without one, its blob kept for the next.
    in_play(|| driver.request(&store, BLOB_A, false));
    // The kept blob: created from it.
    in_play(|| driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);

    let (from_blob, compiled) = in_play_counts();
    assert_eq!(compiled.n, before_compiled.n + 1);
    assert_eq!(from_blob.n, before_from_blob.n + 1);
    assert!(compiled.total_ms >= before_compiled.total_ms);
    assert!(from_blob.total_ms >= before_from_blob.total_ms);

    // Outside `in_play` a creation is not counted.
    driver.request(&store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert_eq!(in_play_counts(), (from_blob, compiled));
}

#[test]
fn only_a_from_blob_creation_over_100_ms_is_slow() {
    assert!(!slow_from_blob(Duration::ZERO));
    assert!(!slow_from_blob(Duration::from_millis(5)));
    assert!(!slow_from_blob(Duration::from_millis(100)));
    assert!(slow_from_blob(Duration::from_micros(100_001)));
    assert!(slow_from_blob(Duration::from_millis(1756)));
}
