//! Short-lived working set for ordinary zlib requests. Changing the camera can
//! repeatedly request the same compressed blocks, even when the file data is
//! already in the OS cache. BCPack uses the separate persistent store.
use super::Instance;
use super::inflate;
use super::inflate_uninit;
use super::store::FastMap;
use super::total_ram_mib;
use super::unpacked_source;
use super::{MEMORY_SOURCE, Request, ZLIB};
use std::array;
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{TryReserveError, VecDeque};
use std::env;
use std::mem;
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;
const MAX_ENTRIES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    File {
        generation: u64,
        offset: u64,
        bytes: u32,
    },
    Memory([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    source: Source,
    size: u32,
}

#[derive(Default)]
struct Shard {
    used: usize,
    order: VecDeque<Key>,
    data: FastMap<Key, (Arc<Vec<u8>>, bool)>,
    files: FastMap<u64, usize>,
}

impl Key {
    fn generation(&self) -> Option<u64> {
        match self.source {
            Source::File { generation, .. } => Some(generation),
            Source::Memory(_) => None,
        }
    }
}

impl Shard {
    fn get(&mut self, lookup_key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, consumed) = self.data.get_mut(lookup_key)?;
        *consumed = true;
        Some(value.clone())
    }

    // Second chance for frequently zoomed assets. A scan of unrelated world
    // data should evict cold entries first. One order entry per live key.
    fn insert(
        &mut self,
        lookup_key: Key,
        value: Arc<Vec<u8>>,
        allowance: usize,
        retired: &mut Vec<Arc<Vec<u8>>>,
    ) {
        let cost = value.capacity();
        if cost > allowance || self.data.contains_key(&lookup_key) {
            return;
        }
        while self.used + cost > allowance || self.order.len() >= MAX_ENTRIES {
            let Some(previous) = self.order.pop_front() else {
                return;
            };
            if let Some((_, referenced)) = self.data.get_mut(&previous)
                && mem::take(referenced)
            {
                self.order.push_back(previous);
                continue;
            }
            if let Some(previous) = self.remove(&previous)
                && retired.len() < retired.capacity()
            {
                retired.push(previous);
            }
        }
        self.order.push_back(lookup_key);
        self.used += cost;
        if let Some(generation) = lookup_key.generation() {
            *self.files.entry(generation).or_default() += 1;
        }
        self.data.insert(lookup_key, (value, false));
    }

    fn remove(&mut self, lookup_key: &Key) -> Option<Arc<Vec<u8>>> {
        let (value, _) = self.data.remove(lookup_key)?;
        self.used -= value.capacity();
        if let Some(generation) = lookup_key.generation()
            && let Entry::Occupied(mut alive) = self.files.entry(generation)
        {
            *alive.get_mut() -= 1;
            if *alive.get() == 0 {
                alive.remove();
            }
        }
        Some(value)
    }

    fn purge_generation(&mut self, generation: u64) -> Vec<Arc<Vec<u8>>> {
        if !self.files.contains_key(&generation) {
            return Vec::new();
        }
        let dead: Vec<Key> = self
            .order
            .iter()
            .filter(|lookup_key| lookup_key.generation() == Some(generation))
            .copied()
            .collect();
        self.order
            .retain(|lookup_key| lookup_key.generation() != Some(generation));
        dead.iter()
            .filter_map(|lookup_key| self.remove(lookup_key))
            .collect()
    }
}

thread_local! {
    static RETIRED: RefCell<Vec<Arc<Vec<u8>>>> = const { RefCell::new(Vec::new()) };
}

fn insert_and_collect(
    bucket: &Mutex<Shard>,
    lookup_key: Key,
    decoded: &Arc<Vec<u8>>,
    limit: usize,
    retired: &mut Vec<Arc<Vec<u8>>>,
) {
    debug_assert!(retired.is_empty());
    let _ = retired.try_reserve_exact(MAX_ENTRIES);
    bucket
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(lookup_key, decoded.clone(), limit, retired);
}

