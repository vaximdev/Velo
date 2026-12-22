use std::collections::HashMap;
use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result};

use crate::Converter;
use crate::packfile::{PackfileOptions, PackfileStore, packfile_cache_enabled};

const SHADERS_PACK_NAME: &str = "shaders";
const SHADERS_SCOPE_DOMAIN: &[u8] = b"velo-pipeline-shaders-pack-v1";

fn shaders_scope_digest() -> [u8; 32] {
    *blake3::hash(SHADERS_SCOPE_DOMAIN).as_bytes()
}

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(converter.id().as_bytes());
        hasher.update(&[0]);
        hasher.update(&converter.version().to_le_bytes());
        hasher.update(input);
        CacheKey(hasher.finalize())
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

/// Content-addressed store under the user's cache directory.
///
/// When `VELO_PACKFILE_CACHE` is enabled (the default), byte-oriented lookups
/// and writes use the append-only `shaders.data` + `shaders.index` packfile
/// store with seamless fallback reads from legacy per-file `xx/rest` entries.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
    packfile: Option<Arc<PackfileStore>>,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with_packfile(root, packfile_cache_enabled())
    }

    /// Opens (creating) a cache at `root` with an explicit packfile toggle.
    pub fn open_with_packfile(root: impl Into<PathBuf>, use_packfile: bool) -> Result<Self> {
        let root = root.into();
        velo_core::ensure_outside_repo(&root)?;
        Self::open_unchecked(root, use_packfile)
    }

    /// Opens (creating) a packfile-backed cache at `root` with custom [`PackfileOptions`].
    pub fn open_with_packfile_options(
        root: impl Into<PathBuf>,
        options: PackfileOptions,
    ) -> Result<Self> {
        let root = root.into();
        velo_core::ensure_outside_repo(&root)?;
        fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        let store = PackfileStore::open_with_options(
            &root,
            SHADERS_PACK_NAME,
            shaders_scope_digest(),
            options,
        )?;
        Ok(Cache {
            root,
            packfile: Some(Arc::new(store)),
        })
    }

    fn open_unchecked(root: PathBuf, use_packfile: bool) -> Result<Self> {
        fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        let packfile = if use_packfile {
            match PackfileStore::open(&root, SHADERS_PACK_NAME, shaders_scope_digest()) {
                Ok(store) => Some(Arc::new(store)),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        root = %root.display(),
                        "shader cache: packfile store failed to open, falling back to per-file layout"
                    );
                    None
                }
            }
        } else {
            None
        };
        Ok(Cache { root, packfile })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn packfile_enabled(&self) -> bool {
        self.packfile.is_some()
    }

    pub fn packfile(&self) -> Option<&Arc<PackfileStore>> {
        self.packfile.as_ref()
    }

    pub fn path_for(&self, lookup_key: &CacheKey) -> PathBuf {
        let hex = lookup_key.to_hex();
        self.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Returns true if `key` exists in either the packfile store or legacy per-file layout.
    pub fn contains(&self, lookup_key: &CacheKey) -> bool {
        if let Some(pack) = &self.packfile
            && pack.contains(lookup_key.as_bytes())
        {
            return true;
        }
        self.path_for(lookup_key).is_file()
    }

    /// Reads cached bytes for `key` from the packfile store, falling back seamlessly
    /// to any legacy `xx/rest` file on disk.
    pub fn get_bytes(&self, lookup_key: &CacheKey) -> Option<Vec<u8>> {
        if let Some(pack) = &self.packfile
            && let Some(raw_bytes) = pack.get(lookup_key.as_bytes())
        {
            return Some(raw_bytes);
        }
        fs::read(self.path_for(lookup_key)).ok()
    }

    fn get_stored(&self, lookup_key: &CacheKey) -> Option<Vec<u8>> {
        match &self.packfile {
            Some(pack) => pack.get(lookup_key.as_bytes()),
            None => fs::read(self.path_for(lookup_key)).ok(),
        }
    }

    fn get_promoting(&self, key: &CacheKey) -> Option<Vec<u8>> {
        let Some(pack) = &self.packfile else {
            return fs::read(self.path_for(key)).ok();
        };
        if let Some(raw_bytes) = pack.get(key.as_bytes()) {
            return Some(raw_bytes);
        }
        let raw_bytes = fs::read(self.path_for(key)).ok()?;
        if let Err(error) = pack.put(*key.as_bytes(), raw_bytes.clone()) {
            tracing::debug!(%error, key = %key.to_hex(), "cache: legacy entry not copied into the packfile");
        }
        Some(raw_bytes)
    }

    /// Returns the cached output bytes for `input`, converting and storing in
    /// `shaders.data` + `shaders.index` (when `VELO_PACKFILE_CACHE` is enabled)
    /// or legacy per-file layout (when disabled).
    pub fn get_or_convert_bytes(&self, converter: &dyn Converter, input: &[u8]) -> Result<Vec<u8>> {
        let looking = velo_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        if let Some(raw_bytes) = self.get_stored(&key) {
            drop(looking);
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(raw_bytes);
        }
        drop(looking);

        let file_path = self.path_for(&key);
        let flight = Flight::new(&file_path);
        let _guard = flight
            .lock()
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        if let Some(raw_bytes) = self.get_promoting(&key) {
            return Ok(raw_bytes);
        }

        let output = converter
            .convert(input)
            .with_context(|| format!("converter {} v{}", converter.id(), converter.version()))?;
        let _zone = velo_tracy::zone!("cache: write");
        let stored = match &self.packfile {
            Some(pack) => pack.put(*key.as_bytes(), output.clone()),
            None => write_legacy_file(&file_path, &output),
        };
        if let Err(error) = stored {
            tracing::warn!(%error, converter = converter.id(), key = %key.to_hex(), "cache: converted output not persisted");
        }
        Ok(output)
    }

    /// Removes `key` from both the packfile store (via tombstone) and legacy layout.
    pub fn remove(&self, lookup_key: &CacheKey) {
        let file_path = self.path_for(lookup_key);
        let flight = Flight::new(&file_path);
        let _guard = flight
            .lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let _ = fs::remove_file(&file_path);
        if let Some(pack) = &self.packfile {
            pack.delete(*lookup_key.as_bytes());
        }
    }

    /// Flushes any queued packfile writes to disk.
    pub fn flush(&self) -> Result<()> {
        if let Some(pack) = &self.packfile {
            pack.flush()?;
        }
        Ok(())
    }

    /// Flushes any queued packfile writes to disk, waiting at most `timeout`.
    /// Returns `Ok(true)` if all queued writes were persisted, or `Ok(false)` on timeout.
    pub fn flush_timeout(&self, timeout: std::time::Duration) -> Result<bool> {
        if let Some(pack) = &self.packfile {
            return pack.flush_timeout(timeout);
        }
        Ok(true)
    }

    /// Returns the cached output path for `input`, converting it first if needed.
    ///
    /// Legacy path-returning API retained for callers that read the file path directly;
    /// prefers the packfile when `get_or_convert_bytes` is used.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        let looking = velo_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        let file_path = self.path_for(&key);
        let located = file_path.is_file();
        drop(looking);
        if located {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(file_path);
        }
        // Skip the registry on hits; coalesce only concurrent misses for this path.
        let flight = Flight::new(&file_path);
        let _guard = flight
            .lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if file_path.is_file() {
            return Ok(file_path.clone());
        }
        let output = if let Some(raw_bytes) = self
            .packfile
            .as_ref()
            .and_then(|this_packfile| this_packfile.get(key.as_bytes()))
        {
            raw_bytes
        } else {
            let converted = converter.convert(input).with_context(|| {
                format!("converter {} v{}", converter.id(), converter.version())
            })?;
            if let Some(pack) = &self.packfile {
                let _ = pack.put(*key.as_bytes(), converted.clone());
            }
            converted
        };
        let _zone = velo_tracy::zone!("cache: write");
        write_legacy_file(&file_path, &output)?;
        Ok(file_path.clone())
    }
}

