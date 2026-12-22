use super::super::blobs;
use super::super::{
    Bytecode, ComputeHead, GraphicsHead, PIPELINE_IIDS, create_compute, create_graphics, pipeline,
    release,
};
use super::*;
use crate::object::S_OK;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process;
use std::ptr;
use std::sync::Barrier;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

const CONTAINER_COUNT: usize = 128;
const CONTAINER_SIZE: usize = 256 * 1024;

pub(super) struct TestDir(pub(super) PathBuf);

impl TestDir {
    pub(super) fn new() -> Self {
        // The clock alone is not enough: two tests that start on other
        // threads in the same tick got one folder and wrote the same files.
        // The count makes each name this process's own.
        static MADE: AtomicU64 = AtomicU64::new(0);
        let sequence = MADE.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let file_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!(
                "shader-catalog-test-{}-{nonce}-{sequence}",
                process::id()
            ));
        fs::create_dir_all(&file_path).unwrap();
        Self(file_path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        for file in [FILE, SHADERS_FILE, QUADS_FILE, DRAWN_FILE] {
            let _ = fs::remove_file(self.0.join(file));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

/// Two tests here make a `TestDir` and run on threads of their own: each
/// has to get its own folder, also when both start in the same clock tick.
#[test]
fn test_dirs_made_at_once_on_many_threads_are_all_different() {
    const THREADS: usize = 16;
    for _ in 0..50 {
        let begin = Barrier::new(THREADS);
        let paths: Vec<PathBuf> = thread::scope(|s| {
            let created: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        begin.wait();
                        let folder = TestDir::new();
                        let file_path = folder.0.clone();
                        std::mem::forget(folder);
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
        assert_eq!(unique.len(), paths.len(), "two test folders got one name");
    }
}

fn bytecode(container: &[u8]) -> Bytecode {
    Bytecode {
        code: container.as_ptr(),
        size: container.len(),
    }
}

fn register_compute(container: &[u8]) -> Arc<Shader> {
    let descriptor = ComputeHead {
        root: ptr::null(),
        stage: bytecode(container),
    };
    let mut output = ptr::null();
    assert_eq!(
        create_compute(ptr::null(), &descriptor, &PIPELINE_IIDS[0], &mut output),
        S_OK
    );
    assert!(!output.is_null());
    let shader = Arc::clone(&pipeline(output).shaders[0]);
    assert_eq!(release(output), 0);
    assert!(
        shader.container.as_slice() == container,
        "registered bytes differ from input"
    );
    shader
}

fn register_graphics(vertex: &[u8], pixel: &[u8]) -> Vec<Arc<Shader>> {
    let descriptor = GraphicsHead {
        root: ptr::null(),
        stages: [vertex, pixel, &[], &[], &[]].map(bytecode),
    };
    let mut output = ptr::null();
    assert_eq!(
        create_graphics(ptr::null(), &descriptor, &PIPELINE_IIDS[0], &mut output),
        S_OK
    );
    assert!(!output.is_null());
    let shaders = pipeline(output).shaders.clone();
    assert_eq!(release(output), 0);
    shaders
}

fn register_batch() -> Vec<Arc<Shader>> {
    let mut container = vec![0; CONTAINER_SIZE];
    (0..CONTAINER_COUNT)
        .map(|index| {
            container[..4].copy_from_slice(&(index as u32).to_le_bytes());
            register_compute(&container)
        })
        .collect()
}

#[test]
fn catalog_shares_registered_shader_payloads() {
    crate::cardmem::isolated_gpu_test(
        concat!(
            module_path!(),
            "::catalog_shares_registered_shader_payloads"
        ),
        None,
        check_registered_shader_payloads,
    );
}

fn check_registered_shader_payloads() {
    // Keep registration on the real pipeline path without sending the
    // synthetic containers to the background translator.
    #[cfg(windows)]
    unsafe {
        std::env::set_var("VELO_PIPELINE_DEMAND_ONLY", "1");
    }
    let folder = TestDir::new();
    blobs::use_pipeline_cache(folder.0.clone());
    let alive = register_batch();
    let copied_bytes = {
        let queue = NOTED.lock().unwrap();
        let waiting = &queue.as_ref().unwrap().fresh_shaders;
        assert_eq!(waiting.len(), CONTAINER_COUNT);
        waiting
            .iter()
            .zip(&alive)
            .filter(|(queued, holder)| !Arc::ptr_eq(queued, holder))
            .map(|(queued, _)| queued.container.len())
            .sum::<usize>()
    };
    println!("pending shader payload: {copied_bytes} extra bytes for {CONTAINER_COUNT} containers");
    assert_eq!(
        copied_bytes, 0,
        "pending queue must share the registered shader payload"
    );

    let capacity = buffered_writer(io::sink()).capacity();
    assert!(capacity <= 1024 * 1024);
    assert_eq!(save().unwrap().unwrap(), (CONTAINER_COUNT, CONTAINER_COUNT));
    let shaders_path = folder.0.join(SHADERS_FILE);
    let recipes_path = folder.0.join(FILE);
    let mut disk = None;
    {
        let shaders = fs::read(&shaders_path).unwrap();
        let recipes = fs::read(&recipes_path).unwrap();
        let mut saved = 0;
        let entire = visit_shaders(&shaders, |digest, initial| {
            let holder = &alive[saved];
            assert_eq!(&digest.to_hex()[..16], holder.hash);
            assert!(
                initial == holder.container.as_slice(),
                "stored container {saved} differs from input"
            );
            saved += 1;
        });
        assert_eq!(entire, shaders.len() as u64);
        assert_eq!(saved, CONTAINER_COUNT);
        let (listed, entire) = parse(&recipes);
        assert_eq!(entire, recipes.len() as u64);
        assert_eq!(listed.len(), CONTAINER_COUNT);
        for (recipe, holder) in listed.iter().zip(&alive) {
            assert_eq!(
                recipe.shaders.as_slice(),
                &[("compute", holder.hash.clone())]
            );
        }
        let payload = CONTAINER_COUNT * CONTAINER_SIZE;
        let metadata = shaders.len() - payload + recipes.len();
        println!(
            "cold catalog: {saved} containers and {} recipes, {payload} payload bytes, \
             {metadata} on-disk metadata bytes, {capacity} bytes of writer buffer",
            listed.len()
        );

        // Simulate the next process, whose noted keys and disk index are empty.
        *NOTED.lock().unwrap() = None;
        let _ = register_batch();
        let (added, total) = save_to(&folder.0, &mut disk, &NOTED, |_, _, _| {
            panic!("warm save opened the shader store for appending")
        })
        .unwrap()
        .unwrap();
        assert_eq!((added, total), (0, CONTAINER_COUNT));
        assert!(
            fs::read(&shaders_path).unwrap() == shaders,
            "warm save changed the shader store"
        );
        assert!(
            fs::read(&recipes_path).unwrap() == recipes,
            "warm save changed the recipe store"
        );
        println!("warm catalog: 0 new containers, {added} new recipes, both files byte-identical");
    }

    let barrier = Barrier::new(2);
    let [first, second] = thread::scope(|scope| {
        let create = |pixel: &[u8]| {
            barrier.wait();
            register_graphics(b"shader catalog shared vertex", pixel)
        };
        let first = scope.spawn(move || create(b"shader catalog first pixel"));
        let second = scope.spawn(move || create(b"shader catalog second pixel"));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert!(Arc::ptr_eq(&first[0], &second[0]));
    assert_ne!(first[1].hash, second[1].hash);
    assert_eq!(
        save_to(&folder.0, &mut disk, &NOTED, append_shaders)
            .unwrap()
            .unwrap(),
        (2, CONTAINER_COUNT + 2)
    );
    let shaders = fs::read(shaders_path).unwrap();
    let mut counts = HashMap::new();
    let entire = visit_shaders(&shaders, |digest, _| {
        *counts.entry(digest.to_hex()[..16].to_owned()).or_insert(0) += 1
    });
    assert_eq!(entire, shaders.len() as u64);
    assert_eq!(counts.len(), CONTAINER_COUNT + 3);
    assert!(counts.values().all(|count| *count == 1));
    for shader in [&first[0], &first[1], &second[1]] {
        assert_eq!(counts.get(&shader.hash), Some(&1));
    }
    let (listed, _) = parse(&fs::read(recipes_path).unwrap());
    for shaders in [&first, &second] {
        let stages: Vec<_> = shaders
            .iter()
            .map(|shader| (shader.stage, shader.hash.clone()))
            .collect();
        assert_eq!(
            listed
                .iter()
                .filter(|recipe| recipe.shaders == stages)
                .count(),
            1
        );
    }
    println!("concurrent registration: two recipes, one stored record for their shared container");
}

#[test]
fn seed_keys_join_the_cache_lists_without_duplicates_unless_switched_off() {
    let first = "0123456789abcdef0123456789abcdef";
    let second = "fe82fb68eae0270d80818df967132d79";
    let c = "ffffffffffffffffffffffffffffffff";
    let local: HashSet<String> = [first, second].map(str::to_owned).into();
    let random_seed = format!("{second}\n{c}\n");
    let enabled = with_seed(local.clone(), &random_seed, true);
    assert_eq!(enabled, [first, second, c].map(str::to_owned).into());
    assert_eq!(with_seed(local.clone(), &random_seed, false), local);
    assert_eq!(with_seed(HashSet::new(), "", true), HashSet::new());
}

#[test]
fn seeding_is_on_unless_set_to_zero_false_or_off() {
    for enabled in [None, Some("1"), Some("on"), Some("true"), Some("")] {
        assert!(parse_seeding(enabled), "{enabled:?}");
    }
    for off in [Some("0"), Some(" false "), Some("OFF")] {
        assert!(!parse_seeding(off), "{off:?}");
    }
}