fn allocate_output(
    size: usize,
    mut reserve: impl FnMut(&mut Vec<u8>, usize) -> Result<(), TryReserveError>,
    release: impl FnOnce() -> usize,
) -> Option<Vec<u8>> {
    let mut payload = Vec::new();
    if reserve(&mut payload, size).is_err() {
        let freed = release();
        if reserve(&mut payload, size).is_err() {
            tracing::warn!(size, freed, "dstorage: no memory for a decoded zlib block");
            return None;
        }
    }
    Some(payload)
}

fn decode_into(compressed: &[u8], raw_bytes: &mut Vec<u8>, size: usize) -> Option<usize> {
    let spare = &mut raw_bytes.spare_capacity_mut()[..size];
    if let Some(decoded) = inflate_uninit(compressed, spare) {
        let this_decoded = decoded.ok()?;
        unsafe { raw_bytes.set_len(this_decoded) };
        return Some(this_decoded);
    }
    raw_bytes.resize(size, 0);
    let inflate_result = inflate(compressed, raw_bytes).ok()?;
    raw_bytes.truncate(inflate_result);
    Some(inflate_result)
}

pub(super) fn purge_inflate_cache() -> usize {
    CACHE.get().map_or(0, |shards| purge_shards(shards))
}

fn purge_shards(shards: &[Mutex<Shard>]) -> usize {
    shards
        .iter()
        .map(|shard| {
            let previous = mem::take(&mut *shard.lock().unwrap_or_else(|error| error.into_inner()));
            previous.used
        })
        .sum()
}

fn budget_mb(ram_mib: Option<u64>) -> usize {
    match ram_mib {
        Some(49_152..) => 768,
        Some(32_769..) => 512,
        // Auto leaves the budget to the engine on 16 GiB PCs. Allow for
        // hardware-reserved RAM in the amount Windows reports.
        Some(15_360..) => 192,
        _ => 0,
    }
}

fn budget() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = env::var("VELO_INFLATE_CACHE_MB")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or_else(|| budget_mb(total_ram_mib()))
            .min(2048);
        tracing::info!(mb, "dstorage: decoded zlib working set");
        mb * MIB / SHARDS
    })
}

static CACHE: OnceLock<[Mutex<Shard>; SHARDS]> = OnceLock::new();

fn shard(lookup_key: &Key) -> &'static Mutex<Shard> {
    let shards = CACHE.get_or_init(|| array::from_fn(|_| Mutex::default()));
    let random_seed = match lookup_key.source {
        Source::File {
            generation,
            offset: displacement,
            ..
        } => displacement ^ generation.wrapping_mul(0x9e3779b97f4a7c15),
        Source::Memory(raw_bytes) => u64::from_le_bytes(raw_bytes[..8].try_into().unwrap()),
    };
    &shards[(random_seed.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize]
}