fn write_legacy_file(file_path: &Path, output: &[u8]) -> Result<()> {
    let folder = file_path.parent().expect("hashed path has a parent");
    fs::create_dir_all(folder)?;
    // Write-then-rename so readers never see partial output.
    let scratch = tempfile_in(folder);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&scratch)?;
    let stored = file.write_all(output);
    drop(file);
    let published = stored.and_then(|()| fs::rename(&scratch, file_path));
    if published.is_err() {
        let _ = fs::remove_file(&scratch);
    }
    published?;
    Ok(())
}

type FlightMap = HashMap<PathBuf, Arc<Mutex<()>>>;

fn flights() -> &'static Mutex<FlightMap> {
    static FLIGHTS: OnceLock<Mutex<FlightMap>> = OnceLock::new();
    FLIGHTS.get_or_init(Mutex::default)
}

struct Flight<'a> {
    path: &'a Path,
    lock: Option<Arc<Mutex<()>>>,
}

impl<'a> Flight<'a> {
    fn new(file_path: &'a Path) -> Self {
        let mut active = flights().lock().unwrap_or_else(|error| error.into_inner());
        let lock = match active.get(file_path) {
            Some(lock) => Arc::clone(lock),
            None => Arc::clone(active.entry(file_path.to_path_buf()).or_default()),
        };
        Self {
            path: file_path,
            lock: Some(lock),
        }
    }