fn count(hit: bool, size: usize, memory: bool) {
    static REPORT: OnceLock<bool> = OnceLock::new();
    if !*REPORT.get_or_init(|| env::var("VELO_INFLATE_STATS").as_deref() == Ok("1")) {
        return;
    }
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    if hit {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
    }
    if memory {
        MEMORY.fetch_add(1, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests % 1024 == 0 {
        tracing::info!(
            requests,
            memory = MEMORY.load(Relaxed),
            hits = HITS.load(Relaxed),
            reused_mb = BYTES.load(Relaxed) >> 20,
            "dstorage: zlib reuse"
        );
    }
}

pub(super) fn purge_generation(generation: u64) -> usize {
    let Some(shards) = CACHE.get() else {
        return 0;
    };
    shards
        .iter()
        .map(|shard| {
            let dead = shard
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .purge_generation(generation);
            dead.iter().map(|value| value.capacity()).sum::<usize>()
        })
        .sum()
}

pub(super) enum Lookup {
    Hit(Arc<Vec<u8>>),
    Miss(Miss),
    Direct,
}

pub(super) struct Miss {
    key: Key,
    bucket: &'static Mutex<Shard>,
    limit: usize,
}

/// File reads are stable for the life of the open, read-only, FILE_SHARE_READ
/// handle. A new open always receives a fresh generation, even at the same
/// path and object address. Memory sources can be overwritten between reads.
pub(super) fn lookup(request: &Request) -> Lookup {
    lookup_with_limit(request, budget())
}

fn lookup_with_limit(request: &Request, limit: usize) -> Lookup {
    if request.options != ZLIB && request.options != (ZLIB | MEMORY_SOURCE) {
        return Lookup::Direct;
    }
    let size = request.destination_size;
    if !(4096..=4 * 1024 * 1024).contains(&size)
        || size as usize > limit
        || request.source_size == 0
        || request.source.is_null()
    {
        return Lookup::Direct;
    }
    let memory = request.options & MEMORY_SOURCE != 0;
    let source = if memory {
        // SAFETY: request validation and lifetime are the same as `read_source`.
        let raw_bytes = unsafe {
            slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize)
        };
        Source::Memory(*blake3::hash(raw_bytes).as_bytes())
    } else {
        // SAFETY: file reference is held by this worker until completion.
        let file = unsafe { &*request.source.cast::<Instance<super::File>>() };
        Source::File {
            generation: file.state.generation,
            offset: request.offset,
            bytes: request.source_size,
        }
    };
    let lookup_key = Key { source, size };
    let bucket = shard(&lookup_key);
    let hit = bucket
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&lookup_key);
    count(hit.is_some(), size as usize, memory);
    match hit {
        Some(payload) => Lookup::Hit(payload),
        None => Lookup::Miss(Miss {
            key: lookup_key,
            bucket,
            limit,
        }),
    }
}

impl Miss {
    pub(super) fn decode(self, request: &Request) -> Option<Arc<Vec<u8>>> {
        // No lock held during I/O, decoding or copying to the title. Cache only
        // successful results, and never remember uninitialised destination tails.
        // On any read or zlib decode failure, return `None` without calling `fail`
        // so `dstorage::execute` falls through cleanly to `unpack` + `retry_archive`
        // (including the 64 KiB `.rpf` 4-byte tail recovery path).
        let size = self.key.size as usize;
        let compressed = unpacked_source(request, 0).ok()?;
        let mut payload = allocate_output(size, Vec::try_reserve_exact, purge_inflate_cache)?;
        decode_into(&compressed, &mut payload, size)?;
        let decoded = Arc::new(payload);
        self.publish(&decoded);
        Some(decoded)
    }

    pub(super) fn promote(self, raw_bytes: &[u8]) {
        if raw_bytes.len() > self.key.size as usize {
            return;
        }
        let mut payload = Vec::new();
        if payload.try_reserve_exact(raw_bytes.len()).is_err() {
            return;
        }
        payload.extend_from_slice(raw_bytes);
        self.publish(&Arc::new(payload));
    }

    fn publish(self, decoded: &Arc<Vec<u8>>) {
        RETIRED.with_borrow_mut(|retired| {
            insert_and_collect(self.bucket, self.key, decoded, self.limit, retired);
            retired.clear();
        });
    }
}