    fn lock(&self) -> &Mutex<()> {
        self.lock.as_deref().expect("live flight")
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut active = flights().lock().unwrap_or_else(|error| error.into_inner());
        // Release our Arc under the registry lock, otherwise two departing callers
        // could both see a remaining caller and neither remove the entry.
        drop(self.lock.take());
        if active
            .get(self.path)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            active.remove(self.path);
        }
    }
}

fn tempfile_in(folder: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let add = COUNTER.fetch_add(1, Ordering::Relaxed);
    folder.join(format!(".tmp-{}-{add}", process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, Condvar};
    use std::time::Duration;

    struct TestDir(Cache);

    impl TestDir {
        fn new() -> Self {
            Self::with_packfile(false)
        }

        fn with_packfile(use_packfile: bool) -> Self {
            let root = tempfile_in(&env::temp_dir());
            fs::create_dir(&root).unwrap();
            Self(Cache::open_unchecked(root, use_packfile).unwrap())
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.root);
        }
    }

    struct TestConverter<F>(F);

    impl<F: Fn(&[u8]) -> Result<Vec<u8>> + Send + Sync> Converter for TestConverter<F> {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
            (self.0)(input)
        }
    }

    #[test]
    fn one_cold_conversion_for_concurrent_requests() {
        const WORKERS: usize = 16;
        let folder = TestDir::new();
        let cache = &folder.0;
        let begin = Barrier::new(WORKERS);
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            Ok(input.iter().rev().copied().collect())
        });
        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                let (begin, converter) = (&begin, &converter);
                scope.spawn(move || {
                    begin.wait();
                    let file_path = cache.get_or_convert(converter, b"test").unwrap();
                    assert_eq!(fs::read(file_path).unwrap(), b"tset");
                });
            }
        });
        let warm = cache.get_or_convert(&converter, b"test").unwrap();
        assert_eq!(fs::read(&warm).unwrap(), b"tset");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!flights().lock().unwrap().contains_key(&warm));
    }

    #[test]
    fn different_keys_can_convert_in_parallel() {
        let folder = TestDir::new();
        let cache = &folder.0;
        let entered = (Mutex::new(0usize), Condvar::new());
        let converter = TestConverter(|input: &[u8]| {
            let (total, prepared) = &entered;
            let mut total = total.lock().unwrap();
            *total += 1;
            prepared.notify_all();
            let (_count, deadline) = prepared
                .wait_timeout_while(total, Duration::from_secs(3), |n| *n < 2)
                .unwrap();
            assert!(!deadline.timed_out(), "independent keys were serialized");
            Ok(input.to_vec())
        });
        std::thread::scope(|scope| {
            for input in [b"one", b"two"] {
                let converter = &converter;
                scope.spawn(move || {
                    let file_path = cache.get_or_convert(converter, input).unwrap();
                    assert_eq!(fs::read(file_path).unwrap(), input);
                });
            }
        });
    }

    #[test]
    fn failed_conversion_can_be_retried() {
        let folder = TestDir::new();
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            anyhow::ensure!(calls.fetch_add(1, Ordering::Relaxed) != 0, "first attempt");
            Ok(input.to_vec())
        });
        assert!(folder.0.get_or_convert(&converter, b"retry").is_err());
        let file_path = folder.0.get_or_convert(&converter, b"retry").unwrap();
        assert_eq!(fs::read(&file_path).unwrap(), b"retry");
        assert!(!flights().lock().unwrap().contains_key(&file_path));
    }

    #[test]
    fn a_conversion_whose_packfile_write_fails_still_returns_its_bytes() {
        let holder = TestDir::with_packfile(true);
        let reader = Cache::open_unchecked(holder.0.root().to_path_buf(), true).unwrap();
        assert!(reader.packfile().unwrap().is_read_only());
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(input.iter().rev().copied().collect())
        });
        assert_eq!(
            reader.get_or_convert_bytes(&converter, b"unsaved").unwrap(),
            b"devasnu"
        );
        assert_eq!(
            reader.get_or_convert_bytes(&converter, b"unsaved").unwrap(),
            b"devasnu"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            holder
                .0
                .get_or_convert_bytes(&converter, b"unsaved")
                .unwrap(),
            b"devasnu"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn a_legacy_entry_is_promoted_into_the_packfile_once_under_concurrent_hits() {
        const WORKERS: usize = 16;
        let folder = TestDir::with_packfile(true);
        let cache = &folder.0;
        let converter =
            TestConverter(|_: &[u8]| -> Result<Vec<u8>> { panic!("legacy entry must be served") });
        let lookup_key = CacheKey::new(&converter, b"legacy");
        write_legacy_file(&cache.path_for(&lookup_key), b"from-legacy").unwrap();
        let begin = Barrier::new(WORKERS);
        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                let (begin, converter) = (&begin, &converter);
                scope.spawn(move || {
                    begin.wait();
                    assert_eq!(
                        cache.get_or_convert_bytes(converter, b"legacy").unwrap(),
                        b"from-legacy"
                    );
                });
            }
        });
        cache.flush().unwrap();
        let pack = cache.packfile().unwrap();
        assert_eq!(pack.get(lookup_key.as_bytes()).unwrap(), b"from-legacy");
        assert_eq!(pack.written_records(), 1);
    }

    #[test]
    fn packfile_get_or_convert_bytes_uses_two_files_and_persists() {
        let folder = TestDir::with_packfile(true);
        assert!(folder.0.packfile_enabled());
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(input.iter().rev().copied().collect())
        });

        for index in 0..50u32 {
            let input = format!("shader-{index:03}");
            let or_convert_bytes = folder
                .0
                .get_or_convert_bytes(&converter, input.as_bytes())
                .unwrap();
            let expected: Vec<u8> = input.as_bytes().iter().rev().copied().collect();
            assert_eq!(or_convert_bytes, expected);
        }
        assert_eq!(calls.load(Ordering::Relaxed), 50);
        folder.0.flush().unwrap();

        let mut names: Vec<_> = fs::read_dir(folder.0.root())
            .unwrap()
            .map(|this_folder| this_folder.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, vec!["shaders.data", "shaders.index", "shaders.lock"]);

        let reopened = Cache::open_unchecked(folder.0.root().to_path_buf(), true).unwrap();
        for index in 0..50u32 {
            let input = format!("shader-{index:03}");
            let or_convert_bytes = reopened
                .get_or_convert_bytes(&converter, input.as_bytes())
                .unwrap();
            let expected: Vec<u8> = input.as_bytes().iter().rev().copied().collect();
            assert_eq!(or_convert_bytes, expected);
        }
        assert_eq!(calls.load(Ordering::Relaxed), 50);
    }

    #[test]
    fn packfile_reads_legacy_per_file_fallback_seamlessly() {
        let folder = TestDir::with_packfile(false);
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok([b"converted:", input].concat())
        });

        let legacy_path = folder
            .0
            .get_or_convert(&converter, b"legacy-shader")
            .unwrap();
        assert!(legacy_path.is_file());
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        let packed = Cache::open_unchecked(folder.0.root().to_path_buf(), true).unwrap();
        let lookup_key = CacheKey::new(&converter, b"legacy-shader");
        assert!(packed.contains(&lookup_key));
        let or_convert_bytes = packed
            .get_or_convert_bytes(&converter, b"legacy-shader")
            .unwrap();
        assert_eq!(or_convert_bytes, b"converted:legacy-shader");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_legacy_hit_is_copied_into_the_packfile_and_the_legacy_file_stays() {
        let folder = TestDir::with_packfile(false);
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok([b"converted:", input].concat())
        });
        let legacy_path = folder.0.get_or_convert(&converter, b"v052-shader").unwrap();
        let lookup_key = CacheKey::new(&converter, b"v052-shader");

        let packed = Cache::open_unchecked(folder.0.root().to_path_buf(), true).unwrap();
        assert!(!packed.packfile().unwrap().contains(lookup_key.as_bytes()));
        let or_convert_bytes = packed
            .get_or_convert_bytes(&converter, b"v052-shader")
            .unwrap();
        assert_eq!(or_convert_bytes, b"converted:v052-shader");
        packed.flush().unwrap();
        assert_eq!(
            packed
                .packfile()
                .unwrap()
                .get(lookup_key.as_bytes())
                .as_deref(),
            Some(&or_convert_bytes[..])
        );
        assert!(legacy_path.is_file());

        let duplicate = tempfile_in(&env::temp_dir());
        fs::create_dir(&duplicate).unwrap();
        for name in ["shaders.data", "shaders.index"] {
            fs::copy(folder.0.root().join(name), duplicate.join(name)).unwrap();
        }
        let private = Cache::open_unchecked(duplicate.clone(), true).unwrap();
        assert_eq!(
            private
                .get_or_convert_bytes(&converter, b"v052-shader")
                .unwrap(),
            or_convert_bytes
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        drop(private);
        fs::remove_dir_all(duplicate).unwrap();
    }

    #[test]
    fn packfile_remove_deletes_and_allows_reconversion() {
        let folder = TestDir::with_packfile(true);
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            let add = calls.fetch_add(1, Ordering::Relaxed);
            Ok(format!("v{add}:{}", String::from_utf8_lossy(input)).into_bytes())
        });

        let first = folder.0.get_or_convert_bytes(&converter, b"abc").unwrap();
        assert_eq!(first, b"v0:abc");
        let lookup_key = CacheKey::new(&converter, b"abc");
        folder.0.remove(&lookup_key);
        folder.0.flush().unwrap();
        assert!(!folder.0.contains(&lookup_key));

        let second = folder.0.get_or_convert_bytes(&converter, b"abc").unwrap();
        assert_eq!(second, b"v1:abc");
    }

    #[test]
    fn a_remove_waits_for_a_legacy_promotion_in_flight_and_wins_over_it() {
        let folder = TestDir::with_packfile(true);
        let cache = &folder.0;
        let converter = TestConverter(|input: &[u8]| Ok(input.to_vec()));
        let lookup_key = CacheKey::new(&converter, b"raced");
        let file_path = cache.path_for(&lookup_key);
        write_legacy_file(&file_path, b"from-legacy").unwrap();
        let pack = cache.packfile().unwrap();

        let promoter = Flight::new(&file_path);
        let promoting = promoter.lock().lock().unwrap();
        assert!(pack.get(lookup_key.as_bytes()).is_none());
        let legacy = fs::read(&file_path).unwrap();
        std::thread::scope(|scope| {
            let remover = scope.spawn(|| cache.remove(&lookup_key));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!remover.is_finished());
            assert!(file_path.is_file());
            pack.put(*lookup_key.as_bytes(), legacy).unwrap();
            drop(promoting);
            remover.join().unwrap();
        });
        drop(promoter);
        cache.flush().unwrap();
        assert!(!file_path.exists());
        assert!(pack.get(lookup_key.as_bytes()).is_none());
        assert!(!cache.contains(&lookup_key));
        assert!(!flights().lock().unwrap().contains_key(&file_path));
    }

    #[test]
    fn flush_timeout_returns_false_within_budget_when_writer_is_stalled() {
        use std::sync::Condvar;
        use std::time::{Duration, Instant};

        let folder = env::temp_dir().join(format!(
            "velo-cache-stalled-flush-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&folder);

        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let entered = Arc::new((Mutex::new(false), Condvar::new()));
        let clone_result = Arc::clone(&gate);
        let result = Arc::clone(&entered);
        let options = PackfileOptions {
            before_batch: Some(crate::WriterHook(Arc::new(move || {
                {
                    let mut started = result.0.lock().unwrap();
                    *started = true;
                    result.1.notify_all();
                }
                let mut released = clone_result.0.lock().unwrap();
                while !*released {
                    released = clone_result.1.wait(released).unwrap();
                }
            }))),
            ..PackfileOptions::default()
        };

        let cache = Cache::open_with_packfile_options(&folder, options).unwrap();
        let pack = cache.packfile().unwrap();
        pack.put([0x42; 32], b"queued-while-stalled".to_vec())
            .unwrap();

        // Wait until the writer thread is parked inside before_batch.
        {
            let mut started = entered.0.lock().unwrap();
            let (lock_guard, _) = entered
                .1
                .wait_timeout_while(started, Duration::from_secs(5), |s| !*s)
                .unwrap();
            started = lock_guard;
            assert!(*started, "writer thread never entered before_batch");
        }

        let t0 = Instant::now();
        let completed = cache.flush_timeout(Duration::from_millis(100)).unwrap();
        let elapsed = t0.elapsed();
        assert!(
            !completed,
            "flush_timeout must time out while writer is held"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "bounded exit flush hung for {elapsed:?}"
        );

        // Release the stalled writer and confirm a subsequent flush persists cleanly.
        {
            let mut released = gate.0.lock().unwrap();
            *released = true;
            gate.1.notify_all();
        }
        assert!(cache.flush_timeout(Duration::from_secs(5)).unwrap());
        drop(cache);

        let reopened = Cache::open_with_packfile(&folder, true).unwrap();
        assert_eq!(
            reopened.packfile().unwrap().get(&[0x42; 32]).as_deref(),
            Some(b"queued-while-stalled".as_slice())
        );
        drop(reopened);
        let _ = fs::remove_dir_all(&folder);
    }
}