#[cfg(test)]
fn serve_with_limit(request: &Request, limit: usize) -> Option<Arc<Vec<u8>>> {
    match lookup_with_limit(request, limit) {
        Lookup::Hit(hit) => Some(hit),
        Lookup::Miss(miss) => miss.decode(request),
        Lookup::Direct => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(number: u64) -> Key {
        Key {
            source: Source::File {
                generation: number,
                offset: 0,
                bytes: 4,
            },
            size: 8,
        }
    }
    #[test]
    fn allocation_purges_once_and_retries_once_or_gives_up() {
        for fail_again in [false, true] {
            let mut attempts = 0;
            let releases = std::cell::Cell::new(0);
            let result = allocate_output(
                4096,
                |payload, size| {
                    assert_eq!(releases.get(), attempts);
                    attempts += 1;
                    let fail = attempts == 1 || fail_again;
                    payload.try_reserve_exact(if fail { usize::MAX } else { size })
                },
                || {
                    releases.set(releases.get() + 1);
                    0
                },
            );
            assert_eq!((attempts, releases.get()), (2, 1));
            match result {
                Some(payload) => {
                    assert!(!fail_again);
                    assert!(payload.is_empty());
                    assert!(payload.capacity() >= 4096);
                }
                None => assert!(fail_again),
            }
        }
        let payload =
            allocate_output(4096, Vec::try_reserve_exact, || panic!("unneeded purge")).unwrap();
        assert!(payload.is_empty() && payload.capacity() >= 4096);
    }

    #[test]
    fn promoting_stored_bytes_serves_them_from_ram_and_ignores_oversized_copies() {
        let source = *b"promote-a-stored-plain-zlib-block-to-ram";
        let req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: source.as_ptr().cast(),
            offset: 0,
            source_size: source.len() as u32,
            destination_size: 8192,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let Lookup::Miss(miss) = lookup_with_limit(&req, MIB) else {
            panic!("expected a miss")
        };
        miss.promote(&[7; 8193]);
        let Lookup::Miss(miss) = lookup_with_limit(&req, MIB) else {
            panic!("oversized copy was kept")
        };
        miss.promote(&[7; 5000]);
        let Lookup::Hit(hit) = lookup_with_limit(&req, MIB) else {
            panic!("expected a hit")
        };
        assert_eq!(hit.as_slice(), &[7; 5000]);
        assert!(matches!(lookup_with_limit(&req, 4096), Lookup::Direct));
        assert!(matches!(
            lookup_with_limit(
                &Request {
                    options: ZLIB | super::super::BCPACK,
                    ..req
                },
                MIB
            ),
            Lookup::Direct
        ));
    }

    #[test]
    fn decoding_into_spare_capacity_exposes_only_the_written_bytes() {
        let stream: [u8; 28] = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        let mut payload = allocate_output(8192, Vec::try_reserve_exact, || 0).unwrap();
        assert_eq!(decode_into(&stream, &mut payload, 8192), Some(4096));
        assert_eq!(payload, vec![0x41; 4096]);
        assert!(payload.capacity() >= 8192);
        let mut corrupt = allocate_output(8192, Vec::try_reserve_exact, || 0).unwrap();
        assert_eq!(decode_into(&stream[..20], &mut corrupt, 8192), None);
        assert!(corrupt.is_empty() || super::super::inflate_mode() != 1);
        let mut short = allocate_output(1024, Vec::try_reserve_exact, || 0).unwrap();
        assert_eq!(decode_into(&stream, &mut short, 1024), None);
    }

    #[test]
    fn full_referenced_sweep_releases_last_arcs_after_unlock_and_charges_capacity() {
        let bucket = Mutex::new(Shard::default());
        let mut retired = Vec::new();
        let mut weak = Vec::new();
        let allowance = MAX_ENTRIES * 8;
        for index in 0..MAX_ENTRIES as u64 {
            let value = Arc::new(vec![3; 8]);
            weak.push(Arc::downgrade(&value));
            insert_and_collect(&bucket, key(index), &value, allowance, &mut retired);
            assert!(retired.is_empty());
            bucket.lock().unwrap().get(&key(index)).unwrap();
        }
        let active = weak[1].upgrade().unwrap();
        let mut raw_bytes = Vec::with_capacity(allowance);
        raw_bytes.push(7);
        let decoded = Arc::new(raw_bytes);
        insert_and_collect(&bucket, key(9000), &decoded, allowance, &mut retired);
        assert_eq!(retired.len(), MAX_ENTRIES);
        assert_eq!(Arc::strong_count(&retired[0]), 1);
        assert!(weak.iter().all(|this_weak| this_weak.upgrade().is_some()));
        {
            let shard = bucket
                .try_lock()
                .expect("shard unlocked before releasing evictions");
            assert_eq!(
                (shard.used, shard.order.len(), shard.data.len()),
                (allowance, 1, 1)
            );
            assert!(shard.files.keys().eq([&9000]));
        }
        retired.clear();
        assert!(weak[0].upgrade().is_none());
        assert_eq!(Arc::strong_count(&active), 1);
        assert_eq!(active.as_slice(), &[3; 8]);
        drop(active);
        assert!(weak.iter().all(|this_weak| this_weak.upgrade().is_none()));
        insert_and_collect(
            &bucket,
            key(9000),
            &Arc::new(vec![9; 8]),
            allowance,
            &mut retired,
        );
        assert!(retired.is_empty());
        assert!(Arc::ptr_eq(
            &bucket.lock().unwrap().get(&key(9000)).unwrap(),
            &decoded
        ));
    }

    #[test]
    fn racing_decodes_publish_only_one_value() {
        let bucket = Mutex::new(Shard::default());
        let begin = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for index in 0..4 {
                let (bucket, begin) = (&bucket, &begin);
                scope.spawn(move || {
                    let value = Arc::new(vec![index; 8]);
                    begin.wait();
                    insert_and_collect(bucket, key(0), &value, 8, &mut Vec::new());
                    assert_eq!(value.as_slice(), &[index; 8]);
                });
            }
        });
        let shard = bucket.lock().unwrap();
        assert_eq!((shard.used, shard.order.len(), shard.data.len()), (8, 1, 1));
    }

    #[test]
    fn purging_the_cache_releases_ownership_but_keeps_active_copies() {
        let shards: [Mutex<Shard>; 2] = Default::default();
        shards[0]
            .lock()
            .unwrap()
            .insert(file_key(1, 0), Arc::new(vec![7; 8]), 64, &mut Vec::new());
        shards[1].lock().unwrap().insert(
            file_key(1, 4096),
            Arc::new(vec![9; 16]),
            64,
            &mut Vec::new(),
        );
        let active = shards[0].lock().unwrap().get(&file_key(1, 0)).unwrap();
        let idle = Arc::downgrade(&shards[1].lock().unwrap().get(&file_key(1, 4096)).unwrap());
        assert_eq!(purge_shards(&shards), 24);
        assert!(idle.upgrade().is_none());
        assert_eq!(Arc::strong_count(&active), 1);
        assert_eq!(active.as_slice(), &[7; 8]);
        for shard in &shards {
            let shard = shard.lock().unwrap();
            assert_eq!(
                (
                    shard.used,
                    shard.order.len(),
                    shard.data.len(),
                    shard.files.len()
                ),
                (0, 0, 0, 0)
            );
        }
        assert_eq!(purge_shards(&shards), 0);
        shards[0]
            .lock()
            .unwrap()
            .insert(file_key(1, 0), Arc::new(vec![3; 8]), 8, &mut Vec::new());
        assert_eq!(
            shards[0]
                .lock()
                .unwrap()
                .get(&file_key(1, 0))
                .unwrap()
                .as_slice(),
            &[3; 8]
        );
    }

    #[test]
    fn clock_keeps_hot_entries_and_active_copies_survive_eviction() {
        let mut cache = Shard::default();
        for index in 0..2 {
            cache.insert(
                key(index),
                Arc::new(vec![index as u8; 8]),
                16,
                &mut Vec::new(),
            );
        }
        let hold = cache.get(&key(0)).unwrap();
        cache.insert(key(2), Arc::new(vec![2; 8]), 16, &mut Vec::new());
        assert!(cache.get(&key(1)).is_none());
        assert!(cache.get(&key(0)).is_some());
        for index in 3..9 {
            cache.insert(
                key(index),
                Arc::new(vec![index as u8; 8]),
                16,
                &mut Vec::new(),
            );
        }
        assert_eq!(hold.as_slice(), &[0; 8]);
        assert_eq!(cache.used, 16);
    }
    #[test]
    fn concurrent_misses_cannot_double_charge_or_override_a_value() {
        let mut cache = Shard::default();
        for _ in 0..4 {
            cache.insert(key(1), Arc::new(vec![3; 8]), 8, &mut Vec::new());
        }
        assert_eq!((cache.used, cache.order.len()), (8, 1));
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&Key { size: 7, ..key(1) }).is_none());
        cache.insert(key(3), Arc::new(vec![0; 9]), 8, &mut Vec::new());
        assert!(cache.get(&key(1)).is_some());
        assert_eq!(budget_mb(Some(8)), 0);
    }

    #[test]
    fn repeated_decode_matches_bytes_and_never_reuses_a_mutated_memory_source() {
        // Two equal-size compressed streams at the same address, shorter than
        // the destination. A cache hit must not change either written length.
        let mut src: [u8; 28] = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        let mut request = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: src.as_ptr().cast(),
            offset: 0,
            source_size: src.len() as u32,
            destination_size: 8192,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(serve_with_limit(&request, 0).is_none());
        let first = serve_with_limit(&request, MIB).unwrap();
        let again = serve_with_limit(&request, MIB).unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.as_slice(), &[0x41; 4096]);
        src.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 110, 239, 31, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 15, 60, 32, 61,
        ]);
        request.source = src.as_ptr().cast();
        let modified = serve_with_limit(&request, MIB).unwrap();
        assert_eq!(modified.as_slice(), &[0x42; 4096]);
        request.options |= super::super::BCPACK;
        assert!(serve_with_limit(&request, MIB).is_none());
    }

    #[test]
    fn inflate_errors_return_none_and_never_poison_cache() {
        // Corrupt / truncated zlib payload (like an `.rpf` request missing its 4-byte tail)
        // must return `None` so `dstorage::execute` falls through to `unpack` + `retry_archive`.
        let mut buffer: [u8; 28] = [
            0x78, 0x9c, 0xff, 0xff, 0x00, 0xde, 0xad, 0xbe, 0xef, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let request = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: buffer.as_ptr().cast(),
            offset: 0,
            source_size: buffer.len() as u32,
            destination_size: 64 << 10,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(serve_with_limit(&request, MIB).is_none());
        assert!(serve_with_limit(&request, MIB).is_none());
        let corrupt_key = Key {
            source: Source::Memory(*blake3::hash(&buffer).as_bytes()),
            size: 64 << 10,
        };
        assert!(
            shard(&corrupt_key)
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&corrupt_key)
                .is_none(),
            "failed decode must never insert an entry into the cache"
        );
        // Valid zlib payload afterwards still decodes and caches cleanly.
        buffer.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ]);
        let succeeded =
            serve_with_limit(&request, MIB).expect("valid payload must decode after error");
        assert_eq!(succeeded.as_slice(), &[0x41; 4096]);
    }

    #[test]
    fn budget_tiers_match_the_launcher_at_every_reported_size() {
        let tiers = [
            (None, 0),
            (Some(0), 0),
            (Some(15_359), 0),
            (Some(15_360), 192),
            (Some(16_234), 192),
            (Some(16_384), 192),
            (Some(22_528), 192),
            (Some(24_383), 192),
            (Some(32_607), 192),
            (Some(32_767), 192),
            (Some(32_768), 192),
            (Some(32_769), 512),
            (Some(49_151), 512),
            (Some(49_152), 768),
            (Some(65_311), 768),
            (Some(65_536), 768),
        ];
        for (ram, megabytes) in tiers {
            assert_eq!(budget_mb(ram), megabytes, "{ram:?}");
        }
    }

    fn file_key(generation: u64, displacement: u64) -> Key {
        Key {
            source: Source::File {
                generation,
                offset: displacement,
                bytes: 4,
            },
            size: 8,
        }
    }

    #[test]
    fn purging_a_closed_generation_reclaims_its_bytes_and_keeps_live_ones() {
        let mut cache = Shard::default();
        let memory = Key {
            source: Source::Memory([7; 32]),
            size: 8,
        };
        cache.insert(file_key(1, 0), Arc::new(vec![1; 8]), 64, &mut Vec::new());
        cache.insert(file_key(2, 0), Arc::new(vec![2; 16]), 64, &mut Vec::new());
        cache.insert(file_key(1, 4096), Arc::new(vec![3; 8]), 64, &mut Vec::new());
        cache.insert(memory, Arc::new(vec![4; 8]), 64, &mut Vec::new());
        let loaned = cache.get(&file_key(1, 0)).unwrap();
        assert_eq!(cache.used, 40);

        let dead = cache.purge_generation(1);
        assert_eq!(
            dead.iter()
                .map(|this_dead| this_dead.capacity())
                .sum::<usize>(),
            16
        );
        assert_eq!(cache.used, 24);
        assert_eq!(cache.order.len(), 2);
        assert!(!cache.files.contains_key(&1));
        assert!(cache.get(&file_key(1, 0)).is_none());
        assert!(cache.get(&file_key(1, 4096)).is_none());
        assert_eq!(cache.get(&file_key(2, 0)).unwrap().as_slice(), &[2; 16]);
        assert_eq!(cache.get(&memory).unwrap().as_slice(), &[4; 8]);
        assert_eq!(loaned.as_slice(), &[1; 8]);

        assert!(cache.purge_generation(1).is_empty());
        assert!(cache.purge_generation(3).is_empty());
        assert_eq!(cache.used, 24);

        for index in 0..8 {
            cache.insert(
                file_key(5, index * 4096),
                Arc::new(vec![5; 8]),
                64,
                &mut Vec::new(),
            );
        }
        assert_eq!(cache.used, 64);
        assert!(cache.order.len() <= 8);
        assert_eq!(cache.files.values().sum::<usize>(), cache.order.len() - 1);
    }

    #[test]
    fn closing_a_file_purges_its_generation_from_every_shard() {
        let generation = u64::MAX - 0x5eed;
        let keys: Vec<Key> = (0..64)
            .map(|index| file_key(generation, index * 65536))
            .collect();
        let survivor = file_key(generation - 1, 0);
        for lookup_key in keys.iter().chain([&survivor]) {
            shard(lookup_key).lock().unwrap().insert(
                *lookup_key,
                Arc::new(vec![9; 8]),
                1 << 20,
                &mut Vec::new(),
            );
        }
        let touched: std::collections::HashSet<usize> = keys
            .iter()
            .map(|lookup_key| shard(lookup_key) as *const Mutex<Shard> as usize)
            .collect();
        assert!(touched.len() > 1);

        assert_eq!(purge_generation(generation), 64 * 8);
        for lookup_key in &keys {
            assert!(shard(lookup_key).lock().unwrap().get(lookup_key).is_none());
        }
        assert!(shard(&survivor).lock().unwrap().get(&survivor).is_some());
        assert_eq!(purge_generation(generation), 0);
        assert_eq!(purge_generation(generation - 1), 8);
    }

    #[test]
    fn dropping_a_file_purges_its_generation() {
        let file_path =
            std::env::temp_dir().join(format!("velo-inflate-purge-{}", std::process::id()));
        std::fs::write(&file_path, b"x").unwrap();
        let file = super::super::File::new(std::fs::File::open(&file_path).unwrap(), None, None);
        let lookup_key = file_key(file.generation, 0);
        shard(&lookup_key).lock().unwrap().insert(
            lookup_key,
            Arc::new(vec![1; 8]),
            1 << 20,
            &mut Vec::new(),
        );
        assert!(
            shard(&lookup_key)
                .lock()
                .unwrap()
                .get(&lookup_key)
                .is_some()
        );
        drop(file);
        assert!(
            shard(&lookup_key)
                .lock()
                .unwrap()
                .get(&lookup_key)
                .is_none()
        );
        let _ = std::fs::remove_file(&file_path);
    }

    #[test]
    fn source_ranges_and_output_limits_distinguish_entries() {
        let initial = key(1);
        let mut another = initial;
        if let Source::File {
            offset: ref mut displacement,
            ..
        } = another.source
        {
            *displacement = 65536;
        }
        assert_ne!(initial, another);
        if let Source::File {
            offset: ref mut displacement,
            bytes: ref mut raw_bytes,
            ..
        } = another.source
        {
            *displacement = 0;
            *raw_bytes += 1;
        }
        assert_ne!(initial, another);
        assert_ne!(initial, key(2));
    }
}
