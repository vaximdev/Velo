//! Crash-safe append-only packfile store (`<name>.data` + `<name>.index`) with
//! lock-free concurrent reads, bounded single-writer background flushing,
//! multi-process `.shard-<pid>.bin` auto-merge, tombstones, and generational
//! compaction.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::env;
use std::fmt;
use std::fmt::Formatter;
use std::fs;
use std::fs::TryLockError;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::SystemTime;
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};

/// Magic headers for the packfile family (16 bytes each).
const DATA_MAGIC: &[u8; 16] = b"velo packdata\0\0\0";
const INDEX_MAGIC: &[u8; 16] = b"velo packidx\0\0\0\0";
const SHARD_MAGIC: &[u8; 16] = b"velo packshd\0\0\0\0";

/// Format version stored in file headers.
const FORMAT_VERSION: u32 = 1;
/// File header size: 16B magic + 4B version + 32B scope digest.
pub const FILE_HEADER_LEN: u64 = 52;

/// Data record magic values.
const LIVE_RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LPKR");
const TOMBSTONE_RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LPKT");

/// Data record header: 4B magic + 32B key + 4B payload_len + 4B payload_crc + 4B header_crc.
pub const DATA_RECORD_HEAD: usize = 48;
/// Index record: 32B key + 8B offset + 4B payload_len + 4B payload_crc + 4B own_crc.
pub const INDEX_RECORD_LEN: usize = 52;
/// Sentinel `payload_len` in an index record indicating a tombstone.
const TOMBSTONE_INDEX_LEN: u32 = u32::MAX;
/// Maximum payload size accepted by a packfile record (512 MiB).
pub const MAX_PAYLOAD_LEN: usize = 512 << 20;

/// Default bounded writer queue budget (256 MiB).
pub const DEFAULT_MAX_QUEUE_BYTES: u64 = 256 << 20;
const MAX_QUEUED_PUTS: usize = 16_384;
/// Records read per chunk when loading `.index` (~64 KiB).
const INDEX_CHUNK_RECORDS: usize = 1260;
const INDEX_RESERVE_LIMIT: usize = 65_536;
const MERGE_CHUNK_BYTES: usize = 8 << 20;
const STREAM_CHUNK_BYTES: usize = 1 << 20;
const INDEX_COMMIT_BYTES: usize = INDEX_RECORD_LEN * 1024;
/// Maximum records coalesced per writer batch.
const WRITER_BATCH_OPS: usize = 64;
/// Maximum payload bytes coalesced per writer batch.
const WRITER_BATCH_BYTES: usize = 4 << 20;
/// Compaction incomplete sentinel filename inside a staging generation dir.
const COMPACT_INCOMPLETE: &str = ".compact.incomplete";
const ROOM_POLL: Duration = Duration::from_millis(10);

static WAITING_PUTS: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

struct WaitingPut(Weak<Shared>);

impl WaitingPut {
    fn register(shared: &Arc<Shared>) -> Self {
        let weak = Arc::downgrade(shared);
        WAITING_PUTS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(weak.clone());
        Self(weak)
    }
}

impl Drop for WaitingPut {
    fn drop(&mut self) {
        let mut waiting = WAITING_PUTS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(location) = waiting
            .iter()
            .position(|this_waiting| this_waiting.ptr_eq(&self.0))
        {
            waiting.swap_remove(location);
        }
    }
}

/// Wakes every [`PackfileStore::put_waiting`] caller parked for queue room, so each
/// rechecks its `may_wait` now rather than at its next poll.
pub fn wake_waiters() {
    let waiting: Vec<Arc<Shared>> = WAITING_PUTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for shared in waiting {
        let _pending = shared
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        shared.space.notify_all();
    }
}

/// Checks whether `VELO_PACKFILE_CACHE` is enabled (default ON; `0`/`false`/`off` disables).
pub fn packfile_cache_enabled() -> bool {
    packfile_cache_switch(env::var("VELO_PACKFILE_CACHE").ok().as_deref())
}

/// Pure parser for `VELO_PACKFILE_CACHE`.
pub fn packfile_cache_switch(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|this_value| {
        this_value == "0"
            || this_value.eq_ignore_ascii_case("false")
            || this_value.eq_ignore_ascii_case("off")
    })
}

/// Fast identity-like hasher for pre-hashed 32-byte BLAKE3 keys.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h
    }

    #[inline]
    fn write(&mut self, raw_bytes: &[u8]) {
        if raw_bytes.len() >= 8 {
            self.0 = u64::from_le_bytes(raw_bytes[..8].try_into().unwrap());
        } else {
            for &byte in raw_bytes {
                self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
}

type IndexMap = HashMap<[u8; 32], EntryLoc, BuildHasherDefault<KeyHasher>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryLoc {
    offset: u64,
    len: u32,
    crc: u32,
}

impl EntryLoc {
    #[inline]
    fn record_len(self) -> u64 {
        DATA_RECORD_HEAD as u64 + u64::from(self.len)
    }
}

/// Runs on the background writer thread before each batch it writes.
#[derive(Clone)]
pub struct WriterHook(pub Arc<dyn Fn() + Send + Sync>);

impl fmt::Debug for WriterHook {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("WriterHook")
    }
}

/// Configuration for [`PackfileStore::open_with_options`].
#[derive(Debug, Clone)]
pub struct PackfileOptions {
    /// Maximum queued bytes waiting for the background writer thread.
    pub max_queue_bytes: u64,
    /// Optional thread name for the background writer.
    pub writer_thread_name: Option<String>,
    /// Optional per-batch hook on the writer thread, e.g. to follow a thread priority policy.
    pub before_batch: Option<WriterHook>,
    /// How often [`PackfileStore::put_waiting`] rechecks its `may_wait` between wakes.
    pub room_poll: Duration,
}

impl Default for PackfileOptions {
    fn default() -> Self {
        Self {
            max_queue_bytes: DEFAULT_MAX_QUEUE_BYTES,
            writer_thread_name: None,
            before_batch: None,
            room_poll: ROOM_POLL,
        }
    }
}

/// Statistics collected when opening a [`PackfileStore`].
#[derive(Debug, Clone, Default)]
pub struct OpenStats {
    pub generation: u64,
    pub live_entries: usize,
    pub data_bytes: u64,
    pub rebuilt_index: bool,
    pub scope_reset: bool,
    pub truncated_data_bytes: u64,
    pub truncated_index_bytes: u64,
    pub merged_shards: usize,
    pub merged_shard_records: usize,
    pub busy_shards: usize,
    pub kept_shards: usize,
    pub unlink_failed: bool,
}

/// Statistics returned by [`PackfileStore::compact`].
#[derive(Debug, Clone, Default)]
pub struct CompactStats {
    pub generation: u64,
    pub live_entries: usize,
    pub old_data_bytes: u64,
    pub new_data_bytes: u64,
    pub dead_bytes_reclaimed: u64,
}

/// Outcome of a validated read from [`PackfileStore::get_checked`].
#[derive(Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    Hit(Vec<u8>),
    Miss,
    Corrupt,
    /// Transient I/O read failure; the indexed entry was intentionally kept.
    IoError,
}

struct Active {
    generation: u64,
    dir: PathBuf,
    data_reader: Option<Arc<File>>,
    index: IndexMap,
    data_end: u64,
}

#[derive(Clone)]
enum PendingValue {
    Put(Arc<[u8]>),
    Tombstone,
}

enum WriteOp {
    Put {
        seq: u64,
        key: [u8; 32],
        payload: Arc<[u8]>,
        replace: bool,
    },
    Delete {
        seq: u64,
        key: [u8; 32],
    },
    Flush {
        seq: u64,
    },
    Compact {
        reply: Sender<Result<CompactStats>>,
    },
}

struct PendingState {
    entries: HashMap<[u8; 32], (u64, PendingValue), BuildHasherDefault<KeyHasher>>,
    queue: VecDeque<WriteOp>,
    queued_bytes: u64,
    queued_puts: usize,
    next_seq: u64,
    flushed_seq: u64,
    closed: bool,
}

struct Shared {
    root: PathBuf,
    name: String,
    scope_digest: [u8; 32],
    read_only: bool,
    max_queue_bytes: u64,
    room_poll: Duration,
    active: RwLock<Active>,
    pending: Mutex<PendingState>,
    wake: Condvar,
    space: Condvar,
    flushed: Condvar,
    write_failed: AtomicBool,
    dropped_puts: AtomicU64,
    written_records: AtomicU64,
    written_bytes: AtomicU64,
    corrupt_reads: AtomicU64,
}

/// Crash-safe append-only packfile store backed by `<name>.data` and `<name>.index`.
pub struct PackfileStore {
    shared: Arc<Shared>,
    open_stats: OpenStats,
    writer: Mutex<Option<JoinHandle<()>>>,
    _lock: Option<File>,
}

impl Shared {
    fn new(
        root: PathBuf,
        name: String,
        scope_digest: [u8; 32],
        maximum_queue_bytes: u64,
        active: Active,
        read_only: bool,
    ) -> Self {
        Self {
            root,
            name,
            scope_digest,
            read_only,
            max_queue_bytes: maximum_queue_bytes.max(1 << 20),
            room_poll: ROOM_POLL,
            active: RwLock::new(active),
            pending: Mutex::new(PendingState {
                entries: HashMap::default(),
                queue: VecDeque::new(),
                queued_bytes: 0,
                queued_puts: 0,
                next_seq: 1,
                flushed_seq: 0,
                closed: read_only,
            }),
            wake: Condvar::new(),
            space: Condvar::new(),
            flushed: Condvar::new(),
            write_failed: AtomicBool::new(false),
            dropped_puts: AtomicU64::new(0),
            written_records: AtomicU64::new(0),
            written_bytes: AtomicU64::new(0),
            corrupt_reads: AtomicU64::new(0),
        }
    }
}

impl fmt::Debug for PackfileStore {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PackfileStore")
            .field("root", &self.shared.root)
            .field("name", &self.shared.name)
            .field("live_entries", &self.len())
            .finish()
    }
}

impl PackfileStore {
    /// Opens (or creates) a packfile store `<dir>/<name>.{data,index}` scoped by `scope_digest`.
    pub fn open(
        folder: impl AsRef<Path>,
        name: impl Into<String>,
        scope_digest: [u8; 32],
    ) -> Result<Self> {
        Self::open_with_options(folder, name, scope_digest, PackfileOptions::default())
    }

    /// Opens an existing packfile store read-only without taking the writer lock,
    /// merging shards, creating files, or spawning a writer thread.
    pub fn open_read_only(
        folder: impl AsRef<Path>,
        name: impl Into<String>,
        scope_digest: [u8; 32],
    ) -> Self {
        let root = folder.as_ref().to_path_buf();
        let name = name.into();
        let (active, statistics) = load_read_only(&root, &name, scope_digest);
        let shared = Shared::new(
            root,
            name,
            scope_digest,
            PackfileOptions::default().max_queue_bytes,
            active,
            true,
        );
        Self {
            shared: Arc::new(shared),
            open_stats: statistics,
            writer: Mutex::new(None),
            _lock: None,
        }
    }

    /// Opens (or creates) a packfile store with custom options.
    pub fn open_with_options(
        folder: impl AsRef<Path>,
        name: impl Into<String>,
        scope_digest: [u8; 32],
        options: PackfileOptions,
    ) -> Result<Self> {
        let root = folder.as_ref().to_path_buf();
        let name = name.into();
        fs::create_dir_all(&root)
            .with_context(|| format!("creating packfile dir {}", root.display()))?;

        let Some(lock) = acquire_lock(&root, &name) else {
            let (active, statistics) = load_read_only(&root, &name, scope_digest);
            let shared = Shared::new(
                root,
                name,
                scope_digest,
                options.max_queue_bytes,
                active,
                true,
            );
            return Ok(Self {
                shared: Arc::new(Shared {
                    room_poll: options.room_poll,
                    ..shared
                }),
                open_stats: statistics,
                writer: Mutex::new(None),
                _lock: None,
            });
        };

        let (mut writer_files, mut index, mut stats) = open_or_recover(&root, &name, scope_digest)?;

        merge_shards(
            &root,
            &name,
            scope_digest,
            &mut writer_files,
            &mut index,
            &mut stats,
        )?;
        stats.live_entries = index.len();
        stats.data_bytes = writer_files.data_end;

        let data_path = data_file_path(&writer_files.dir, &name);
        let data_reader = Arc::new(
            open_read_handle(&data_path)
                .with_context(|| format!("opening packfile reader {}", data_path.display()))?,
        );

        let active = Active {
            generation: writer_files.generation,
            dir: writer_files.dir.clone(),
            data_reader: Some(data_reader),
            index,
            data_end: writer_files.data_end,
        };
        let read_only = stats.unlink_failed || stats.kept_shards > 0 || stats.busy_shards > 0;
        let shared = Arc::new(Shared {
            room_poll: options.room_poll,
            ..Shared::new(
                root,
                name.clone(),
                scope_digest,
                options.max_queue_bytes,
                active,
                read_only,
            )
        });
        if read_only {
            if let Err(err) = writer_files.sync() {
                tracing::warn!(error = %err, name = %name, "packfile: syncing merged shards failed");
            }
            tracing::warn!(name = %name, root = %shared.root.display(), kept = stats.kept_shards, busy = stats.busy_shards, "packfile: a shard beside the pack was not merged or could not be removed, so this handle stays read-only");
            return Ok(Self {
                shared,
                open_stats: stats,
                writer: Mutex::new(None),
                _lock: None,
            });
        }

        let thread_name = options
            .writer_thread_name
            .unwrap_or_else(|| format!("velo-pack-{name}"));
        let writer_shared = Arc::clone(&shared);
        let before_batch = options.before_batch;
        let raw_handle = thread::Builder::new()
            .name(thread_name)
            .spawn(move || writer_loop(writer_shared, writer_files, before_batch))
            .context("spawning packfile writer thread")?;

        Ok(Self {
            shared,
            open_stats: stats,
            writer: Mutex::new(Some(raw_handle)),
            _lock: Some(lock),
        })
    }

    pub fn open_stats(&self) -> &OpenStats {
        &self.open_stats
    }

    /// Whether another handle or process holds `<name>.lock`, so this one only
    /// serves what is on disk and never truncates, merges, or appends.
    pub fn is_read_only(&self) -> bool {
        self.shared.read_only
    }

    /// Whether the writer hit an I/O error, after which no put is accepted or persisted.
    pub fn write_failed(&self) -> bool {
        self.shared.write_failed.load(Ordering::Relaxed)
    }

    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    pub fn name(&self) -> &str {
        &self.shared.name
    }

    pub fn scope_digest(&self) -> [u8; 32] {
        self.shared.scope_digest
    }

    /// Number of live indexed entries currently on disk (excluding unmerged pending deltas).
    pub fn len(&self) -> usize {
        self.shared
            .active
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .index
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dropped_puts(&self) -> u64 {
        self.shared.dropped_puts.load(Ordering::Relaxed)
    }

    pub fn written_records(&self) -> u64 {
        self.shared.written_records.load(Ordering::Relaxed)
    }

    pub fn written_bytes(&self) -> u64 {
        self.shared.written_bytes.load(Ordering::Relaxed)
    }

    pub fn corrupt_reads(&self) -> u64 {
        self.shared.corrupt_reads.load(Ordering::Relaxed)
    }

    /// O(1) in-memory membership check (includes pending writes and tombstones).
    pub fn contains(&self, lookup_key: &[u8; 32]) -> bool {
        {
            let waiting = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some((_, val)) = waiting.entries.get(lookup_key) {
                return matches!(val, PendingValue::Put(_));
            }
        }
        self.shared
            .active
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .index
            .contains_key(lookup_key)
    }

    /// Lock-free read of `key`. Never returns corrupt bytes; returns `None` on miss or corruption.
    pub fn get(&self, lookup_key: &[u8; 32]) -> Option<Vec<u8>> {
        match self.get_checked(lookup_key) {
            ReadOutcome::Hit(raw_bytes) => Some(raw_bytes),
            ReadOutcome::Miss | ReadOutcome::Corrupt | ReadOutcome::IoError => None,
        }
    }

    /// Lock-free read distinguishing `Miss` from `Corrupt`.
    pub fn get_checked(&self, lookup_key: &[u8; 32]) -> ReadOutcome {
        self.read_checked(lookup_key, None)
            .expect("unbounded packfile read")
    }

    /// Validate a persisted entry without updating the pack index or reading
    /// more than the payload budget. None means the lookup was deferred.
    pub fn get_persisted_bounded(
        &self,
        lookup_key: &[u8; 32],
        maximum_payload: usize,
    ) -> Option<ReadOutcome> {
        self.read_checked(lookup_key, Some(maximum_payload))
    }

    fn read_checked(
        &self,
        lookup_key: &[u8; 32],
        maximum_payload: Option<usize>,
    ) -> Option<ReadOutcome> {
        {
            let waiting = if maximum_payload.is_some() {
                self.shared.pending.try_lock().ok()?
            } else {
                self.shared
                    .pending
                    .lock()
                    .unwrap_or_else(|this_error| this_error.into_inner())
            };
            if let Some((_, value)) = waiting.entries.get(lookup_key) {
                if maximum_payload.is_some() {
                    return None;
                }
                return Some(match value {
                    PendingValue::Put(raw_bytes) => ReadOutcome::Hit(raw_bytes.to_vec()),
                    PendingValue::Tombstone => ReadOutcome::Miss,
                });
            }
        }

        let (reader, loc, generation) = {
            let active = if maximum_payload.is_some() {
                self.shared.active.try_read().ok()?
            } else {
                self.shared
                    .active
                    .read()
                    .unwrap_or_else(|this_error| this_error.into_inner())
            };
            let (Some(&loc), Some(reader)) =
                (active.index.get(lookup_key), active.data_reader.as_ref())
            else {
                return Some(ReadOutcome::Miss);
            };
            (Arc::clone(reader), loc, active.generation)
        };
        if maximum_payload.is_some_and(|maximum| loc.len as usize > maximum) {
            return None;
        }

        let corrupt = || {
            if maximum_payload.is_none() {
                self.evict_corrupt(lookup_key, loc, generation);
            }
            Some(ReadOutcome::Corrupt)
        };
        if loc.len as usize > MAX_PAYLOAD_LEN {
            return corrupt();
        }
        let total_length = DATA_RECORD_HEAD + loc.len as usize;
        let mut buffer = vec![0u8; total_length];
        match read_all_at(&reader, &mut buffer, loc.offset) {
            Ok(()) => {}
            Err(this_error) if this_error.kind() == io::ErrorKind::UnexpectedEof => {
                return corrupt();
            }
            Err(e) => {
                tracing::warn!(error = %e, name = %self.shared.name, "packfile: read failed, keeping the entry");
                return Some(ReadOutcome::IoError);
            }
        }

        let Some((magic, rec_key, payload_length, payload_crc)) =
            parse_data_head(&buffer[..DATA_RECORD_HEAD])
        else {
            return corrupt();
        };

        let payload = &buffer[DATA_RECORD_HEAD..];
        if magic != LIVE_RECORD_MAGIC
            || &rec_key != lookup_key
            || payload_length != loc.len
            || payload_crc != loc.crc
            || crc32(payload) != loc.crc
        {
            return corrupt();
        }

        buffer.drain(..DATA_RECORD_HEAD);
        Some(ReadOutcome::Hit(buffer))
    }

    fn evict_corrupt(&self, lookup_key: &[u8; 32], expected: EntryLoc, generation: u64) {
        self.shared.corrupt_reads.fetch_add(1, Ordering::Relaxed);
        let mut active = self
            .shared
            .active
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if active.generation == generation && active.index.get(lookup_key) == Some(&expected) {
            active.index.remove(lookup_key);
        }
    }

    /// Non-blocking enqueue for background persistence. Returns `false` if the
    /// bounded queue is full (or writer failed) and the entry was dropped.
    pub fn try_put(&self, lookup_key: [u8; 32], payload: Arc<[u8]>, replace: bool) -> bool {
        self.put_waiting(lookup_key, payload, replace, Duration::ZERO, || false)
    }

    /// Enqueues `payload` for background persistence, waiting up to `patience`
    /// for queue room while `may_wait` allows it. Returns `false` when the entry
    /// was not accepted (queue still full, writer failed, store closed or read-only).
    pub fn put_waiting(
        &self,
        lookup_key: [u8; 32],
        payload: Arc<[u8]>,
        replace: bool,
        patience: Duration,
        may_wait: impl Fn() -> bool,
    ) -> bool {
        self.put_waiting_with(
            lookup_key,
            payload.len(),
            || payload,
            replace,
            patience,
            may_wait,
        )
    }

    /// Copies borrowed bytes only after the writer admits the put.
    pub fn put_bytes_waiting(
        &self,
        lookup_key: [u8; 32],
        raw_bytes: &[u8],
        replace: bool,
        patience: Duration,
        may_wait: impl Fn() -> bool,
    ) -> bool {
        self.put_waiting_with(
            lookup_key,
            raw_bytes.len(),
            || Arc::from(raw_bytes),
            replace,
            patience,
            may_wait,
        )
    }

    fn put_waiting_with(
        &self,
        lookup_key: [u8; 32],
        length: usize,
        payload: impl FnOnce() -> Arc<[u8]>,
        replace: bool,
        patience: Duration,
        may_wait: impl Fn() -> bool,
    ) -> bool {
        if length > MAX_PAYLOAD_LEN {
            return self.drop_put();
        }
        let length = length as u64;
        let deadline = Instant::now() + patience;
        let mut registered = None;
        let mut waiting = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            if waiting.closed || self.shared.write_failed.load(Ordering::Relaxed) {
                return self.drop_put();
            }
            if !replace && self.has_entry(&waiting, &lookup_key) {
                return true;
            }
            if self.has_write_room(&waiting, length) {
                break;
            }
            let Some(left) = deadline
                .checked_duration_since(Instant::now())
                .filter(|item| !item.is_zero())
            else {
                return self.drop_put();
            };
            registered.get_or_insert_with(|| WaitingPut::register(&self.shared));
            if !may_wait() {
                return self.drop_put();
            }
            let (following, _) = self
                .shared
                .space
                .wait_timeout(waiting, left.min(self.shared.room_poll))
                .unwrap_or_else(|error| error.into_inner());
            waiting = following;
        }
        drop(registered);
        // Keep admission and publication under the same lock. Borrowed
        // payloads are copied here, after both queue limits are checked.
        self.enqueue_put(&mut waiting, lookup_key, payload(), replace);
        true
    }

    fn has_write_room(&self, waiting: &PendingState, length: u64) -> bool {
        waiting.queued_puts < MAX_QUEUED_PUTS
            && (waiting.queued_bytes == 0
                || waiting.queued_bytes.saturating_add(length) <= self.shared.max_queue_bytes)
    }

    fn drop_put(&self) -> bool {
        self.shared.dropped_puts.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn has_entry(&self, waiting: &PendingState, lookup_key: &[u8; 32]) -> bool {
        match waiting.entries.get(lookup_key) {
            Some((_, PendingValue::Put(_))) => true,
            Some((_, PendingValue::Tombstone)) => false,
            None => self
                .shared
                .active
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .index
                .contains_key(lookup_key),
        }
    }

    /// Blocking enqueue that waits for bounded queue room before accepting `payload`.
    pub fn put(&self, lookup_key: [u8; 32], payload: impl Into<Arc<[u8]>>) -> Result<()> {
        self.put_with_replace(lookup_key, payload.into(), true)
    }

    /// Blocking enqueue with explicit `replace` control.
    pub fn put_with_replace(
        &self,
        lookup_key: [u8; 32],
        payload: Arc<[u8]>,
        replace: bool,
    ) -> Result<()> {
        if payload.len() > MAX_PAYLOAD_LEN {
            bail!("packfile payload too large: {} bytes", payload.len());
        }
        if self.shared.read_only {
            bail!(
                "packfile store {} is open read-only: another handle owns it",
                self.shared.name
            );
        }
        if self.shared.write_failed.load(Ordering::Relaxed) {
            bail!("packfile writer is in a failed state");
        }
        let length = payload.len() as u64;
        let mut waiting = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while !waiting.closed
            && !self.shared.write_failed.load(Ordering::Relaxed)
            && !self.has_write_room(&waiting, length)
        {
            waiting = self
                .shared
                .space
                .wait(waiting)
                .unwrap_or_else(|error| error.into_inner());
        }
        if waiting.closed {
            bail!("packfile store is closed");
        }
        if self.shared.write_failed.load(Ordering::Relaxed) {
            bail!("packfile writer is in a failed state");
        }
        self.enqueue_put(&mut waiting, lookup_key, payload, replace);
        Ok(())
    }

    fn enqueue_put(
        &self,
        waiting: &mut PendingState,
        lookup_key: [u8; 32],
        payload: Arc<[u8]>,
        replace: bool,
    ) {
        let sequence = waiting.next_seq;
        waiting.next_seq += 1;
        waiting.queued_bytes = waiting.queued_bytes.saturating_add(payload.len() as u64);
        waiting.queued_puts += 1;
        waiting.entries.insert(
            lookup_key,
            (sequence, PendingValue::Put(Arc::clone(&payload))),
        );
        waiting.queue.push_back(WriteOp::Put {
            seq: sequence,
            key: lookup_key,
            payload,
            replace,
        });
        self.shared.wake.notify_one();
    }

    /// Appends a tombstone for `key`, making it immediately invisible to reads and persistent across restarts.
    pub fn delete(&self, lookup_key: [u8; 32]) {
        let mut waiting = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if waiting.closed {
            return;
        }
        if !self.has_entry(&waiting, &lookup_key) {
            return;
        }
        let failed = self.shared.write_failed.load(Ordering::Relaxed);
        let sequence = waiting.next_seq;
        waiting.next_seq += 1;
        waiting
            .entries
            .insert(lookup_key, (sequence, PendingValue::Tombstone));
        if failed {
            return;
        }
        waiting.queue.push_back(WriteOp::Delete {
            seq: sequence,
            key: lookup_key,
        });
        self.shared.wake.notify_one();
    }

    /// Waits until all writes queued prior to this call are persisted to `.data` and `.index`.
    pub fn flush(&self) -> Result<()> {
        let target = {
            let mut waiting = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if waiting.closed {
                return Ok(());
            }
            let sequence = waiting.next_seq;
            waiting.next_seq += 1;
            waiting.queue.push_back(WriteOp::Flush { seq: sequence });
            self.shared.wake.notify_one();
            sequence
        };
        let mut waiting = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while !waiting.closed && waiting.flushed_seq < target {
            waiting = self
                .shared
                .flushed
                .wait(waiting)
                .unwrap_or_else(|error| error.into_inner());
        }
        if self.shared.write_failed.load(Ordering::Relaxed) {
            bail!("packfile writer encountered an I/O error during flush");
        }
        Ok(())
    }

    /// Flushes this handle's queued writes, then writes a standalone `<name>.data` and
    /// `<name>.index` pair into `dst_dir` holding every live entry, whichever generation is active.
    pub fn export_snapshot_to(&self, target_folder: &Path) -> Result<()> {
        ensure!(
            !self.is_read_only(),
            "{} is open read-only, so it may lack writes held by its owner",
            self.shared.root.display()
        );
        self.flush()?;
        let (reader, data_end, entries) = {
            let active = self
                .shared
                .active
                .read()
                .unwrap_or_else(|error| error.into_inner());
            let reader = active.data_reader.clone();
            let entries: Vec<([u8; 32], EntryLoc)> =
                active.index.iter().map(|(k, v)| (*k, *v)).collect();
            (reader, active.data_end, entries)
        };
        fs::create_dir_all(target_folder)
            .with_context(|| format!("creating {}", target_folder.display()))?;
        let name = &self.shared.name;
        let create = |file_path: PathBuf| {
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&file_path)
                .with_context(|| format!("creating {}", file_path.display()))
        };
        let payload = create(data_file_path(target_folder, name))?;
        let mut chunk = vec![0u8; MERGE_CHUNK_BYTES];
        let mut file_header_length = FILE_HEADER_LEN;
        write_all_at(
            &payload,
            &encode_file_header(DATA_MAGIC, self.shared.scope_digest),
            0,
        )?;
        while let Some(reader) = reader.as_ref().filter(|_| file_header_length < data_end) {
            let take = usize::try_from(data_end - file_header_length)
                .map_or(chunk.len(), |left| left.min(chunk.len()));
            read_all_at(&reader, &mut chunk[..take], file_header_length)?;
            write_all_at(&payload, &chunk[..take], file_header_length)?;
            file_header_length += take as u64;
        }
        payload.sync_all()?;
        let index = create(index_file_path(target_folder, name))?;
        let mut output =
            Vec::with_capacity(FILE_HEADER_LEN as usize + entries.len() * INDEX_RECORD_LEN);
        output.extend_from_slice(&encode_file_header(INDEX_MAGIC, self.shared.scope_digest));
        for (lookup_key, loc) in &entries {
            output.extend_from_slice(&encode_index_record(
                lookup_key, loc.offset, loc.len, loc.crc,
            ));
        }
        write_all_at(&index, &output, 0)?;
        index.sync_all()?;
        sync_dir(target_folder);
        Ok(())
    }

    /// Bounded flush waiting up to `timeout`. Returns `Ok(true)` if flushed within `timeout`,
    /// `Ok(false)` on timeout, and an error once the writer has failed, as [`Self::flush`] does.
    pub fn flush_timeout(&self, timeout: Duration) -> Result<bool> {
        let target = {
            let mut waiting = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if self.shared.write_failed.load(Ordering::Relaxed) {
                bail!("packfile writer is in a failed state");
            }
            if waiting.closed {
                return Ok(true);
            }
            let sequence = waiting.next_seq;
            waiting.next_seq += 1;
            waiting.queue.push_back(WriteOp::Flush { seq: sequence });
            self.shared.wake.notify_one();
            sequence
        };
        let deadline = Instant::now() + timeout;
        let mut waiting = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while !waiting.closed && waiting.flushed_seq < target {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(false);
            };
            let (following, _) = self
                .shared
                .flushed
                .wait_timeout(waiting, left)
                .unwrap_or_else(|error| error.into_inner());
            waiting = following;
        }
        if self.shared.write_failed.load(Ordering::Relaxed) {
            bail!("packfile writer encountered an I/O error during flush");
        }
        Ok(waiting.flushed_seq >= target)
    }

    /// Rewrites all live entries into a new `generation-N` directory, calls `sync_all`,
    /// verifies every compacted record, and atomically switches active readers to the new generation.
    pub fn compact(&self) -> Result<CompactStats> {
        if self.shared.read_only {
            bail!(
                "packfile store {} is open read-only: another handle owns it",
                self.shared.name
            );
        }
        let (tx, rx) = mpsc::channel();
        {
            let mut waiting = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if waiting.closed {
                bail!("packfile store is closed");
            }
            waiting.queue.push_back(WriteOp::Compact { reply: tx });
            self.shared.wake.notify_one();
        }
        rx.recv()
            .map_err(|_| anyhow!("packfile writer exited before compaction completed"))?
    }
}

impl Drop for PackfileStore {
    fn drop(&mut self) {
        {
            let mut waiting = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            waiting.closed = true;
            self.shared.wake.notify_all();
            self.shared.space.notify_all();
            self.shared.flushed.notify_all();
        }
        if let Some(raw_handle) = self
            .writer
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = raw_handle.join();
        }
    }
}

/// Per-process append-only shard writer (`<name>.shard-<pid>.bin`) for multi-process precompile.
pub struct PackfileShardWriter {
    path: PathBuf,
    file: File,
    buf: Vec<u8>,
    records: usize,
}

impl PackfileShardWriter {
    /// Creates `<dir>/<name>.shard-<pid>.bin` with a validated shard header.
    pub fn create(
        folder: impl AsRef<Path>,
        name: &str,
        scope_digest: [u8; 32],
        pid: u32,
    ) -> Result<Self> {
        Self::create_tagged(folder, name, scope_digest, &pid.to_string())
    }

    /// Creates `<dir>/<name>.shard-<tag>.bin`, failing if that file exists, and keeps it locked
    /// until [`Self::finish`] so no merge reads a shard that is still being written.
    pub fn create_tagged(
        folder: impl AsRef<Path>,
        name: &str,
        scope_digest: [u8; 32],
        marker: &str,
    ) -> Result<Self> {
        if marker.is_empty()
            || !marker
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            bail!("shard tag {marker:?} must be ASCII letters, digits and dashes");
        }
        let folder = folder.as_ref();
        fs::create_dir_all(folder)
            .with_context(|| format!("creating shard dir {}", folder.display()))?;
        let file_path = folder.join(format!("{name}.shard-{marker}.bin"));
        if file_path
            .try_exists()
            .with_context(|| format!("checking shard {}", file_path.display()))?
        {
            bail!("shard {} already exists", file_path.display());
        }
        let creating = folder.join(format!(".creating-{name}.shard-{marker}.tmp"));
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&creating)
            .with_context(|| format!("creating shard {}", creating.display()))?;
        if let Err(error) = publish_locked_shard(&mut file, &creating, &file_path, scope_digest) {
            drop(file);
            let _ = fs::remove_file(&creating);
            return Err(error);
        }
        Ok(Self {
            path: file_path,
            file,
            buf: Vec::with_capacity(64 << 10),
            records: 0,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn records(&self) -> usize {
        self.records
    }

    /// Appends a live record to the shard.
    pub fn append(&mut self, lookup_key: [u8; 32], payload: &[u8]) -> Result<()> {
        if payload.len() > MAX_PAYLOAD_LEN {
            bail!("shard payload too large: {} bytes", payload.len());
        }
        let crc = crc32(payload);
        let head = encode_data_head(LIVE_RECORD_MAGIC, &lookup_key, payload.len() as u32, crc);
        self.buf.clear();
        self.buf.reserve(DATA_RECORD_HEAD + payload.len());
        self.buf.extend_from_slice(&head);
        self.buf.extend_from_slice(payload);
        self.file.write_all(&self.buf)?;
        self.records += 1;
        Ok(())
    }

    /// Appends a tombstone record to the shard.
    pub fn delete(&mut self, lookup_key: [u8; 32]) -> Result<()> {
        let head = encode_data_head(TOMBSTONE_RECORD_MAGIC, &lookup_key, 0, 0);
        self.file.write_all(&head)?;
        self.records += 1;
        Ok(())
    }

    /// Syncs and closes the shard so it is ready for [`PackfileStore::open`] to merge.
    pub fn finish(self) -> Result<PathBuf> {
        self.file.sync_all()?;
        Ok(self.path)
    }
}

fn publish_locked_shard(
    file: &mut File,
    creating: &Path,
    file_path: &Path,
    scope_digest: [u8; 32],
) -> Result<()> {
    file.lock()
        .with_context(|| format!("locking shard {}", creating.display()))?;
    file.write_all(&encode_file_header(SHARD_MAGIC, scope_digest))?;
    file.sync_data()?;
    #[cfg(test)]
    faults::shard_unpublished(creating);
    if file_path
        .try_exists()
        .with_context(|| format!("checking shard {}", file_path.display()))?
    {
        bail!("shard {} already exists", file_path.display());
    }
    fs::rename(creating, file_path).with_context(|| {
        format!(
            "publishing shard {} as {}",
            creating.display(),
            file_path.display()
        )
    })
}

struct WriterFiles {
    generation: u64,
    dir: PathBuf,
    data: File,
    index: File,
    data_end: u64,
    index_end: u64,
    index_pending: Vec<u8>,
}

impl WriterFiles {
    fn new(
        generation: u64,
        folder: &Path,
        file: File,
        index: File,
        data_end: u64,
        index_end: u64,
    ) -> Self {
        Self {
            generation,
            dir: folder.to_path_buf(),
            data: file,
            index,
            data_end,
            index_end,
            index_pending: Vec::new(),
        }
    }

    fn sync(&mut self) -> io::Result<()> {
        self.data.sync_data()?;
        #[cfg(test)]
        faults::event("data-sync");
        if !self.index_pending.is_empty() {
            #[cfg(test)]
            faults::event("index-write");
            write_all_at(&self.index, &self.index_pending, self.index_end)?;
            self.index_end += self.index_pending.len() as u64;
            self.index_pending.clear();
        }
        self.index.sync_data()
    }

    fn stage_index(&mut self, records: &[u8]) -> io::Result<()> {
        self.index_pending.extend_from_slice(records);
        if self.index_pending.len() >= INDEX_COMMIT_BYTES {
            self.sync()?;
        }
        Ok(())
    }
}

fn writer_loop(shared: Arc<Shared>, mut files: WriterFiles, before_batch: Option<WriterHook>) {
    let mut data_buffer: Vec<u8> = Vec::with_capacity(64 << 10);
    let mut index_buffer: Vec<u8> = Vec::with_capacity(INDEX_RECORD_LEN * WRITER_BATCH_OPS);
    let mut batch: Vec<WriteOp> = Vec::with_capacity(WRITER_BATCH_OPS);

    loop {
        batch.clear();
        let mut flush_target = 0u64;
        let mut compact_request = None;
        let shutting_down;

        {
            let mut waiting = shared
                .pending
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner());
            while waiting.queue.is_empty() && !waiting.closed {
                waiting = shared
                    .wake
                    .wait(waiting)
                    .unwrap_or_else(|this_error| this_error.into_inner());
            }
            shutting_down = waiting.closed && waiting.queue.is_empty();
            let mut batch_bytes = 0usize;
            while let Some(operation) = waiting.queue.pop_front() {
                match operation {
                    WriteOp::Flush { seq: sequence } => {
                        flush_target = flush_target.max(sequence);
                        if batch.len() >= WRITER_BATCH_OPS {
                            break;
                        }
                    }
                    WriteOp::Compact { reply } => {
                        compact_request = Some(reply);
                        break;
                    }
                    WriteOp::Put {
                        seq: sequence,
                        key: lookup_key,
                        payload,
                        replace,
                    } => {
                        batch_bytes = batch_bytes.saturating_add(payload.len());
                        batch.push(WriteOp::Put {
                            seq: sequence,
                            key: lookup_key,
                            payload,
                            replace,
                        });
                        if batch.len() >= WRITER_BATCH_OPS || batch_bytes >= WRITER_BATCH_BYTES {
                            break;
                        }
                    }
                    WriteOp::Delete {
                        seq: sequence,
                        key: lookup_key,
                    } => {
                        batch.push(WriteOp::Delete {
                            seq: sequence,
                            key: lookup_key,
                        });
                        if batch.len() >= WRITER_BATCH_OPS {
                            break;
                        }
                    }
                }
            }
        }

        if shutting_down {
            if let Err(err) = files.sync() {
                tracing::warn!(error = %err, name = %shared.name, "packfile: sync at close failed");
            }
            break;
        }

        if !batch.is_empty() {
            if shared.write_failed.load(Ordering::Relaxed) {
                hold_unwritten(&shared, &batch);
            } else {
                if let Some(hook) = &before_batch {
                    (hook.0)();
                }
                apply_batch(
                    &shared,
                    &mut files,
                    &batch,
                    &mut data_buffer,
                    &mut index_buffer,
                );
            }
        }

        if flush_target > 0 {
            if let Err(err) = files.sync() {
                tracing::warn!(error = %err, name = %shared.name, "packfile: sync failed");
                shared.write_failed.store(true, Ordering::Relaxed);
            }
            let mut waiting = shared
                .pending
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner());
            waiting.flushed_seq = waiting.flushed_seq.max(flush_target);
            shared.flushed.notify_all();
        }

        if let Some(reply) = compact_request {
            let resource = if shared.write_failed.load(Ordering::Relaxed) {
                Err(anyhow!("packfile writer is in a failed state"))
            } else {
                run_compaction(&shared, &mut files)
            };
            let _ = reply.send(resource);
        }
    }
}

fn hold_unwritten(shared: &Shared, batch: &[WriteOp]) {
    let mut released_bytes = 0u64;
    let mut released_puts = 0usize;
    for operation in batch {
        if let WriteOp::Put { payload, .. } = operation {
            released_bytes += payload.len() as u64;
            released_puts += 1;
        }
    }
    let mut waiting = shared
        .pending
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    waiting.queued_bytes = waiting.queued_bytes.saturating_sub(released_bytes);
    waiting.queued_puts = waiting.queued_puts.saturating_sub(released_puts);
    shared.space.notify_all();
}

fn apply_batch(
    shared: &Shared,
    files: &mut WriterFiles,
    batch: &[WriteOp],
    data_buffer: &mut Vec<u8>,
    index_buffer: &mut Vec<u8>,
) {
    data_buffer.clear();
    index_buffer.clear();

    let mut staged_updates: Vec<([u8; 32], Option<EntryLoc>)> = Vec::with_capacity(batch.len());
    let mut cursor = files.data_end;
    let mut released_bytes = 0u64;
    let mut released_puts = 0usize;
    let mut written_count = 0u64;

    {
        let active = shared
            .active
            .read()
            .unwrap_or_else(|this_error| this_error.into_inner());
        let mut present: HashMap<[u8; 32], bool, BuildHasherDefault<KeyHasher>> =
            HashMap::default();
        for operation in batch {
            match operation {
                WriteOp::Put {
                    key: lookup_key,
                    payload,
                    replace,
                    ..
                } => {
                    released_bytes = released_bytes.saturating_add(payload.len() as u64);
                    released_puts += 1;
                    let exists = present
                        .get(lookup_key)
                        .copied()
                        .unwrap_or_else(|| active.index.contains_key(lookup_key));
                    if !replace && exists {
                        continue;
                    }
                    present.insert(*lookup_key, true);
                    let crc = crc32(payload);
                    let length = payload.len() as u32;
                    let head = encode_data_head(LIVE_RECORD_MAGIC, lookup_key, length, crc);
                    data_buffer.extend_from_slice(&head);
                    data_buffer.extend_from_slice(payload);
                    let loc = EntryLoc {
                        offset: cursor,
                        len: length,
                        crc,
                    };
                    let index_rec = encode_index_record(lookup_key, cursor, length, crc);
                    index_buffer.extend_from_slice(&index_rec);
                    cursor = cursor.saturating_add(loc.record_len());
                    staged_updates.push((*lookup_key, Some(loc)));
                    written_count += 1;
                }
                WriteOp::Delete {
                    key: lookup_key, ..
                } => {
                    present.insert(*lookup_key, false);
                    let head = encode_data_head(TOMBSTONE_RECORD_MAGIC, lookup_key, 0, 0);
                    data_buffer.extend_from_slice(&head);
                    let index_rec = encode_index_record(lookup_key, cursor, TOMBSTONE_INDEX_LEN, 0);
                    index_buffer.extend_from_slice(&index_rec);
                    cursor = cursor.saturating_add(DATA_RECORD_HEAD as u64);
                    staged_updates.push((*lookup_key, None));
                    written_count += 1;
                }
                WriteOp::Flush { .. } | WriteOp::Compact { .. } => {}
            }
        }
    }

    let io_ok = if !data_buffer.is_empty() {
        #[cfg(test)]
        faults::event("data-write");
        write_all_at(&files.data, data_buffer, files.data_end)
    } else {
        Ok(())
    };

    let unwritten = io_ok.is_err();
    match io_ok {
        Ok(()) => {
            if !data_buffer.is_empty() {
                files.data_end = cursor;
                if let Err(err) = files.stage_index(index_buffer) {
                    tracing::warn!(error = %err, name = %shared.name, "packfile: index commit failed");
                    shared.write_failed.store(true, Ordering::Relaxed);
                }
                shared
                    .written_records
                    .fetch_add(written_count, Ordering::Relaxed);
                shared.written_bytes.fetch_add(
                    (data_buffer.len() + index_buffer.len()) as u64,
                    Ordering::Relaxed,
                );

                let mut active = shared
                    .active
                    .write()
                    .unwrap_or_else(|this_error| this_error.into_inner());
                for (lookup_key, loc) in staged_updates {
                    match loc {
                        Some(loc) => {
                            active.index.insert(lookup_key, loc);
                        }
                        None => {
                            active.index.remove(&lookup_key);
                        }
                    }
                }
                active.data_end = files.data_end;
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, name = %shared.name, "packfile: write failed, keeping its records in memory");
            shared.write_failed.store(true, Ordering::Relaxed);
        }
    }

    let mut waiting = shared
        .pending
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    waiting.queued_bytes = waiting.queued_bytes.saturating_sub(released_bytes);
    waiting.queued_puts = waiting.queued_puts.saturating_sub(released_puts);
    let settled: &[WriteOp] = if unwritten { &[] } else { batch };
    for operation in settled {
        let (lookup_key, sequence) = match operation {
            WriteOp::Put {
                seq: sequence,
                key: lookup_key,
                ..
            }
            | WriteOp::Delete {
                seq: sequence,
                key: lookup_key,
            } => (lookup_key, *sequence),
            _ => continue,
        };
        if waiting
            .entries
            .get(lookup_key)
            .is_some_and(|(s, _)| *s == sequence)
        {
            waiting.entries.remove(lookup_key);
        }
    }
    shared.space.notify_all();
}

fn run_compaction(shared: &Shared, files: &mut WriterFiles) -> Result<CompactStats> {
    files.sync()?;

    let old_data_bytes = files.data_end;
    let next_gen = files
        .generation
        .checked_add(1)
        .ok_or_else(|| anyhow!("packfile generation overflow"))?;
    let gen_folder = generation_dir(&shared.root, &shared.name, next_gen);
    if gen_folder.exists() {
        let _ = fs::remove_dir_all(&gen_folder);
    }
    fs::create_dir_all(&gen_folder)?;
    let incomplete = gen_folder.join(COMPACT_INCOMPLETE);
    let compacted = File::create(&incomplete)
        .map_err(anyhow::Error::from)
        .and_then(|_| write_compacted(shared, &gen_folder, next_gen))
        .and_then(|compacted| {
            fs::remove_file(&incomplete)?;
            Ok(compacted)
        });
    let (new_files, new_map, new_reader) = match compacted {
        Ok(compacted) => compacted,
        Err(error) => {
            let _ = fs::remove_dir_all(&gen_folder);
            return Err(error);
        }
    };
    let new_data_end = new_files.data_end;

    {
        let mut active = shared
            .active
            .write()
            .unwrap_or_else(|error| error.into_inner());
        active.generation = next_gen;
        active.dir = gen_folder.clone();
        active.data_reader = Some(new_reader);
        active.index = new_map.clone();
        active.data_end = new_data_end;
    }

    *files = new_files;

    Ok(CompactStats {
        generation: next_gen,
        live_entries: new_map.len(),
        old_data_bytes,
        new_data_bytes: new_data_end,
        dead_bytes_reclaimed: old_data_bytes.saturating_sub(new_data_end),
    })
}

fn write_compacted(
    shared: &Shared,
    gen_folder: &Path,
    generation: u64,
) -> Result<(WriterFiles, IndexMap, Arc<File>)> {
    let (old_reader, mut alive): (Arc<File>, Vec<([u8; 32], EntryLoc)>) = {
        let active = shared
            .active
            .read()
            .unwrap_or_else(|error| error.into_inner());
        let entries = active.index.iter().map(|(&k, &v)| (k, v)).collect();
        let reader = active
            .data_reader
            .clone()
            .ok_or_else(|| anyhow!("packfile writer has no data reader"))?;
        (reader, entries)
    };
    alive.sort_unstable_by_key(|(_, loc)| loc.offset);

    let new_data_path = data_file_path(gen_folder, &shared.name);
    let new_index_path = index_file_path(gen_folder, &shared.name);
    let new_data = open_rw_handle(&new_data_path)?;
    let new_index = open_rw_handle(&new_index_path)?;

    write_all_at(
        &new_data,
        &encode_file_header(DATA_MAGIC, shared.scope_digest),
        0,
    )?;

    let mut new_data_end = FILE_HEADER_LEN;
    let mut new_map = IndexMap::with_capacity_and_hasher(alive.len(), Default::default());
    let mut index_out =
        Vec::with_capacity(FILE_HEADER_LEN as usize + alive.len() * INDEX_RECORD_LEN);
    index_out.extend_from_slice(&encode_file_header(INDEX_MAGIC, shared.scope_digest));
    let mut copy_buffer = Vec::new();

    for (lookup_key, old_loc) in &alive {
        let total = DATA_RECORD_HEAD + old_loc.len as usize;
        copy_buffer.resize(total, 0);
        read_all_at(&old_reader, &mut copy_buffer, old_loc.offset).with_context(|| {
            format!(
                "reading the live record at {} for compaction",
                old_loc.offset
            )
        })?;
        let intact = parse_data_head(&copy_buffer[..DATA_RECORD_HEAD]).is_some_and(
            |(magic, rec_key, plen, pcrc)| {
                magic == LIVE_RECORD_MAGIC
                    && &rec_key == lookup_key
                    && plen == old_loc.len
                    && pcrc == old_loc.crc
                    && crc32(&copy_buffer[DATA_RECORD_HEAD..]) == old_loc.crc
            },
        );
        if !intact {
            bail!(
                "the live record at {} does not validate, compaction aborted",
                old_loc.offset
            );
        }
        #[cfg(test)]
        faults::event("data-write");
        write_all_at(&new_data, &copy_buffer, new_data_end)?;
        index_out.extend_from_slice(&encode_index_record(
            lookup_key,
            new_data_end,
            old_loc.len,
            old_loc.crc,
        ));
        new_map.insert(
            *lookup_key,
            EntryLoc {
                offset: new_data_end,
                len: old_loc.len,
                crc: old_loc.crc,
            },
        );
        new_data_end = new_data_end.saturating_add(total as u64);
    }

    new_data.sync_all()?;
    #[cfg(test)]
    faults::event("data-sync");
    #[cfg(test)]
    faults::event("index-write");
    write_all_at(&new_index, &index_out, 0)?;
    new_index.sync_all()?;
    let new_index_end = index_out.len() as u64;

    if new_map.len() != alive.len() {
        bail!(
            "compaction kept {} of {} live records",
            new_map.len(),
            alive.len()
        );
    }
    verify_compacted_files(&new_data, &new_index, shared.scope_digest, &new_map)
        .context("packfile verify-after-compact failed")?;

    let new_reader = Arc::new(open_read_handle(&new_data_path)?);
    let files = WriterFiles::new(
        generation,
        gen_folder,
        new_data,
        new_index,
        new_data_end,
        new_index_end,
    );
    Ok((files, new_map, new_reader))
}

fn verify_compacted_files(
    file: &File,
    index: &File,
    scope_digest: [u8; 32],
    expected: &IndexMap,
) -> Result<()> {
    let mut hdr = [0u8; FILE_HEADER_LEN as usize];
    read_all_at(file, &mut hdr, 0)?;
    if hdr != encode_file_header(DATA_MAGIC, scope_digest) {
        bail!("compacted data header mismatch");
    }
    read_all_at(index, &mut hdr, 0)?;
    if hdr != encode_file_header(INDEX_MAGIC, scope_digest) {
        bail!("compacted index header mismatch");
    }

    let index_length = index.metadata()?.len();
    let expected_index_length = FILE_HEADER_LEN + (expected.len() * INDEX_RECORD_LEN) as u64;
    if index_length != expected_index_length {
        bail!(
            "compacted index length mismatch: got {index_length}, expected {expected_index_length}"
        );
    }

    let mut rec = [0u8; INDEX_RECORD_LEN];
    let mut buffer = Vec::new();
    let mut visited = 0usize;
    let mut file_header_length = FILE_HEADER_LEN;
    while file_header_length < index_length {
        read_all_at(index, &mut rec, file_header_length)?;
        let (lookup_key, displacement, len, crc) = parse_index_record(&rec)
            .ok_or_else(|| anyhow!("corrupt compacted index record at {file_header_length}"))?;
        let Some(&exp) = expected.get(&lookup_key) else {
            bail!("unexpected key in compacted index");
        };
        if exp.offset != displacement || exp.len != len || exp.crc != crc {
            bail!("compacted index entry mismatch for key");
        }
        let total = DATA_RECORD_HEAD + len as usize;
        buffer.resize(total, 0);
        read_all_at(file, &mut buffer, displacement)?;
        let (magic, rec_key, plen, pcrc) = parse_data_head(&buffer[..DATA_RECORD_HEAD])
            .ok_or_else(|| anyhow!("corrupt compacted data header at {displacement}"))?;
        if magic != LIVE_RECORD_MAGIC
            || rec_key != lookup_key
            || plen != len
            || pcrc != crc
            || crc32(&buffer[DATA_RECORD_HEAD..]) != crc
        {
            bail!("corrupt compacted data payload at {displacement}");
        }
        visited += 1;
        file_header_length += INDEX_RECORD_LEN as u64;
    }
    if visited != expected.len() {
        bail!("compacted record count mismatch");
    }
    Ok(())
}

fn acquire_lock(root: &Path, name: &str) -> Option<File> {
    let path = root.join(format!("{name}.lock"));
    let file = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(error = %err, path = %path.display(), "packfile: lock file unavailable, opening read-only");
            return None;
        }
    };
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(err)) => {
            tracing::warn!(error = %err, path = %path.display(), "packfile: lock failed, opening read-only");
            None
        }
    }
}

fn load_read_only(root: &Path, name: &str, scope_digest: [u8; 32]) -> (Active, OpenStats) {
    match find_read_only(root, name, scope_digest) {
        Ok(Some(located)) => located,
        Ok(None) => (empty_active(root), OpenStats::default()),
        Err(err) => {
            tracing::warn!(error = %err, root = %root.display(), name, "packfile: read-only open failed, serving nothing");
            (empty_active(root), OpenStats::default())
        }
    }
}

fn empty_active(root: &Path) -> Active {
    Active {
        generation: 0,
        dir: root.to_path_buf(),
        data_reader: None,
        index: IndexMap::default(),
        data_end: FILE_HEADER_LEN,
    }
}

fn find_read_only(
    root: &Path,
    name: &str,
    scope_digest: [u8; 32],
) -> io::Result<Option<(Active, OpenStats)>> {
    for (generation, folder) in list_generations(root, name)? {
        if folder.join(COMPACT_INCOMPLETE).try_exists()? {
            continue;
        }
        if let Some(located) = read_pair(&folder, name, scope_digest, generation)? {
            return Ok(Some(located));
        }
    }
    read_pair(root, name, scope_digest, 0)
}

fn read_pair(
    folder: &Path,
    name: &str,
    scope_digest: [u8; 32],
    generation: u64,
) -> io::Result<Option<(Active, OpenStats)>> {
    let payload = match open_read_handle(&data_file_path(folder, name)) {
        Ok(payload) => payload,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let data_length = payload.metadata()?.len();
    if !header_matches(
        &payload,
        data_length,
        &encode_file_header(DATA_MAGIC, scope_digest),
    )? {
        return Ok(None);
    }
    let loaded = open_read_handle(&index_file_path(folder, name))
        .ok()
        .and_then(|index| {
            let index_length = index.metadata().ok()?.len();
            if !header_matches(
                &index,
                index_length,
                &encode_file_header(INDEX_MAGIC, scope_digest),
            )
            .ok()?
            {
                return None;
            }
            try_load_index(&index, index_length, data_length)
                .ok()
                .flatten()
        });
    let mut statistics = OpenStats {
        generation,
        ..Default::default()
    };
    let (mut mapping, origin) = match loaded {
        Some((mapping, data_end, _)) => (mapping, data_end),
        None => {
            statistics.rebuilt_index = true;
            (IndexMap::default(), FILE_HEADER_LEN)
        }
    };
    let data_end = scan_data(&payload, origin, data_length, &mut mapping, &mut |_| Ok(()))?;
    statistics.live_entries = mapping.len();
    statistics.data_bytes = data_end;
    let active = Active {
        generation,
        dir: folder.to_path_buf(),
        data_reader: Some(Arc::new(payload)),
        index: mapping,
        data_end,
    };
    Ok(Some((active, statistics)))
}

fn header_matches(
    file: &File,
    length: u64,
    expected: &[u8; FILE_HEADER_LEN as usize],
) -> io::Result<bool> {
    let mut located = [0u8; FILE_HEADER_LEN as usize];
    Ok(length >= FILE_HEADER_LEN && read_or_torn(file, &mut located, 0)? && &located == expected)
}

fn read_or_torn(file: &File, buffer: &mut [u8], displacement: u64) -> io::Result<bool> {
    match read_all_at(file, buffer, displacement) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

type Opened = (WriterFiles, IndexMap, OpenStats);

fn open_or_recover(root: &Path, name: &str, scope_digest: [u8; 32]) -> Result<Opened> {
    let gens = list_generations(root, name)
        .with_context(|| format!("listing packfile generations in {}", root.display()))?;
    remove_stale_rebuilds(root, name);
    let mut unusable = Vec::new();
    for (gen_number, gen_folder) in &gens {
        let incomplete = gen_folder
            .join(COMPACT_INCOMPLETE)
            .try_exists()
            .with_context(|| format!("checking {}", gen_folder.display()))?;
        if incomplete {
            let _ = fs::remove_dir_all(gen_folder);
            continue;
        }
        remove_stale_rebuilds(gen_folder, name);
        let opened = open_pair(gen_folder, name, scope_digest, *gen_number, false)
            .with_context(|| format!("opening packfile generation {}", gen_folder.display()))?;
        match opened {
            Some(opened) => {
                remove_generations(&gens, |number| {
                    number < *gen_number || unusable.contains(&number)
                });
                let _ = fs::remove_file(data_file_path(root, name));
                let _ = fs::remove_file(index_file_path(root, name));
                return Ok(opened);
            }
            None => unusable.push(*gen_number),
        }
    }

    let opened = open_pair(root, name, scope_digest, 0, true)?.ok_or_else(|| {
        anyhow!(
            "packfile root pair in {} could not be created",
            root.display()
        )
    })?;
    remove_generations(&gens, |number| unusable.contains(&number));
    Ok(opened)
}

fn rebuild_prefix(name: &str) -> String {
    format!("{name}.index.rebuild.")
}

fn remove_stale_rebuilds(folder: &Path, name: &str) {
    let prefix = rebuild_prefix(name);
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for record in entries.flatten() {
        if record
            .file_name()
            .to_str()
            .is_some_and(|contents| contents.starts_with(&prefix))
        {
            let _ = fs::remove_file(record.path());
        }
    }
}

fn open_pair(
    folder: &Path,
    name: &str,
    scope_digest: [u8; 32],
    generation: u64,
    create_if_missing: bool,
) -> Result<Option<Opened>> {
    let data_path = data_file_path(folder, name);
    let index_path = index_file_path(folder, name);

    let data_existed = match fs::metadata(&data_path) {
        Ok(meta) => meta.len() > 0,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", data_path.display()));
        }
    };
    if !create_if_missing && !data_existed {
        return Ok(None);
    }

    let payload =
        open_rw_handle(&data_path).with_context(|| format!("opening {}", data_path.display()))?;

    let expected_data_header = encode_file_header(DATA_MAGIC, scope_digest);
    let expected_index_header = encode_file_header(INDEX_MAGIC, scope_digest);

    let data_length = payload.metadata()?.len();
    let mut statistics = OpenStats {
        generation,
        ..Default::default()
    };

    if !header_matches(&payload, data_length, &expected_data_header)? {
        if !create_if_missing {
            return Ok(None);
        }
        statistics.scope_reset = data_existed;
        let index = open_rw_handle(&index_path)?;
        payload.set_len(0)?;
        index.set_len(0)?;
        write_all_at(&payload, &expected_data_header, 0)?;
        payload.sync_data()?;
        write_all_at(&index, &expected_index_header, 0)?;
        index.sync_data()?;
        let files = WriterFiles::new(
            generation,
            folder,
            payload,
            index,
            FILE_HEADER_LEN,
            FILE_HEADER_LEN,
        );
        return Ok(Some((files, IndexMap::default(), statistics)));
    }

    let index =
        open_rw_handle(&index_path).with_context(|| format!("opening {}", index_path.display()))?;
    let index_length = index.metadata()?.len();
    let loaded = if header_matches(&index, index_length, &expected_index_header)? {
        try_load_index(&index, index_length, data_length)?
    } else {
        None
    };
    if let Some((mut mapping, indexed_end, valid_index_end)) = loaded {
        if index_length > valid_index_end {
            statistics.truncated_index_bytes = index_length - valid_index_end;
            index.set_len(valid_index_end)?;
        }
        if data_length > indexed_end {
            payload.sync_data()?;
        }
        let mut index_end = valid_index_end;
        let data_end = scan_data(
            &payload,
            indexed_end,
            data_length,
            &mut mapping,
            &mut |records| {
                write_all_at(&index, records, index_end)?;
                index_end += records.len() as u64;
                Ok(())
            },
        )?;
        if data_length > data_end {
            statistics.truncated_data_bytes = data_length - data_end;
            payload.set_len(data_end)?;
        }
        let files = WriterFiles::new(generation, folder, payload, index, data_end, index_end);
        return Ok(Some((files, mapping, statistics)));
    }
    drop(index);

    statistics.rebuilt_index = true;
    payload.sync_data()?;
    let (mapping, data_end) =
        rebuild_index_file(folder, name, &payload, data_length, scope_digest)?;
    if data_length > data_end {
        statistics.truncated_data_bytes = data_length - data_end;
        payload.set_len(data_end)?;
    }
    let index = open_rw_handle(&index_path)?;
    let index_end = index.metadata()?.len();
    let files = WriterFiles::new(generation, folder, payload, index, data_end, index_end);
    Ok(Some((files, mapping, statistics)))
}

fn try_load_index(
    index: &File,
    index_length: u64,
    data_length: u64,
) -> Result<Option<(IndexMap, u64, u64)>> {
    let entire = (index_length - FILE_HEADER_LEN) as usize / INDEX_RECORD_LEN;
    let mut mapping =
        IndexMap::with_capacity_and_hasher(entire.min(INDEX_RESERVE_LIMIT), Default::default());
    let mut maximum_data_end = FILE_HEADER_LEN;
    let mut valid_records = 0usize;

    let mut chunk = vec![0u8; INDEX_CHUNK_RECORDS.min(entire.max(1)) * INDEX_RECORD_LEN];
    let mut remaining = entire;
    let mut file_header_length = FILE_HEADER_LEN;
    let mut saw_bad_tail = false;

    while remaining > 0 {
        let take = remaining.min(INDEX_CHUNK_RECORDS);
        let raw_bytes = take * INDEX_RECORD_LEN;
        read_all_at(index, &mut chunk[..raw_bytes], file_header_length)?;
        for (this_index, record) in chunk[..raw_bytes]
            .chunks_exact(INDEX_RECORD_LEN)
            .enumerate()
        {
            let parsed = parse_index_record(record);
            let Some((lookup_key, displacement, length, crc)) = parsed else {
                let is_last_record = remaining == take && this_index + 1 == take;
                if is_last_record {
                    saw_bad_tail = true;
                    break;
                }
                return Ok(None);
            };
            if length == TOMBSTONE_INDEX_LEN {
                let rec_end = displacement.saturating_add(DATA_RECORD_HEAD as u64);
                if displacement < FILE_HEADER_LEN || rec_end > data_length {
                    let is_last_record = remaining == take && this_index + 1 == take;
                    if is_last_record {
                        saw_bad_tail = true;
                        break;
                    }
                    return Ok(None);
                }
                mapping.remove(&lookup_key);
                maximum_data_end = maximum_data_end.max(rec_end);
            } else {
                let loc = EntryLoc {
                    offset: displacement,
                    len: length,
                    crc,
                };
                let rec_end = displacement.saturating_add(loc.record_len());
                if displacement < FILE_HEADER_LEN
                    || rec_end > data_length
                    || length as usize > MAX_PAYLOAD_LEN
                {
                    let is_last_record = remaining == take && this_index + 1 == take;
                    if is_last_record {
                        saw_bad_tail = true;
                        break;
                    }
                    return Ok(None);
                }
                mapping.insert(lookup_key, loc);
                maximum_data_end = maximum_data_end.max(rec_end);
            }
            valid_records += 1;
        }
        if saw_bad_tail {
            break;
        }
        remaining -= take;
        file_header_length += raw_bytes as u64;
    }

    let valid_index_end = FILE_HEADER_LEN + (valid_records * INDEX_RECORD_LEN) as u64;
    Ok(Some((mapping, maximum_data_end, valid_index_end)))
}

fn rebuild_index_file(
    folder: &Path,
    name: &str,
    file: &File,
    data_length: u64,
    scope_digest: [u8; 32],
) -> Result<(IndexMap, u64)> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_nanos());
    let temporary_path = folder.join(format!("{}{}.{nonce}", rebuild_prefix(name), process::id()));
    let temporary = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&temporary_path)
        .with_context(|| format!("creating {}", temporary_path.display()))?;
    let assembled = (|| -> Result<(IndexMap, u64)> {
        write_all_at(
            &temporary,
            &encode_file_header(INDEX_MAGIC, scope_digest),
            0,
        )?;
        let mut index_map = IndexMap::default();
        let mut index_end = FILE_HEADER_LEN;
        let data_end = scan_data(
            file,
            FILE_HEADER_LEN,
            data_length,
            &mut index_map,
            &mut |records| {
                write_all_at(&temporary, records, index_end)?;
                index_end += records.len() as u64;
                Ok(())
            },
        )?;
        temporary.sync_all()?;
        Ok((index_map, data_end))
    })();
    drop(temporary);
    let replaced = assembled.and_then(|assembled| {
        replace_file(&temporary_path, &index_file_path(folder, name))?;
        Ok(assembled)
    });
    if replaced.is_err() {
        let _ = fs::remove_file(&temporary_path);
    }
    replaced
}

fn replace_file(file_path: &Path, destination: &Path) -> Result<()> {
    fs::rename(file_path, destination).with_context(|| {
        format!(
            "replacing {} with {}",
            destination.display(),
            file_path.display()
        )
    })?;
    sync_dir(destination.parent().unwrap_or(Path::new(".")));
    Ok(())
}

#[cfg(unix)]
fn sync_dir(folder: &Path) {
    if let Ok(raw_handle) = File::open(folder) {
        let _ = raw_handle.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

fn scan_data(
    file: &File,
    origin: u64,
    data_length: u64,
    index_map: &mut IndexMap,
    index_out: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<u64> {
    let mut index_buffer = Vec::with_capacity(INDEX_RECORD_LEN * 256);
    let mut payload_buffer = Vec::new();
    let mut head_buffer = [0u8; DATA_RECORD_HEAD];
    let mut cursor = origin;

    while cursor + DATA_RECORD_HEAD as u64 <= data_length {
        if !read_or_torn(file, &mut head_buffer, cursor)? {
            break;
        }
        let Some((magic, lookup_key, length, crc)) = parse_data_head(&head_buffer) else {
            break;
        };
        if magic == TOMBSTONE_RECORD_MAGIC {
            if length != 0 || crc != 0 {
                break;
            }
            index_map.remove(&lookup_key);
            index_buffer.extend_from_slice(&encode_index_record(
                &lookup_key,
                cursor,
                TOMBSTONE_INDEX_LEN,
                0,
            ));
            cursor += DATA_RECORD_HEAD as u64;
        } else if magic == LIVE_RECORD_MAGIC {
            let total = DATA_RECORD_HEAD as u64 + u64::from(length);
            if length as usize > MAX_PAYLOAD_LEN || cursor.saturating_add(total) > data_length {
                break;
            }
            payload_buffer.resize(length as usize, 0);
            if !read_or_torn(file, &mut payload_buffer, cursor + DATA_RECORD_HEAD as u64)? {
                break;
            }
            if crc32(&payload_buffer) != crc {
                break;
            }
            index_map.insert(
                lookup_key,
                EntryLoc {
                    offset: cursor,
                    len: length,
                    crc,
                },
            );
            index_buffer.extend_from_slice(&encode_index_record(&lookup_key, cursor, length, crc));
            cursor += total;
        } else {
            break;
        }

        if index_buffer.len() >= INDEX_RECORD_LEN * 1024 {
            index_out(&index_buffer)?;
            index_buffer.clear();
        }
    }

    if !index_buffer.is_empty() {
        index_out(&index_buffer)?;
    }
    Ok(cursor)
}

fn merge_shards(
    root: &Path,
    name: &str,
    scope_digest: [u8; 32],
    files: &mut WriterFiles,
    index_map: &mut IndexMap,
    statistics: &mut OpenStats,
) -> Result<()> {
    let mut shards = Vec::new();
    if let Err(err) = list_shards(root, name, &mut shards) {
        tracing::warn!(error = %err, dir = %root.display(), "packfile: shard listing failed, merging no shard");
        statistics.kept_shards += shards.len().max(1);
        return Ok(());
    }
    shards.sort();

    let expected_header = encode_file_header(SHARD_MAGIC, scope_digest);
    let mut buffers = MergeBuffers::default();
    let mut updates = Vec::new();

    let total = shards.len();
    for (index, shard_path) in shards.into_iter().enumerate() {
        let shard = match File::open(&shard_path) {
            Ok(shard) => shard,
            Err(this_error) if this_error.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::warn!(error = %err, shard = %shard_path.display(), "packfile: shard unreadable, keeping it and every later shard");
                statistics.kept_shards += total - index;
                break;
            }
        };
        if shard.try_lock().is_err() {
            statistics.busy_shards += 1;
            statistics.kept_shards += total - index - 1;
            break;
        }
        let mut header = [0u8; FILE_HEADER_LEN as usize];
        let shard_length = match shard.metadata().and_then(|meta| {
            if meta.len() >= FILE_HEADER_LEN {
                read_all_at(&shard, &mut header, 0)?;
            }
            Ok(meta.len())
        }) {
            Ok(length) => length,
            Err(err) => {
                tracing::warn!(error = %err, shard = %shard_path.display(), "packfile: shard unreadable, keeping it and every later shard");
                statistics.kept_shards += total - index;
                break;
            }
        };
        if shard_length < FILE_HEADER_LEN || header != expected_header {
            continue;
        }

        let (data_start, index_start) = (files.data_end, files.index_end);
        updates.clear();
        match merge_shard(&shard, shard_length, files, &mut updates, &mut buffers) {
            Ok(merged) => {
                drop(shard);
                if let Err(err) = remove_shard(&shard_path) {
                    tracing::warn!(error = %err, shard = %shard_path.display(), "packfile: merged shard could not be removed, undoing its merge and keeping it and every later shard");
                    roll_back_merge(files, data_start, index_start).with_context(|| {
                        format!("rolling back the merge of {}", shard_path.display())
                    })?;
                    statistics.kept_shards += total - index;
                    statistics.unlink_failed = true;
                    break;
                }
                for (lookup_key, loc) in updates.drain(..) {
                    match loc {
                        Some(loc) => index_map.insert(lookup_key, loc),
                        None => index_map.remove(&lookup_key),
                    };
                }
                statistics.merged_shards += 1;
                statistics.merged_shard_records += merged;
            }
            Err(err) => {
                tracing::warn!(error = %err, shard = %shard_path.display(), "packfile: shard merge failed, keeping it and every later shard");
                roll_back_merge(files, data_start, index_start).with_context(|| {
                    format!("rolling back the merge of {}", shard_path.display())
                })?;
                statistics.kept_shards += total - index;
                break;
            }
        }
    }

    Ok(())
}

fn list_shards(root: &Path, name: &str, shards: &mut Vec<PathBuf>) -> io::Result<()> {
    let prefix = format!("{name}.shard-");
    for record in fs::read_dir(root)? {
        let record = record?;
        let fname = record.file_name();
        let Some(contents) = fname.to_str() else {
            continue;
        };
        if !contents.starts_with(&prefix) || !contents.ends_with(".bin") {
            continue;
        }
        #[cfg(test)]
        faults::check_listing(&record.path())?;
        if record.file_type()?.is_file() {
            shards.push(record.path());
        }
    }
    Ok(())
}

fn remove_shard(file_path: &Path) -> io::Result<()> {
    #[cfg(test)]
    faults::check_remove(file_path)?;
    match fs::remove_file(file_path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[derive(Default)]
struct MergeBuffers {
    data: Vec<u8>,
    index: Vec<u8>,
    stream: Vec<u8>,
}

fn merge_shard(
    shard: &File,
    shard_length: u64,
    files: &mut WriterFiles,
    updates: &mut Vec<([u8; 32], Option<EntryLoc>)>,
    buffer: &mut MergeBuffers,
) -> io::Result<usize> {
    buffer.data.clear();
    buffer.index.clear();
    let mut head = [0u8; DATA_RECORD_HEAD];
    let mut cursor = FILE_HEADER_LEN;
    let mut stored = files.data_end;
    let mut merged = 0usize;

    while cursor + DATA_RECORD_HEAD as u64 <= shard_length {
        if !read_or_torn(shard, &mut head, cursor)? {
            break;
        }
        let Some((magic, lookup_key, length, crc)) = parse_data_head(&head) else {
            break;
        };
        let total = DATA_RECORD_HEAD + length as usize;
        let loc = if magic == TOMBSTONE_RECORD_MAGIC {
            if length != 0 || crc != 0 {
                break;
            }
            make_room(files, buffer, &mut stored, DATA_RECORD_HEAD)?;
            buffer.index.extend_from_slice(&encode_index_record(
                &lookup_key,
                stored + buffer.data.len() as u64,
                TOMBSTONE_INDEX_LEN,
                0,
            ));
            buffer.data.extend_from_slice(&head);
            None
        } else if magic == LIVE_RECORD_MAGIC {
            if length as usize > MAX_PAYLOAD_LEN
                || cursor.saturating_add(total as u64) > shard_length
            {
                break;
            }
            let location = if total > MERGE_CHUNK_BYTES {
                write_merged_data(files, buffer, &mut stored)?;
                if !stream_record(
                    shard,
                    cursor,
                    &head,
                    length,
                    crc,
                    files,
                    stored,
                    &mut buffer.stream,
                )? {
                    files.data.set_len(stored)?;
                    break;
                }
                stored += total as u64;
                stored - total as u64
            } else {
                make_room(files, buffer, &mut stored, total)?;
                let begin = buffer.data.len();
                if buffer.data.capacity() < begin + total {
                    buffer.data.reserve_exact(MERGE_CHUNK_BYTES - begin);
                }
                buffer.data.extend_from_slice(&head);
                buffer.data.resize(begin + total, 0);
                let payload = &mut buffer.data[begin + DATA_RECORD_HEAD..];
                if !read_or_torn(shard, payload, cursor + DATA_RECORD_HEAD as u64)?
                    || crc32(payload) != crc
                {
                    buffer.data.truncate(begin);
                    break;
                }
                stored + begin as u64
            };
            buffer.index.extend_from_slice(&encode_index_record(
                &lookup_key,
                location,
                length,
                crc,
            ));
            Some(EntryLoc {
                offset: location,
                len: length,
                crc,
            })
        } else {
            break;
        };
        #[cfg(test)]
        faults::note_merge_buffers(buffer.data.capacity() + buffer.stream.capacity());
        updates.push((lookup_key, loc));
        cursor += total as u64;
        merged += 1;
        if buffer.index.len() >= MERGE_CHUNK_BYTES {
            append_merged(files, buffer, &mut stored)?;
        }
    }

    append_merged(files, buffer, &mut stored)?;
    Ok(merged)
}

fn make_room(
    files: &WriterFiles,
    buffer: &mut MergeBuffers,
    stored: &mut u64,
    need: usize,
) -> io::Result<()> {
    if !buffer.data.is_empty() && buffer.data.len() + need > MERGE_CHUNK_BYTES {
        write_merged_data(files, buffer, stored)?;
    }
    Ok(())
}

fn write_merged_data(
    files: &WriterFiles,
    buffer: &mut MergeBuffers,
    stored: &mut u64,
) -> io::Result<()> {
    if !buffer.data.is_empty() {
        #[cfg(test)]
        faults::event("data-write");
        write_all_at(&files.data, &buffer.data, *stored)?;
        *stored += buffer.data.len() as u64;
        buffer.data.clear();
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stream_record(
    shard: &File,
    cursor: u64,
    head: &[u8; DATA_RECORD_HEAD],
    length: u32,
    crc: u32,
    files: &WriterFiles,
    location: u64,
    chunk: &mut Vec<u8>,
) -> io::Result<bool> {
    #[cfg(test)]
    faults::event("data-write");
    write_all_at(&files.data, head, location)?;
    chunk.resize(STREAM_CHUNK_BYTES, 0);
    let length = u64::from(length);
    let mut running = 0u32;
    let mut finished = 0u64;
    while finished < length {
        let take = usize::try_from(length - finished)
            .map_or(STREAM_CHUNK_BYTES, |left| left.min(STREAM_CHUNK_BYTES));
        let piece = &mut chunk[..take];
        if !read_or_torn(shard, piece, cursor + DATA_RECORD_HEAD as u64 + finished)? {
            return Ok(false);
        }
        running = zlib_rs::crc32::crc32(running, piece);
        write_all_at(
            &files.data,
            piece,
            location + DATA_RECORD_HEAD as u64 + finished,
        )?;
        finished += take as u64;
    }
    Ok(running == crc)
}

fn append_merged(
    files: &mut WriterFiles,
    buffer: &mut MergeBuffers,
    stored: &mut u64,
) -> io::Result<()> {
    write_merged_data(files, buffer, stored)?;
    if !buffer.index.is_empty() {
        files.data.sync_data()?;
        #[cfg(test)]
        faults::event("data-sync");
        #[cfg(test)]
        faults::event("index-write");
        write_all_at(&files.index, &buffer.index, files.index_end)?;
        files.index.sync_data()?;
        files.index_end += buffer.index.len() as u64;
        buffer.index.clear();
    }
    files.data_end = *stored;
    Ok(())
}

fn roll_back_merge(files: &mut WriterFiles, data_end: u64, index_end: u64) -> io::Result<()> {
    files.index.set_len(index_end)?;
    files.index.sync_data()?;
    files.data.set_len(data_end)?;
    files.data.sync_data()?;
    files.data_end = data_end;
    files.index_end = index_end;
    Ok(())
}

fn data_file_path(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.data"))
}

fn index_file_path(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.index"))
}

fn generation_dir(root: &Path, name: &str, generation: u64) -> PathBuf {
    root.join(format!("{name}-generation-{generation:016x}"))
}

fn list_generations(root: &Path, name: &str) -> io::Result<Vec<(u64, PathBuf)>> {
    let prefix = format!("{name}-generation-");
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut output = Vec::new();
    for record in entries {
        let record = record?;
        if !record.file_type()?.is_dir() {
            continue;
        }
        let fname = record.file_name();
        let Some(hex) = fname
            .to_str()
            .and_then(|contents| contents.strip_prefix(&prefix))
        else {
            continue;
        };
        if hex.len() != 16 {
            continue;
        }
        if let Ok(number) = u64::from_str_radix(hex, 16) {
            output.push((number, record.path()));
        }
    }
    output.sort_unstable_by_key(|(number, _)| Reverse(*number));
    Ok(output)
}

fn remove_generations(gens: &[(u64, PathBuf)], remove: impl Fn(u64) -> bool) {
    for (number, file_path) in gens {
        if remove(*number) {
            let _ = fs::remove_dir_all(file_path);
        }
    }
}

#[inline]
fn crc32(raw_bytes: &[u8]) -> u32 {
    zlib_rs::crc32::crc32(0, raw_bytes)
}

fn encode_file_header(magic: &[u8; 16], scope_digest: [u8; 32]) -> [u8; FILE_HEADER_LEN as usize] {
    let mut header = [0u8; FILE_HEADER_LEN as usize];
    header[..16].copy_from_slice(magic);
    header[16..20].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    header[20..52].copy_from_slice(&scope_digest);
    header
}

fn encode_data_head(
    magic: u32,
    lookup_key: &[u8; 32],
    length: u32,
    payload_crc: u32,
) -> [u8; DATA_RECORD_HEAD] {
    let mut head = [0u8; DATA_RECORD_HEAD];
    head[0..4].copy_from_slice(&magic.to_le_bytes());
    head[4..36].copy_from_slice(lookup_key);
    head[36..40].copy_from_slice(&length.to_le_bytes());
    head[40..44].copy_from_slice(&payload_crc.to_le_bytes());
    let hcrc = crc32(&head[..44]);
    head[44..48].copy_from_slice(&hcrc.to_le_bytes());
    head
}

fn parse_data_head(head: &[u8]) -> Option<(u32, [u8; 32], u32, u32)> {
    if head.len() < DATA_RECORD_HEAD {
        return None;
    }
    let stored_hcrc = u32::from_le_bytes(head[44..48].try_into().ok()?);
    if crc32(&head[..44]) != stored_hcrc {
        return None;
    }
    let magic = u32::from_le_bytes(head[0..4].try_into().ok()?);
    let lookup_key: [u8; 32] = head[4..36].try_into().ok()?;
    let length = u32::from_le_bytes(head[36..40].try_into().ok()?);
    let payload_crc = u32::from_le_bytes(head[40..44].try_into().ok()?);
    Some((magic, lookup_key, length, payload_crc))
}

fn encode_index_record(
    lookup_key: &[u8; 32],
    displacement: u64,
    length: u32,
    payload_crc: u32,
) -> [u8; INDEX_RECORD_LEN] {
    let mut record = [0u8; INDEX_RECORD_LEN];
    record[0..32].copy_from_slice(lookup_key);
    record[32..40].copy_from_slice(&displacement.to_le_bytes());
    record[40..44].copy_from_slice(&length.to_le_bytes());
    record[44..48].copy_from_slice(&payload_crc.to_le_bytes());
    let owned = crc32(&record[..48]);
    record[48..52].copy_from_slice(&owned.to_le_bytes());
    record
}

fn parse_index_record(record: &[u8]) -> Option<([u8; 32], u64, u32, u32)> {
    if record.len() < INDEX_RECORD_LEN {
        return None;
    }
    let owned = u32::from_le_bytes(record[48..52].try_into().ok()?);
    if crc32(&record[..48]) != owned {
        return None;
    }
    let lookup_key: [u8; 32] = record[0..32].try_into().ok()?;
    let displacement = u64::from_le_bytes(record[32..40].try_into().ok()?);
    let length = u32::from_le_bytes(record[40..44].try_into().ok()?);
    let payload_crc = u32::from_le_bytes(record[44..48].try_into().ok()?);
    Some((lookup_key, displacement, length, payload_crc))
}

#[cfg(windows)]
fn open_rw_handle(file_path: &Path) -> io::Result<File> {
    #[cfg(test)]
    faults::check_open(file_path)?;
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const FILE_SHARE_DELETE: u32 = 4;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(file_path)
}

#[cfg(not(windows))]
fn open_rw_handle(file_path: &Path) -> io::Result<File> {
    #[cfg(test)]
    faults::check_open(file_path)?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file_path)
}

#[cfg(windows)]
fn open_read_handle(file_path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const FILE_SHARE_DELETE: u32 = 4;
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(file_path)
}

#[cfg(not(windows))]
fn open_read_handle(file_path: &Path) -> io::Result<File> {
    File::open(file_path)
}

#[cfg(windows)]
fn read_all_at(file: &File, mut buffer: &mut [u8], mut displacement: u64) -> io::Result<()> {
    #[cfg(test)]
    faults::check_read(file, displacement, buffer.len())?;
    use std::os::windows::fs::FileExt;
    while !buffer.is_empty() {
        match file.seek_read(buffer, displacement)? {
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "short packfile read",
                ));
            }
            n => {
                buffer = &mut buffer[n..];
                displacement += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn read_all_at(file: &File, mut buffer: &mut [u8], mut displacement: u64) -> io::Result<()> {
    #[cfg(test)]
    faults::check_read(file, displacement, buffer.len())?;
    use std::os::unix::fs::FileExt;
    while !buffer.is_empty() {
        match file.read_at(buffer, displacement)? {
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "short packfile read",
                ));
            }
            n => {
                buffer = &mut buffer[n..];
                displacement += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn write_all_at(file: &File, mut raw_bytes: &[u8], mut displacement: u64) -> io::Result<()> {
    #[cfg(test)]
    faults::check_write()?;
    use std::os::windows::fs::FileExt;
    while !raw_bytes.is_empty() {
        match file.seek_write(raw_bytes, displacement)? {
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "zero packfile write",
                ));
            }
            n => {
                raw_bytes = &raw_bytes[n..];
                displacement += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn write_all_at(file: &File, mut raw_bytes: &[u8], mut displacement: u64) -> io::Result<()> {
    #[cfg(test)]
    faults::check_write()?;
    use std::os::unix::fs::FileExt;
    while !raw_bytes.is_empty() {
        match file.write_at(raw_bytes, displacement)? {
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "zero packfile write",
                ));
            }
            n => {
                raw_bytes = &raw_bytes[n..];
                displacement += n as u64;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod faults {
    use std::cell::{Cell, RefCell};
    use std::fs::File;
    use std::io;
    use std::mem;
    use std::path::{Path, PathBuf};

    thread_local! {
        static READ: Cell<Option<(Option<u64>, u64)>> = const { Cell::new(None) };
        static WRITE: Cell<bool> = const { Cell::new(false) };
        static OPEN: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        static MERGE_PEAK: Cell<usize> = const { Cell::new(0) };
        static EVENTS: RefCell<Option<Vec<&'static str>>> = const { RefCell::new(None) };
        static LISTING: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        static REMOVE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        static UNPUBLISHED: RefCell<Option<Box<dyn FnMut(&Path)>>> = const { RefCell::new(None) };
    }

    pub(super) fn fail_listing_of(file_path: &Path) {
        LISTING.with(|l| *l.borrow_mut() = Some(file_path.to_path_buf()));
    }

    pub(super) fn fail_removes_of(file_path: &Path) {
        REMOVE.with(|r| *r.borrow_mut() = Some(file_path.to_path_buf()));
    }

    pub(super) fn on_shard_unpublished(look: impl FnMut(&Path) + 'static) {
        UNPUBLISHED.with(|u| *u.borrow_mut() = Some(Box::new(look)));
    }

    pub(super) fn check_listing(file_path: &Path) -> io::Result<()> {
        if LISTING.with(|l| l.borrow().as_deref() == Some(file_path)) {
            return Err(io::Error::other("injected listing failure"));
        }
        Ok(())
    }

    pub(super) fn check_remove(file_path: &Path) -> io::Result<()> {
        if REMOVE.with(|r| r.borrow().as_deref() == Some(file_path)) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected remove failure",
            ));
        }
        Ok(())
    }

    pub(super) fn shard_unpublished(creating: &Path) {
        let look = UNPUBLISHED.with(|u| u.borrow_mut().take());
        if let Some(mut look) = look {
            look(creating);
        }
    }

    pub(super) fn record_events() {
        EVENTS.with(|e| *e.borrow_mut() = Some(Vec::new()));
    }

    pub(super) fn event(contents: &'static str) {
        EVENTS.with(|e| {
            if let Some(events) = e.borrow_mut().as_mut() {
                events.push(contents);
            }
        });
    }

    pub(super) fn take_events() -> Vec<&'static str> {
        EVENTS.with(|e| e.borrow_mut().as_mut().map(mem::take).unwrap_or_default())
    }

    pub(super) fn fail_reads_covering(file_length: Option<u64>, location: u64) {
        READ.with(|r| r.set(Some((file_length, location))));
    }

    pub(super) fn fail_writes() {
        WRITE.with(|w| w.set(true));
    }

    pub(super) fn fail_opens_of(file_path: &Path) {
        OPEN.with(|o| *o.borrow_mut() = Some(file_path.to_path_buf()));
    }

    pub(super) fn clear() {
        READ.with(|r| r.set(None));
        WRITE.with(|w| w.set(false));
        OPEN.with(|o| *o.borrow_mut() = None);
        MERGE_PEAK.with(|p| p.set(0));
        EVENTS.with(|e| *e.borrow_mut() = None);
        LISTING.with(|l| *l.borrow_mut() = None);
        REMOVE.with(|r| *r.borrow_mut() = None);
        UNPUBLISHED.with(|u| *u.borrow_mut() = None);
    }

    pub(super) fn check_read(file: &File, displacement: u64, length: usize) -> io::Result<()> {
        let Some((file_length, location)) = READ.with(Cell::get) else {
            return Ok(());
        };
        let covers = displacement <= location && location < displacement + length as u64;
        let same_file = file_length
            .is_none_or(|expected| file.metadata().is_ok_and(|value| value.len() == expected));
        if covers && same_file {
            return Err(io::Error::other("injected read failure"));
        }
        Ok(())
    }

    pub(super) fn check_write() -> io::Result<()> {
        if WRITE.with(Cell::get) {
            return Err(io::Error::other("injected write failure"));
        }
        Ok(())
    }

    pub(super) fn check_open(file_path: &Path) -> io::Result<()> {
        if OPEN.with(|o| o.borrow().as_deref() == Some(file_path)) {
            return Err(io::Error::other("injected sharing violation"));
        }
        Ok(())
    }

    pub(super) fn note_merge_buffers(raw_bytes: usize) {
        MERGE_PEAK.with(|p| p.set(p.get().max(raw_bytes)));
    }

    pub(super) fn merge_peak() -> usize {
        MERGE_PEAK.with(Cell::get)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs;
    use std::process;
    use std::sync::Barrier;
    use std::sync::mpsc;
    use std::sync::mpsc::Receiver;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let sequence = SEQ.fetch_add(1, Ordering::Relaxed);
            let folder = env::temp_dir().join(format!(
                "velo-packfile-test-{label}-{}-{sequence}",
                process::id()
            ));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key(number: u64) -> [u8; 32] {
        *blake3::hash(&number.to_le_bytes()).as_bytes()
    }

    fn scope(marker: &str) -> [u8; 32] {
        *blake3::hash(marker.as_bytes()).as_bytes()
    }

    #[test]
    fn env_switch_defaults_on_and_disables_cleanly() {
        assert!(packfile_cache_switch(None));
        assert!(packfile_cache_switch(Some("1")));
        assert!(packfile_cache_switch(Some("true")));
        assert!(packfile_cache_switch(Some("")));
        assert!(!packfile_cache_switch(Some("0")));
        assert!(!packfile_cache_switch(Some(" 0 ")));
        assert!(!packfile_cache_switch(Some("false")));
        assert!(!packfile_cache_switch(Some("FALSE")));
        assert!(!packfile_cache_switch(Some("off")));
        assert!(!packfile_cache_switch(Some("OFF")));
    }

    #[test]
    fn append_flush_and_reopen_roundtrip() {
        let folder = TempDir::new("roundtrip");
        let sc = scope("shaders-v1");
        {
            let store = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
            for index in 0..200u64 {
                let payload = format!("payload-{index:04}").into_bytes();
                store.put(key(index), payload).unwrap();
            }
            store.flush().unwrap();
            assert_eq!(store.len(), 200);
            for index in 0..200u64 {
                assert_eq!(
                    store.get(&key(index)).unwrap(),
                    format!("payload-{index:04}").as_bytes()
                );
            }
        }
        let reopened = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        assert!(!reopened.open_stats().rebuilt_index);
        assert_eq!(reopened.len(), 200);
        for index in 0..200u64 {
            assert_eq!(
                reopened.get(&key(index)).unwrap(),
                format!("payload-{index:04}").as_bytes()
            );
        }
        let mut names: Vec<String> = fs::read_dir(&folder.0)
            .unwrap()
            .map(|this_folder| this_folder.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["shaders.data", "shaders.index", "shaders.lock"]);
    }

    fn held_writer(maximum_queue_bytes: u64) -> (PackfileOptions, Arc<(Mutex<bool>, Condvar)>) {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let retained = Arc::clone(&gate);
        let options = PackfileOptions {
            max_queue_bytes: maximum_queue_bytes,
            before_batch: Some(WriterHook(Arc::new(move || {
                let (open, turned) = &*retained;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = turned.wait(open).unwrap();
                }
            }))),
            ..PackfileOptions::default()
        };
        (options, gate)
    }

    fn release(gate: &(Mutex<bool>, Condvar)) {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    #[test]
    fn a_full_queue_waits_for_room_and_persists_every_put_it_accepts() {
        let folder = TempDir::new("wait-room");
        let sc = scope("wait-room");
        let (options, gate) = held_writer(1 << 20);
        let store =
            Arc::new(PackfileStore::open_with_options(&folder.0, "blobs", sc, options).unwrap());
        let blob = |number: u8| Arc::<[u8]>::from(vec![number; 768 << 10]);

        assert!(store.try_put(key(1), blob(1), true));
        assert!(!store.try_put(key(2), blob(2), true));
        assert!(!store.put_waiting(key(2), blob(2), true, Duration::from_secs(30), || false));
        assert!(!store.put_waiting(key(2), blob(2), true, Duration::from_millis(30), || true));
        assert_eq!(store.dropped_puts(), 3);

        let waiting = {
            let store = Arc::clone(&store);
            thread::spawn(move || {
                store.put_waiting(key(2), blob(2), true, Duration::from_secs(30), || true)
            })
        };
        thread::sleep(Duration::from_millis(50));
        assert!(!waiting.is_finished());
        release(&gate);
        assert!(waiting.join().unwrap());
        store.flush().unwrap();
        assert_eq!(store.dropped_puts(), 3);
        drop(Arc::into_inner(store).unwrap());

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(reopened.get(&key(1)).unwrap(), vec![1u8; 768 << 10]);
        assert_eq!(reopened.get(&key(2)).unwrap(), vec![2u8; 768 << 10]);
    }

    #[test]
    fn borrowed_puts_copy_only_after_admission_and_tiny_puts_have_a_job_cap() {
        let folder = TempDir::new("put-cap");
        let (options, gate) = held_writer(1 << 20);
        let store = PackfileStore::open_with_options(&folder.0, "blobs", scope("put-cap"), options)
            .unwrap();

        let first = key(1);
        let filled = (0..MAX_QUEUED_PUTS)
            .all(|_| store.put_bytes_waiting(first, b"a", true, Duration::ZERO, || false));
        let copied = std::cell::Cell::new(false);
        let copy = || {
            copied.set(true);
            Arc::from(&b"b"[..])
        };
        let rejected = !store.put_waiting_with(key(2), 1, copy, true, Duration::ZERO, || false);
        let duplicate = store.put_waiting_with(first, 1, copy, false, Duration::ZERO, || false);
        release(&gate);
        assert!(filled && rejected && duplicate);
        assert!(!copied.get(), "rejected and duplicate puts must not copy");
        store.flush().unwrap();
        assert!(store.put_bytes_waiting(key(2), b"b", true, Duration::ZERO, || false));
        assert_eq!(store.get(&key(2)).as_deref(), Some(&b"b"[..]));
    }

    #[test]
    fn a_waiting_put_gives_up_when_the_store_closes_or_only_reads() {
        let folder = TempDir::new("wait-closed");
        let sc = scope("wait-closed");
        let holder = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        let reader = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(reader.is_read_only());
        assert!(!reader.put_waiting(
            key(1),
            Arc::from(vec![1u8; 8]),
            true,
            Duration::from_secs(30),
            || true
        ));
        assert!(!reader.try_put(key(1), Arc::from(vec![1u8; 8]), true));
        assert!(reader.put(key(1), vec![1u8; 8]).is_err());
        assert_eq!(reader.dropped_puts(), 2);
        assert!(holder.try_put(key(1), Arc::from(vec![1u8; 8]), true));
    }

    #[test]
    fn a_second_handle_on_the_same_dir_reads_but_never_truncates_merges_or_appends() {
        let folder = TempDir::new("two-handles");
        let sc = scope("two-handles");
        let holder = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(!holder.is_read_only());
        for index in 0..20u64 {
            holder.put(key(index), vec![index as u8; 300]).unwrap();
        }
        holder.flush().unwrap();
        let data_path = folder.0.join("blobs.data");
        let index_path = folder.0.join("blobs.index");
        OpenOptions::new()
            .append(true)
            .open(&data_path)
            .unwrap()
            .write_all(&[0xEE; 7])
            .unwrap();
        let data_before = fs::read(&data_path).unwrap();
        let index_before = fs::read(&index_path).unwrap();
        let mut shard = PackfileShardWriter::create(&folder.0, "blobs", sc, 77).unwrap();
        shard.append(key(100), b"from-a-shard").unwrap();
        let shard_path = shard.finish().unwrap();

        let second = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(second.is_read_only());
        assert_eq!(second.len(), 20);
        for index in 0..20u64 {
            assert_eq!(second.get(&key(index)).unwrap(), vec![index as u8; 300]);
        }
        assert!(second.get(&key(100)).is_none());
        assert!(!second.try_put(key(50), Arc::from(vec![5u8; 10]), true));
        assert!(second.put(key(50), vec![5u8; 10]).is_err());
        second.delete(key(1));
        second.flush().unwrap();
        assert!(second.flush_timeout(Duration::from_millis(10)).unwrap());
        assert!(second.compact().is_err());
        drop(second);

        assert_eq!(fs::read(&data_path).unwrap(), data_before);
        assert_eq!(fs::read(&index_path).unwrap(), index_before);
        assert!(shard_path.exists());
        holder.put(key(21), vec![21u8; 300]).unwrap();
        holder.flush().unwrap();
        drop(holder);

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(!reopened.is_read_only());
        assert_eq!(reopened.open_stats().merged_shards, 1);
        assert_eq!(reopened.len(), 22);
        assert_eq!(reopened.get(&key(1)).unwrap(), vec![1u8; 300]);
        assert_eq!(reopened.get(&key(21)).unwrap(), vec![21u8; 300]);
        assert_eq!(reopened.get(&key(100)).unwrap(), b"from-a-shard");
        assert!(!shard_path.exists());
    }

    #[test]
    fn a_read_only_handle_rebuilds_a_bad_index_in_memory_only() {
        let folder = TempDir::new("ro-rebuild");
        let sc = scope("ro-rebuild");
        let holder = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        for index in 0..12u64 {
            holder.put(key(index), vec![index as u8; 90]).unwrap();
        }
        holder.flush().unwrap();
        let index_path = folder.0.join("shaders.index");
        let mut bad = fs::read(&index_path).unwrap();
        bad[FILE_HEADER_LEN as usize + INDEX_RECORD_LEN + 3] ^= 0xFF;
        fs::write(&index_path, &bad).unwrap();

        let reader = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        assert!(reader.is_read_only());
        assert!(reader.open_stats().rebuilt_index);
        assert_eq!(reader.len(), 12);
        for index in 0..12u64 {
            assert_eq!(reader.get(&key(index)).unwrap(), vec![index as u8; 90]);
        }
        drop(reader);
        assert_eq!(fs::read(&index_path).unwrap(), bad);
    }

    fn rebuild_leftovers(folder: &Path) -> Vec<String> {
        fs::read_dir(folder)
            .unwrap()
            .filter_map(|this_folder| this_folder.unwrap().file_name().into_string().ok())
            .filter(|item| item.contains(".index.rebuild."))
            .collect()
    }

    #[test]
    fn a_corrupt_index_is_rebuilt_beside_the_live_one_and_keeps_every_data_record() {
        let folder = TempDir::new("rebuild-beside");
        let sc = scope("rebuild-beside");
        {
            let store = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
            for index in 0..30u64 {
                store.put(key(index), vec![(index * 3) as u8; 200]).unwrap();
            }
            store.delete(key(7));
            store.flush().unwrap();
        }
        fs::write(
            folder.0.join("shaders.index.rebuild.1.2"),
            b"left by a crash",
        )
        .unwrap();
        let index_path = folder.0.join("shaders.index");
        let mut corrupt = fs::read(&index_path).unwrap();
        corrupt[FILE_HEADER_LEN as usize + INDEX_RECORD_LEN * 4 + 9] ^= 0xFF;
        fs::write(&index_path, &corrupt).unwrap();
        let earlier_index = folder.0.join("earlier-index");
        fs::hard_link(&index_path, &earlier_index).unwrap();

        let rebuilt = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        assert!(rebuilt.open_stats().rebuilt_index);
        assert_eq!(rebuilt.open_stats().truncated_data_bytes, 0);
        assert_eq!(rebuilt.len(), 29);
        assert!(rebuilt.get(&key(7)).is_none());
        for index in (0..30u64).filter(|&index| index != 7) {
            assert_eq!(
                rebuilt.get(&key(index)).unwrap(),
                vec![(index * 3) as u8; 200]
            );
        }
        assert_eq!(fs::read(&earlier_index).unwrap(), corrupt);
        assert!(rebuild_leftovers(&folder.0).is_empty());
        drop(rebuilt);

        let reopened = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        assert!(!reopened.open_stats().rebuilt_index);
        assert_eq!(reopened.len(), 29);
    }

    #[test]
    fn records_written_after_the_last_index_entry_are_recovered_not_truncated() {
        let folder = TempDir::new("data-tail");
        let sc = scope("data-tail");
        let index_path = folder.0.join("blobs.index");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            for index in 0..10u64 {
                store.put(key(index), vec![index as u8; 70]).unwrap();
            }
            store.flush().unwrap();
        }
        let short_index = fs::read(&index_path).unwrap();
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            for index in 10..15u64 {
                store.put(key(index), vec![index as u8; 70]).unwrap();
            }
            store.delete(key(2));
            store.flush().unwrap();
        }
        fs::write(&index_path, &short_index).unwrap();

        let recovered = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(!recovered.open_stats().rebuilt_index);
        assert_eq!(recovered.open_stats().truncated_data_bytes, 0);
        assert_eq!(recovered.len(), 14);
        assert!(recovered.get(&key(2)).is_none());
        for index in (0..15u64).filter(|&index| index != 2) {
            assert_eq!(recovered.get(&key(index)).unwrap(), vec![index as u8; 70]);
        }
        drop(recovered);
        let again = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(again.len(), 14);
        assert_eq!(
            fs::metadata(&index_path).unwrap().len(),
            FILE_HEADER_LEN + 16 * INDEX_RECORD_LEN as u64
        );
    }

    #[test]
    fn concurrent_multithread_reads_while_writing() {
        let folder = TempDir::new("concurrent");
        let sc = scope("concurrent");
        let store = Arc::new(PackfileStore::open(&folder.0, "blobs", sc).unwrap());

        for index in 0..500u64 {
            let payload = vec![(index % 251) as u8; 256 + (index as usize % 512)];
            store.put(key(index), payload).unwrap();
        }
        store.flush().unwrap();

        let barrier = Arc::new(Barrier::new(10));
        std::thread::scope(|s| {
            for index in 0..2u64 {
                let store = Arc::clone(&store);
                let barrier = Arc::clone(&barrier);
                s.spawn(move || {
                    barrier.wait();
                    for this_index in 0..500u64 {
                        let key_result = key(1000 + index * 1000 + this_index);
                        let payload = vec![
                            ((index * 31 + this_index) % 251) as u8;
                            128 + (this_index as usize % 300)
                        ];
                        store.put(key_result, payload).unwrap();
                    }
                });
            }
            for _ in 0..8 {
                let store = Arc::clone(&store);
                let barrier = Arc::clone(&barrier);
                s.spawn(move || {
                    barrier.wait();
                    for round in 0..4 {
                        for index in 0..500u64 {
                            let expected = vec![(index % 251) as u8; 256 + (index as usize % 512)];
                            let actual = store.get(&key(index)).expect("existing key readable");
                            assert_eq!(actual, expected, "mismatch on round {round} key {index}");
                        }
                    }
                });
            }
        });

        store.flush().unwrap();
        assert_eq!(store.len(), 1500);
        assert_eq!(store.corrupt_reads(), 0);
    }

    #[test]
    fn torn_tail_recovery_on_data_and_index() {
        let folder = TempDir::new("torn-tail");
        let sc = scope("torn");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            for index in 0..50u64 {
                store.put(key(index), vec![index as u8; 64]).unwrap();
            }
            store.flush().unwrap();
        }

        {
            let mut df = OpenOptions::new()
                .append(true)
                .open(folder.0.join("blobs.data"))
                .unwrap();
            df.write_all(&[0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3, 4, 5, 6, 7])
                .unwrap();
            let mut ix = OpenOptions::new()
                .append(true)
                .open(folder.0.join("blobs.index"))
                .unwrap();
            ix.write_all(&[0xAA; 19]).unwrap();
        }

        let recovered = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(!recovered.open_stats().rebuilt_index);
        assert_eq!(recovered.open_stats().truncated_data_bytes, 11);
        assert_eq!(recovered.open_stats().truncated_index_bytes, 19);
        assert_eq!(recovered.len(), 50);
        for index in 0..50u64 {
            assert_eq!(recovered.get(&key(index)).unwrap(), vec![index as u8; 64]);
        }
        recovered.put(key(50), vec![50u8; 64]).unwrap();
        recovered.flush().unwrap();
        assert_eq!(recovered.get(&key(50)).unwrap(), vec![50u8; 64]);
    }

    #[test]
    fn missing_or_corrupt_index_rebuilds_from_data() {
        let folder = TempDir::new("rebuild-idx");
        let sc = scope("rebuild");
        {
            let store = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
            for index in 0..40u64 {
                store.put(key(index), vec![(index + 7) as u8; 100]).unwrap();
            }
            store.delete(key(5));
            store.delete(key(19));
            store.flush().unwrap();
        }

        fs::remove_file(folder.0.join("shaders.index")).unwrap();
        {
            let mut df = OpenOptions::new()
                .append(true)
                .open(folder.0.join("shaders.data"))
                .unwrap();
            df.write_all(b"LPKRpartial-torn-record").unwrap();
        }

        let rebuilt = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        assert!(rebuilt.open_stats().rebuilt_index);
        assert_eq!(rebuilt.len(), 38);
        assert!(rebuilt.get(&key(5)).is_none());
        assert!(rebuilt.get(&key(19)).is_none());
        for index in 0..40u64 {
            if index == 5 || index == 19 {
                continue;
            }
            assert_eq!(
                rebuilt.get(&key(index)).unwrap(),
                vec![(index + 7) as u8; 100]
            );
        }
        drop(rebuilt);

        let index_path = folder.0.join("shaders.index");
        let mut index_bytes = fs::read(&index_path).unwrap();
        let mid = FILE_HEADER_LEN as usize + INDEX_RECORD_LEN * 3 + 5;
        index_bytes[mid] ^= 0xFF;
        fs::write(&index_path, index_bytes).unwrap();

        let rebuilt2 = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        assert!(rebuilt2.open_stats().rebuilt_index);
        assert_eq!(rebuilt2.len(), 38);
        assert_eq!(rebuilt2.get(&key(0)).unwrap(), vec![7u8; 100]);
    }

    #[test]
    fn corrupt_data_record_is_refused_and_never_returned() {
        let folder = TempDir::new("corrupt-refuse");
        let sc = scope("corrupt");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            store.put(key(1), b"intact-payload-one".to_vec()).unwrap();
            store.put(key(2), b"intact-payload-two".to_vec()).unwrap();
            store.flush().unwrap();
        }

        let data_path = folder.0.join("blobs.data");
        let mut raw_value = fs::read(&data_path).unwrap();
        raw_value[FILE_HEADER_LEN as usize + DATA_RECORD_HEAD + 2] ^= 0x55;
        fs::write(&data_path, raw_value).unwrap();

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.get_checked(&key(1)), ReadOutcome::Corrupt);
        assert_eq!(store.get(&key(1)), None);
        assert_eq!(store.corrupt_reads(), 1);
        assert_eq!(store.get_checked(&key(1)), ReadOutcome::Miss);
        assert_eq!(store.get(&key(2)).unwrap(), b"intact-payload-two");
    }

    #[test]
    fn a_delete_then_non_replacing_put_in_one_batch_keeps_the_new_value() {
        let folder = TempDir::new("batch-overlay");
        let sc = scope("batch-overlay");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            store.put(key(1), b"old".to_vec()).unwrap();
            store.flush().unwrap();
        }
        let (options, gate) = held_writer(1 << 20);
        let store = PackfileStore::open_with_options(&folder.0, "blobs", sc, options).unwrap();
        store.delete(key(1));
        assert!(store.try_put(key(1), Arc::from(&b"new"[..]), false));
        store.delete(key(2));
        assert!(store.try_put(key(2), Arc::from(&b"fresh"[..]), false));
        assert!(store.try_put(key(2), Arc::from(&b"ignored"[..]), false));
        release(&gate);
        store.flush().unwrap();
        assert_eq!(store.get(&key(1)).unwrap(), b"new");
        assert_eq!(store.get(&key(2)).unwrap(), b"fresh");
        drop(store);

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(reopened.get(&key(1)).unwrap(), b"new");
        assert_eq!(reopened.get(&key(2)).unwrap(), b"fresh");
    }

    #[test]
    fn an_index_record_claiming_an_oversized_payload_is_rejected() {
        let folder = TempDir::new("oversized-index");
        let file_path = folder.0.join("blobs.index");
        let mut raw_bytes = vec![0u8; FILE_HEADER_LEN as usize];
        let oversized = u32::try_from(MAX_PAYLOAD_LEN + 1).unwrap();
        raw_bytes.extend_from_slice(&encode_index_record(&key(1), FILE_HEADER_LEN, oversized, 7));
        raw_bytes.extend_from_slice(&encode_index_record(&key(2), FILE_HEADER_LEN, 4, 7));
        fs::write(&file_path, &raw_bytes).unwrap();
        let index = File::open(&file_path).unwrap();
        let loaded = try_load_index(&index, raw_bytes.len() as u64, u64::MAX / 2).unwrap();
        assert!(loaded.is_none());

        raw_bytes.truncate(FILE_HEADER_LEN as usize);
        raw_bytes.extend_from_slice(&encode_index_record(&key(2), FILE_HEADER_LEN, 4, 7));
        raw_bytes.extend_from_slice(&encode_index_record(&key(1), FILE_HEADER_LEN, oversized, 7));
        fs::write(&file_path, &raw_bytes).unwrap();
        let index = File::open(&file_path).unwrap();
        let (mapping, _, valid_end) = try_load_index(&index, raw_bytes.len() as u64, u64::MAX / 2)
            .unwrap()
            .unwrap();
        assert_eq!(mapping.len(), 1);
        assert!(mapping.contains_key(&key(2)));
        assert_eq!(valid_end, FILE_HEADER_LEN + INDEX_RECORD_LEN as u64);
    }

    #[test]
    fn a_huge_sparse_index_is_read_without_reserving_for_its_claimed_size() {
        let folder = TempDir::new("sparse-index");
        let file_path = folder.0.join("blobs.index");
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&file_path)
            .unwrap();
        let claimed = 256u64 << 30;
        file.set_len(claimed).unwrap();
        assert!(try_load_index(&file, claimed, claimed).unwrap().is_none());
    }

    #[test]
    fn a_shard_larger_than_one_merge_chunk_merges_every_record() {
        let folder = TempDir::new("big-shard");
        let sc = scope("big-shard");
        let payload = |number: u64| vec![number as u8; 3 << 20];
        let shard_path = {
            let mut shard = PackfileShardWriter::create(&folder.0, "blobs", sc, 4242).unwrap();
            for index in 0..7u64 {
                shard.append(key(index), &payload(index)).unwrap();
            }
            shard.delete(key(3)).unwrap();
            shard.finish().unwrap()
        };
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            assert_eq!(store.open_stats().merged_shard_records, 8);
            assert!(!shard_path.exists());
        }
        let index_length = fs::metadata(folder.0.join("blobs.index")).unwrap().len();
        assert_eq!(index_length, FILE_HEADER_LEN + 8 * INDEX_RECORD_LEN as u64);
        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(!reopened.open_stats().rebuilt_index);
        for index in 0..7u64 {
            if index == 3 {
                assert!(reopened.get(&key(index)).is_none());
            } else {
                assert_eq!(reopened.get(&key(index)).unwrap(), payload(index));
            }
        }
    }

    #[test]
    fn multishard_merge_with_torn_tail_and_scope_filtering() {
        let folder = TempDir::new("shards");
        let sc = scope("merge-scope");
        let other_sc = scope("wrong-scope");

        {
            let mut packfile_shard_writer =
                PackfileShardWriter::create(&folder.0, "blobs", sc, 1001).unwrap();
            packfile_shard_writer
                .append(key(1), b"from-shard-1")
                .unwrap();
            packfile_shard_writer
                .append(key(2), b"from-shard-1-b")
                .unwrap();
            let p1 = packfile_shard_writer.finish().unwrap();
            let mut open_result = OpenOptions::new().append(true).open(&p1).unwrap();
            open_result.write_all(b"LPKR\x01\x02\x03torn").unwrap();

            let mut s2 = PackfileShardWriter::create(&folder.0, "blobs", sc, 1002).unwrap();
            s2.append(key(3), b"from-shard-2").unwrap();
            s2.delete(key(2)).unwrap();
            s2.finish().unwrap();

            let mut bad_scope =
                PackfileShardWriter::create(&folder.0, "blobs", other_sc, 9999).unwrap();
            bad_scope.append(key(99), b"wrong-scope-data").unwrap();
            bad_scope.finish().unwrap();
        }

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.open_stats().merged_shards, 2);
        assert_eq!(store.open_stats().merged_shard_records, 4);
        assert_eq!(store.get(&key(1)).unwrap(), b"from-shard-1");
        assert!(store.get(&key(2)).is_none());
        assert_eq!(store.get(&key(3)).unwrap(), b"from-shard-2");
        assert!(store.get(&key(99)).is_none());
        assert!(!folder.0.join("blobs.shard-1001.bin").exists());
        assert!(!folder.0.join("blobs.shard-1002.bin").exists());
        assert!(folder.0.join("blobs.shard-9999.bin").exists());
    }

    #[test]
    fn scope_mismatch_isolates_and_resets_cleanly() {
        let folder = TempDir::new("scope");
        let sc_a = scope("scope-A");
        let sc_b = scope("scope-B");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc_a).unwrap();
            store.put(key(1), b"driver-a-blob".to_vec()).unwrap();
            store.flush().unwrap();
        }
        let store_b = PackfileStore::open(&folder.0, "blobs", sc_b).unwrap();
        assert!(store_b.open_stats().scope_reset);
        assert!(store_b.is_empty());
        assert!(store_b.get(&key(1)).is_none());
        store_b.put(key(2), b"driver-b-blob".to_vec()).unwrap();
        store_b.flush().unwrap();
        assert_eq!(store_b.get(&key(2)).unwrap(), b"driver-b-blob");
    }

    #[test]
    fn compaction_reclaims_tombstones_and_overwrites_and_survives_reopen() {
        let folder = TempDir::new("compact");
        let sc = scope("compact");
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();

        for index in 0..100u64 {
            store.put(key(index), vec![index as u8; 1024]).unwrap();
        }
        for index in 0..20u64 {
            store
                .put(key(index), vec![(index + 100) as u8; 512])
                .unwrap();
        }
        for index in 20..80u64 {
            store.delete(key(index));
        }
        store.flush().unwrap();
        assert_eq!(store.len(), 40);

        let statistics = store.compact().unwrap();
        assert_eq!(statistics.generation, 1);
        assert_eq!(statistics.live_entries, 40);
        assert!(statistics.dead_bytes_reclaimed > 60 * 1024);

        for index in 0..20u64 {
            assert_eq!(
                store.get(&key(index)).unwrap(),
                vec![(index + 100) as u8; 512]
            );
        }
        for index in 20..80u64 {
            assert!(store.get(&key(index)).is_none());
        }
        for index in 80..100u64 {
            assert_eq!(store.get(&key(index)).unwrap(), vec![index as u8; 1024]);
        }

        store.put(key(500), b"post-compact".to_vec()).unwrap();
        store.flush().unwrap();
        drop(store);

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(reopened.open_stats().generation, 1);
        assert_eq!(reopened.len(), 41);
        assert_eq!(reopened.get(&key(500)).unwrap(), b"post-compact");
        assert!(reopened.get(&key(25)).is_none());
        assert!(!folder.0.join("blobs.data").exists());
    }

    #[test]
    fn ten_thousand_entry_throughput_and_fast_reopen() {
        const N: u64 = 10_000;
        let folder = TempDir::new("bench10k");
        let sc = scope("bench10k");
        let payload = vec![0x42u8; 256];

        let t_write = Instant::now();
        {
            let store = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
            for index in 0..N {
                store.put(key(index), payload.clone()).unwrap();
            }
            store.flush().unwrap();
            assert_eq!(store.len(), N as usize);
        }
        let write_millis = t_write.elapsed().as_secs_f64() * 1e3;

        let t_open = Instant::now();
        let store = PackfileStore::open(&folder.0, "shaders", sc).unwrap();
        let open_millis = t_open.elapsed().as_secs_f64() * 1e3;
        assert_eq!(store.len(), N as usize);

        let t_read = Instant::now();
        for index in 0..N {
            let actual = store.get(&key(index)).unwrap();
            assert_eq!(actual.len(), payload.len());
        }
        let read_millis = t_read.elapsed().as_secs_f64() * 1e3;

        eprintln!(
            "packfile 10k bench: write+flush={write_millis:.1} ms, index_open={open_millis:.2} ms, 10k_reads={read_millis:.1} ms"
        );
    }

    #[test]
    fn a_read_only_store_refuses_to_export_a_snapshot() {
        let folder = TempDir::new("export-ro-src");
        let target = TempDir::new("export-ro-dst");
        let sc = scope("export-ro-scope");
        let holder = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        holder.put(key(1), b"held".to_vec()).unwrap();
        let reader = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(reader.is_read_only());
        let snapshot = target.0.join("snap");
        let error = reader.export_snapshot_to(&snapshot).unwrap_err();
        assert!(format!("{error:#}").contains("read-only"), "{error:#}");
        assert!(!snapshot.exists());
        holder.export_snapshot_to(&snapshot).unwrap();
        assert!(
            PackfileStore::open(&snapshot, "blobs", sc)
                .unwrap()
                .get(&key(1))
                .is_some()
        );
    }

    #[test]
    fn an_exported_snapshot_reopens_with_every_live_entry_after_compaction() {
        let folder = TempDir::new("export-src");
        let target = TempDir::new("export-dst");
        let sc = scope("export-scope");
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        for index in 0..40u64 {
            store
                .put(key(index), vec![index as u8; 200 + index as usize])
                .unwrap();
        }
        store.flush().unwrap();
        for index in 0..10u64 {
            store.delete(key(index));
        }
        store.put(key(20), b"rewritten".to_vec()).unwrap();
        store.compact().unwrap();
        store.put(key(99), b"after-compaction".to_vec()).unwrap();

        let snapshot = target.0.join("snap");
        store.export_snapshot_to(&snapshot).unwrap();
        drop(store);

        let duplicate = PackfileStore::open(&snapshot, "blobs", sc).unwrap();
        assert_eq!(duplicate.len(), 31);
        for index in 0..10u64 {
            assert!(duplicate.get(&key(index)).is_none());
        }
        for index in (10..40u64).filter(|index| *index != 20) {
            assert_eq!(
                duplicate.get(&key(index)).unwrap(),
                vec![index as u8; 200 + index as usize]
            );
        }
        assert_eq!(duplicate.get(&key(20)).unwrap(), b"rewritten");
        assert_eq!(duplicate.get(&key(99)).unwrap(), b"after-compaction");
        assert!(!duplicate.open_stats().rebuilt_index);
    }

    #[test]
    fn a_shard_still_being_written_holds_back_every_later_shard_so_they_merge_in_order() {
        let folder = TempDir::new("busy-shard");
        let sc = scope("busy-scope");
        let mut writing =
            PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "run-1").unwrap();
        writing.append(key(1), b"in-progress").unwrap();
        writing.append(key(2), b"deleted-later").unwrap();
        let mut finished =
            PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "run-2").unwrap();
        finished.delete(key(2)).unwrap();
        finished.append(key(4), b"finished").unwrap();
        let later = finished.finish().unwrap();

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(store.is_read_only());
        assert_eq!(store.open_stats().merged_shards, 0);
        assert_eq!(store.open_stats().busy_shards, 1);
        assert_eq!(store.open_stats().kept_shards, 1);
        assert!(store.is_empty());
        drop(store);
        assert!(later.exists());

        writing.append(key(3), b"appended-after-open").unwrap();
        let file_path = writing.finish().unwrap();
        assert!(file_path.exists());
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.open_stats().merged_shards, 2);
        assert_eq!(store.get(&key(1)).unwrap(), b"in-progress");
        assert_eq!(store.get(&key(3)).unwrap(), b"appended-after-open");
        assert_eq!(store.get(&key(4)).unwrap(), b"finished");
        assert!(store.get(&key(2)).is_none());
        assert!(!file_path.exists() && !later.exists());
    }

    #[test]
    fn a_shard_writer_never_truncates_an_existing_shard() {
        let folder = TempDir::new("no-truncate");
        let sc = scope("tag-scope");
        let mut first = PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "7-1").unwrap();
        first.append(key(1), b"first").unwrap();
        first.finish().unwrap();
        assert!(PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "7-1").is_err());
        assert!(PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "../x").is_err());
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.get(&key(1)).unwrap(), b"first");
    }

    fn record_offset(number: u64, payload: usize) -> u64 {
        FILE_HEADER_LEN + number * (DATA_RECORD_HEAD + payload) as u64
    }

    fn each_index_write_follows_a_data_sync(events: &[&str]) -> bool {
        events.iter().enumerate().all(|(index, event)| {
            *event != "index-write" || (index > 0 && events[index - 1] == "data-sync")
        })
    }

    #[test]
    fn a_read_error_in_the_unindexed_data_tail_fails_the_open_and_truncates_nothing() {
        faults::clear();
        let folder = TempDir::new("tail-io");
        let sc = scope("tail-io");
        let index_path = folder.0.join("blobs.index");
        let data_path = folder.0.join("blobs.data");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            for index in 0..10u64 {
                store.put(key(index), vec![index as u8; 700]).unwrap();
            }
            store.flush().unwrap();
        }
        let short_index = fs::read(&index_path).unwrap();
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            for index in 10..15u64 {
                store.put(key(index), vec![index as u8; 700]).unwrap();
            }
            store.flush().unwrap();
        }
        fs::write(&index_path, &short_index).unwrap();
        let data_before = fs::read(&data_path).unwrap();

        faults::fail_reads_covering(Some(data_before.len() as u64), record_offset(10, 700) + 60);
        let failed = PackfileStore::open(&folder.0, "blobs", sc);
        faults::clear();
        assert!(failed.is_err());
        assert_eq!(fs::read(&data_path).unwrap(), data_before);

        let recovered = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(recovered.open_stats().truncated_data_bytes, 0);
        assert_eq!(recovered.len(), 15);
        for index in 0..15u64 {
            assert_eq!(recovered.get(&key(index)).unwrap(), vec![index as u8; 700]);
        }
    }

    #[test]
    fn a_torn_data_tail_is_still_truncated_after_a_clean_read() {
        faults::clear();
        let folder = TempDir::new("tail-torn");
        let sc = scope("tail-torn");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            store.put(key(1), vec![1u8; 64]).unwrap();
            store.flush().unwrap();
        }
        let data_path = folder.0.join("blobs.data");
        let mut torn = fs::read(&data_path).unwrap();
        let good_length = torn.len() as u64;
        torn.extend_from_slice(&encode_data_head(LIVE_RECORD_MAGIC, &key(2), 64, 0));
        torn.extend_from_slice(&[9u8; 10]);
        fs::write(&data_path, &torn).unwrap();
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(
            store.open_stats().truncated_data_bytes,
            torn.len() as u64 - good_length
        );
        assert_eq!(fs::metadata(&data_path).unwrap().len(), good_length);
    }

    #[test]
    fn a_newest_generation_that_cannot_be_opened_fails_the_open_and_deletes_no_generation() {
        faults::clear();
        let folder = TempDir::new("gen-share");
        let sc = scope("gen-share");
        {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            for index in 0..20u64 {
                store.put(key(index), vec![index as u8; 120]).unwrap();
            }
            store.flush().unwrap();
            assert_eq!(store.compact().unwrap().generation, 1);
            for index in 20..25u64 {
                store.put(key(index), vec![index as u8; 120]).unwrap();
            }
            store.flush().unwrap();
        }
        let generation = generation_dir(&folder.0, "blobs", 1);
        let gen_data = fs::read(data_file_path(&generation, "blobs")).unwrap();
        let gen_index = fs::read(index_file_path(&generation, "blobs")).unwrap();
        let root_data = fs::read(folder.0.join("blobs.data")).unwrap();

        faults::fail_opens_of(&index_file_path(&generation, "blobs"));
        let failed = PackfileStore::open(&folder.0, "blobs", sc);
        faults::clear();
        assert!(failed.is_err());
        assert_eq!(
            fs::read(data_file_path(&generation, "blobs")).unwrap(),
            gen_data
        );
        assert_eq!(
            fs::read(index_file_path(&generation, "blobs")).unwrap(),
            gen_index
        );
        assert_eq!(fs::read(folder.0.join("blobs.data")).unwrap(), root_data);

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(reopened.open_stats().generation, 1);
        assert_eq!(reopened.len(), 25);
        for index in 0..25u64 {
            assert_eq!(reopened.get(&key(index)).unwrap(), vec![index as u8; 120]);
        }
        assert!(!folder.0.join("blobs.data").exists());
    }

    #[test]
    fn compaction_aborts_on_an_unreadable_live_record_and_keeps_the_live_generation() {
        faults::clear();
        let folder = TempDir::new("compact-io");
        let sc = scope("compact-io");
        let unreadable = record_offset(5, 300) + 80;
        let options = PackfileOptions {
            before_batch: Some(WriterHook(Arc::new(move || {
                faults::fail_reads_covering(None, unreadable)
            }))),
            ..PackfileOptions::default()
        };
        let store = PackfileStore::open_with_options(&folder.0, "blobs", sc, options).unwrap();
        for index in 0..10u64 {
            store.put(key(index), vec![index as u8; 300]).unwrap();
        }
        store.flush().unwrap();
        let data_before = fs::read(folder.0.join("blobs.data")).unwrap();

        assert!(store.compact().is_err());
        assert!(!generation_dir(&folder.0, "blobs", 1).exists());
        assert_eq!(store.len(), 10);
        for index in 0..10u64 {
            assert_eq!(store.get(&key(index)).unwrap(), vec![index as u8; 300]);
        }
        store.put(key(10), vec![10u8; 300]).unwrap();
        store.flush().unwrap();
        drop(store);
        assert!(
            fs::read(folder.0.join("blobs.data"))
                .unwrap()
                .starts_with(&data_before)
        );

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(reopened.open_stats().generation, 0);
        assert_eq!(reopened.len(), 11);
        for index in 0..11u64 {
            assert_eq!(reopened.get(&key(index)).unwrap(), vec![index as u8; 300]);
        }
    }

    #[test]
    fn flush_timeout_reports_a_failed_writer_like_flush() {
        faults::clear();
        let folder = TempDir::new("flush-timeout-failed");
        let sc = scope("flush-timeout-failed");
        let options = PackfileOptions {
            before_batch: Some(WriterHook(Arc::new(faults::fail_writes))),
            ..PackfileOptions::default()
        };
        let store = PackfileStore::open_with_options(&folder.0, "blobs", sc, options).unwrap();
        assert!(!store.write_failed());
        assert!(store.try_put(key(1), Arc::from(vec![1u8; 64]), true));
        assert!(store.flush_timeout(Duration::from_secs(30)).is_err());
        assert!(store.write_failed());
        assert!(store.flush().is_err());
        assert!(store.flush_timeout(Duration::from_secs(30)).is_err());

        let healthy = TempDir::new("flush-timeout-ok");
        let packfile_store = PackfileStore::open(&healthy.0, "blobs", sc).unwrap();
        assert!(packfile_store.try_put(key(1), Arc::from(vec![1u8; 64]), true));
        assert!(
            packfile_store
                .flush_timeout(Duration::from_secs(30))
                .unwrap()
        );
        assert!(!packfile_store.write_failed());
    }

    #[test]
    fn index_entries_reach_the_index_file_only_after_the_data_they_name_is_synced() {
        faults::clear();
        let folder = TempDir::new("ordering");
        let sc = scope("ordering");
        let (mut files, mapping, _) = open_or_recover(&folder.0, "blobs", sc).unwrap();
        let reader = open_read_handle(&data_file_path(&files.dir, "blobs")).unwrap();
        let active = Active {
            generation: files.generation,
            dir: files.dir.clone(),
            data_reader: Some(Arc::new(reader)),
            index: mapping,
            data_end: files.data_end,
        };
        let shared = Shared::new(folder.0.clone(), "blobs".into(), sc, 1 << 20, active, false);
        let index_path = folder.0.join("blobs.index");
        let batch = |origin: u64| -> Vec<WriteOp> {
            (origin..origin + 64)
                .map(|this_index| WriteOp::Put {
                    seq: this_index + 1,
                    key: key(this_index),
                    payload: Arc::from(vec![this_index as u8; 64]),
                    replace: true,
                })
                .collect()
        };
        faults::record_events();
        apply_batch(
            &shared,
            &mut files,
            &batch(0),
            &mut Vec::new(),
            &mut Vec::new(),
        );
        assert_eq!(fs::metadata(&index_path).unwrap().len(), FILE_HEADER_LEN);
        assert_eq!(faults::take_events(), ["data-write"]);
        files.sync().unwrap();
        assert_eq!(faults::take_events(), ["data-sync", "index-write"]);

        for round in 1..20u64 {
            apply_batch(
                &shared,
                &mut files,
                &batch(round * 64),
                &mut Vec::new(),
                &mut Vec::new(),
            );
        }
        let events = faults::take_events();
        assert!(events.contains(&"index-write"));
        assert!(each_index_write_follows_a_data_sync(&events));
        files.sync().unwrap();
        assert!(each_index_write_follows_a_data_sync(&faults::take_events()));

        let statistics = run_compaction(&shared, &mut files).unwrap();
        assert_eq!(statistics.live_entries, 20 * 64);
        let events = faults::take_events();
        let first_index_write = events
            .iter()
            .position(|event| *event == "index-write")
            .unwrap();
        assert!(
            events[..first_index_write]
                .iter()
                .filter(|event| **event == "data-write")
                .count()
                == 20 * 64
        );
        assert_eq!(events[first_index_write - 1], "data-sync");
        assert!(each_index_write_follows_a_data_sync(&events));
        faults::clear();
        drop(files);
        drop(shared);

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(reopened.len(), 20 * 64);
        assert!(!reopened.open_stats().rebuilt_index);
    }

    #[test]
    fn a_shard_read_error_rolls_the_merge_back_and_keeps_the_shard() {
        faults::clear();
        let folder = TempDir::new("shard-io");
        let sc = scope("shard-io");
        let payload = 5 << 20;
        let shard_path = {
            let mut shard =
                PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "io").unwrap();
            for index in 0..3u64 {
                shard
                    .append(key(index), &vec![index as u8; payload])
                    .unwrap();
            }
            shard.finish().unwrap()
        };
        let shard_bytes = fs::read(&shard_path).unwrap();

        faults::fail_reads_covering(
            Some(shard_bytes.len() as u64),
            record_offset(2, payload) + 100,
        );
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        faults::clear();
        assert!(store.is_read_only());
        assert_eq!(store.open_stats().kept_shards, 1);
        assert_eq!(store.open_stats().merged_shards, 0);
        assert!(store.is_empty());
        assert!(store.get(&key(0)).is_none());
        drop(store);
        assert_eq!(fs::read(&shard_path).unwrap(), shard_bytes);
        assert_eq!(
            fs::metadata(folder.0.join("blobs.data")).unwrap().len(),
            FILE_HEADER_LEN
        );

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.open_stats().merged_shards, 1);
        for index in 0..3u64 {
            assert_eq!(store.get(&key(index)).unwrap(), vec![index as u8; payload]);
        }
        assert!(!shard_path.exists());
    }

    #[test]
    fn a_shard_read_error_keeps_every_later_shard_so_they_merge_in_order() {
        let payload = 4096;
        for fault_at in [10, record_offset(0, payload) + 100] {
            faults::clear();
            let folder = TempDir::new("shard-order");
            let sc = scope("shard-order");
            let first = {
                let mut shard =
                    PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "a").unwrap();
                shard.append(key(7), &vec![7u8; payload]).unwrap();
                shard.finish().unwrap()
            };
            let second = {
                let mut shard =
                    PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "b").unwrap();
                shard.delete(key(7)).unwrap();
                shard.finish().unwrap()
            };

            faults::fail_reads_covering(Some(fs::metadata(&first).unwrap().len()), fault_at);
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            faults::clear();
            assert_eq!(store.open_stats().kept_shards, 2, "fault at {fault_at}");
            assert_eq!(store.open_stats().merged_shards, 0, "fault at {fault_at}");
            assert!(store.is_empty());
            drop(store);
            assert!(first.exists() && second.exists());

            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            assert_eq!(store.open_stats().merged_shards, 2);
            assert!(store.get(&key(7)).is_none());
            drop(store);
            assert!(!first.exists() && !second.exists());
            assert!(
                PackfileStore::open(&folder.0, "blobs", sc)
                    .unwrap()
                    .get(&key(7))
                    .is_none()
            );
        }
    }

    #[test]
    fn an_accepted_put_is_still_served_after_the_writer_fails_to_write_it() {
        faults::clear();
        let folder = TempDir::new("failed-write-keeps");
        let sc = scope("failed-write-keeps");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let retained = Arc::clone(&gate);
        let (claimed, batch_taken) = mpsc::channel();
        let claimed = Mutex::new(claimed);
        let options = PackfileOptions {
            before_batch: Some(WriterHook(Arc::new(move || {
                let _ = claimed.lock().unwrap().send(());
                let (open, turned) = &*retained;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = turned.wait(open).unwrap();
                }
                faults::fail_writes();
            }))),
            ..PackfileOptions::default()
        };
        let store = PackfileStore::open_with_options(&folder.0, "blobs", sc, options).unwrap();
        let (first, second) = (vec![9u8; 4096], vec![8u8; 2048]);
        assert!(store.put_waiting(
            key(1),
            Arc::from(first.clone()),
            false,
            Duration::ZERO,
            || false
        ));
        batch_taken.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(store.try_put(key(2), Arc::from(second.clone()), false));
        release(&gate);
        assert!(store.flush().is_err());
        let settled = Instant::now();
        while store.shared.pending.lock().unwrap().queued_bytes > 0 {
            assert!(settled.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(1));
        }

        assert!(store.write_failed());
        assert_eq!(store.get(&key(1)).unwrap(), first);
        assert_eq!(store.get(&key(2)).unwrap(), second);
        assert!(!store.try_put(key(3), Arc::from(vec![3u8; 64]), true));
        assert!(store.get(&key(3)).is_none());
        drop(store);
        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(reopened.get(&key(1)).is_none() && reopened.get(&key(2)).is_none());
    }

    fn drained(store: &PackfileStore) {
        let began = Instant::now();
        loop {
            {
                let waiting = store.shared.pending.lock().unwrap();
                if waiting.queued_bytes == 0 && waiting.queue.is_empty() {
                    return;
                }
            }
            assert!(began.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn failing_writer(
        armed: &Arc<AtomicBool>,
        gate: &Arc<(Mutex<bool>, Condvar)>,
    ) -> (PackfileOptions, Receiver<()>) {
        let (armed, retained) = (Arc::clone(armed), Arc::clone(gate));
        let (claimed, batch_taken) = mpsc::channel();
        let claimed = Mutex::new(claimed);
        let options = PackfileOptions {
            before_batch: Some(WriterHook(Arc::new(move || {
                if !armed.load(Ordering::SeqCst) {
                    return;
                }
                let _ = claimed.lock().unwrap().send(());
                let (open, turned) = &*retained;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = turned.wait(open).unwrap();
                }
                faults::fail_writes();
            }))),
            ..PackfileOptions::default()
        };
        (options, batch_taken)
    }

    #[test]
    fn a_put_queued_behind_a_failed_delete_of_its_key_is_served_once_the_writer_drains() {
        faults::clear();
        let folder = TempDir::new("failed-delete-put");
        let sc = scope("failed-delete-put");
        let armed = Arc::new(AtomicBool::new(false));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (options, batch_taken) = failing_writer(&armed, &gate);
        let store = PackfileStore::open_with_options(&folder.0, "blobs", sc, options).unwrap();
        let (previous, updated) = (vec![1u8; 512], vec![2u8; 768]);
        store.put(key(5), previous.clone()).unwrap();
        store.flush().unwrap();
        assert_eq!(store.len(), 1);

        armed.store(true, Ordering::SeqCst);
        store.delete(key(5));
        batch_taken.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(store.get(&key(5)).is_none());
        assert!(store.try_put(key(5), Arc::from(updated.clone()), false));
        release(&gate);
        drained(&store);

        assert!(store.write_failed());
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(&key(5)).unwrap(), updated);
        assert!(store.contains(&key(5)));
    }

    #[test]
    fn a_delete_after_the_writer_failed_hides_a_served_key_without_growing_pending() {
        faults::clear();
        let folder = TempDir::new("failed-delete-bound");
        let sc = scope("failed-delete-bound");
        let armed = Arc::new(AtomicBool::new(false));
        let gate = Arc::new((Mutex::new(true), Condvar::new()));
        let (options, _batch_taken) = failing_writer(&armed, &gate);
        let store = PackfileStore::open_with_options(&folder.0, "blobs", sc, options).unwrap();
        store.put(key(1), vec![1u8; 64]).unwrap();
        store.flush().unwrap();
        armed.store(true, Ordering::SeqCst);
        assert!(store.try_put(key(2), Arc::from(vec![2u8; 64]), true));
        assert!(store.flush().is_err());
        drained(&store);
        assert!(store.write_failed());
        let sizes = |store: &PackfileStore| {
            let waiting = store.shared.pending.lock().unwrap();
            (waiting.entries.len(), waiting.queue.len())
        };
        let (entries, queued) = sizes(&store);
        assert_eq!((entries, queued), (1, 0));

        for index in 100..1100 {
            store.delete(key(index));
        }
        assert_eq!(sizes(&store), (entries, queued));

        store.delete(key(1));
        store.delete(key(1));
        store.delete(key(2));
        assert!(store.get(&key(1)).is_none() && store.get(&key(2)).is_none());
        assert!(!store.contains(&key(1)) && !store.contains(&key(2)));
        assert_eq!(sizes(&store), (entries + 1, queued));
        drained(&store);
        assert_eq!(sizes(&store), (entries + 1, queued));
    }

    #[test]
    fn a_shard_listing_error_merges_no_shard() {
        faults::clear();
        let folder = TempDir::new("shard-listing");
        let sc = scope("shard-listing");
        let first = {
            let mut shard =
                PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "a").unwrap();
            shard.append(key(7), b"put-in-a").unwrap();
            shard.finish().unwrap()
        };
        let second = {
            let mut shard =
                PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "b").unwrap();
            shard.delete(key(7)).unwrap();
            shard.append(key(8), b"put-in-b").unwrap();
            shard.finish().unwrap()
        };

        faults::fail_listing_of(&first);
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        faults::clear();
        assert!(store.is_read_only());
        assert_eq!(store.open_stats().merged_shards, 0);
        assert!(store.open_stats().kept_shards >= 1);
        assert!(store.is_empty());
        drop(store);
        assert!(first.exists() && second.exists());

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.open_stats().merged_shards, 2);
        assert!(store.get(&key(7)).is_none());
        assert_eq!(store.get(&key(8)).unwrap(), b"put-in-b");
        drop(store);
        assert!(!first.exists() && !second.exists());
    }

    #[test]
    fn a_merged_shard_that_cannot_be_removed_holds_back_every_later_shard() {
        faults::clear();
        let folder = TempDir::new("shard-unlink");
        let sc = scope("shard-unlink");
        let first = {
            let mut shard =
                PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "a").unwrap();
            shard.append(key(7), b"put-in-a").unwrap();
            shard.finish().unwrap()
        };
        let second = {
            let mut shard =
                PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "b").unwrap();
            shard.delete(key(7)).unwrap();
            shard.finish().unwrap()
        };

        faults::fail_removes_of(&first);
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        faults::clear();
        assert_eq!(store.open_stats().merged_shards, 0);
        assert_eq!(store.open_stats().kept_shards, 2);
        assert!(store.get(&key(7)).is_none());
        drop(store);
        assert!(first.exists() && second.exists());

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.open_stats().merged_shards, 2);
        assert!(store.get(&key(7)).is_none());
        drop(store);
        assert!(!first.exists() && !second.exists());
        assert!(
            PackfileStore::open(&folder.0, "blobs", sc)
                .unwrap()
                .get(&key(7))
                .is_none()
        );
    }

    #[test]
    fn a_shard_that_cannot_be_removed_is_not_applied_and_its_store_writes_nothing() {
        faults::clear();
        let folder = TempDir::new("shard-unlink-ro");
        let sc = scope("shard-unlink-ro");
        let shard = {
            let mut shard =
                PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "a").unwrap();
            shard.append(key(7), b"put-in-a").unwrap();
            shard.finish().unwrap()
        };
        let payload = data_file_path(&folder.0, "blobs");
        let index = index_file_path(&folder.0, "blobs");

        faults::fail_removes_of(&shard);
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        faults::clear();
        assert!(store.is_read_only());
        assert!(store.open_stats().unlink_failed);
        assert_eq!(store.open_stats().kept_shards, 1);
        assert_eq!(store.open_stats().merged_shards, 0);
        assert!(store.get(&key(7)).is_none());
        let lens = (
            fs::metadata(&payload).unwrap().len(),
            fs::metadata(&index).unwrap().len(),
        );
        assert_eq!(lens.0, FILE_HEADER_LEN);
        store.delete(key(7));
        assert!(store.put(key(8), b"after".to_vec()).is_err());
        store.flush().unwrap();
        drop(store);
        assert_eq!(
            (
                fs::metadata(&payload).unwrap().len(),
                fs::metadata(&index).unwrap().len()
            ),
            lens
        );
        assert!(shard.exists());

        faults::fail_listing_of(&shard);
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        faults::clear();
        assert!(store.is_read_only());
        assert!(store.get(&key(7)).is_none());
        store.delete(key(7));
        store.flush().unwrap();
        drop(store);
        assert_eq!(
            (
                fs::metadata(&payload).unwrap().len(),
                fs::metadata(&index).unwrap().len()
            ),
            lens
        );

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(!store.is_read_only());
        assert!(!store.open_stats().unlink_failed);
        assert_eq!(store.open_stats().merged_shards, 1);
        assert!(!shard.exists());
        assert_eq!(store.get(&key(7)).unwrap(), b"put-in-a");
        store.delete(key(7));
        store.flush().unwrap();
        drop(store);
        for _ in 0..2 {
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            assert!(!store.is_read_only());
            assert!(store.get(&key(7)).is_none());
        }
    }

    #[test]
    fn a_shard_left_unmerged_on_open_keeps_a_later_delete_from_being_undone() {
        enum Held {
            Unreadable,
            Unlisted,
            Busy,
        }
        for retained in [Held::Unreadable, Held::Unlisted, Held::Busy] {
            faults::clear();
            let folder = TempDir::new("shard-unmerged-delete");
            let sc = scope("shard-unmerged-delete");
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            store.put(key(7), b"in-base".to_vec()).unwrap();
            store.flush().unwrap();
            drop(store);
            let shard = {
                let mut shard =
                    PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "a").unwrap();
                shard.append(key(7), b"put-in-shard-a").unwrap();
                shard.finish().unwrap()
            };
            let payload = data_file_path(&folder.0, "blobs");
            let index = index_file_path(&folder.0, "blobs");
            let shard_length = fs::metadata(&shard).unwrap().len();
            assert_ne!(shard_length, fs::metadata(&payload).unwrap().len());
            assert_ne!(shard_length, fs::metadata(&index).unwrap().len());
            let lens = (
                fs::metadata(&payload).unwrap().len(),
                fs::metadata(&index).unwrap().len(),
            );

            let holder = match retained {
                Held::Unreadable => {
                    faults::fail_reads_covering(Some(shard_length), 10);
                    None
                }
                Held::Unlisted => {
                    faults::fail_listing_of(&shard);
                    None
                }
                Held::Busy => {
                    let file = std::fs::File::open(&shard).unwrap();
                    file.try_lock().unwrap();
                    Some(file)
                }
            };
            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            faults::clear();
            assert!(store.is_read_only());
            assert!(store.open_stats().kept_shards + store.open_stats().busy_shards >= 1);
            assert_eq!(store.open_stats().merged_shards, 0);
            assert_eq!(store.get(&key(7)).unwrap(), b"in-base");
            store.delete(key(7));
            store.flush().unwrap();
            drop(store);
            drop(holder);
            assert_eq!(
                (
                    fs::metadata(&payload).unwrap().len(),
                    fs::metadata(&index).unwrap().len()
                ),
                lens
            );
            assert!(shard.exists());

            let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
            assert!(!store.is_read_only());
            assert_eq!(store.open_stats().merged_shards, 1);
            assert!(!shard.exists());
            assert_eq!(store.get(&key(7)).unwrap(), b"put-in-shard-a");
            store.delete(key(7));
            store.flush().unwrap();
            drop(store);
            for _ in 0..2 {
                let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
                assert!(!store.is_read_only());
                assert!(store.get(&key(7)).is_none());
            }
        }
    }

    #[test]
    fn a_shard_is_published_only_once_its_header_is_written_and_locked() {
        faults::clear();
        let folder = TempDir::new("shard-publish");
        let sc = scope("shard-publish");
        let visited = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (look, root) = (std::rc::Rc::clone(&visited), folder.0.clone());
        faults::on_shard_unpublished(move |creating| {
            let visible: Vec<String> = fs::read_dir(&root)
                .unwrap()
                .map(|this_folder| {
                    this_folder
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .filter(|item| item.starts_with("blobs.shard-"))
                .collect();
            let statistics = PackfileStore::open(&root, "blobs", sc)
                .unwrap()
                .open_stats()
                .clone();
            *look.borrow_mut() = Some((creating.exists(), visible, statistics));
        });
        let mut shard = PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "a").unwrap();
        let (existed, visible, statistics) = visited
            .borrow_mut()
            .take()
            .expect("the shard was looked at before it was published");
        assert!(existed);
        assert!(visible.is_empty(), "{visible:?}");
        assert_eq!(
            (
                statistics.merged_shards,
                statistics.busy_shards,
                statistics.kept_shards
            ),
            (0, 0, 0)
        );

        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(
            (
                store.open_stats().merged_shards,
                store.open_stats().busy_shards
            ),
            (0, 1)
        );
        drop(store);
        assert!(shard.path().exists());
        shard.append(key(1), b"published").unwrap();
        shard.finish().unwrap();
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(store.open_stats().merged_shards, 1);
        assert_eq!(store.get(&key(1)).unwrap(), b"published");
        let names: Vec<String> = fs::read_dir(&folder.0)
            .unwrap()
            .map(|this_folder| {
                this_folder
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|item| item.contains("shard-"))
            .collect();
        assert!(names.is_empty(), "{names:?}");
    }

    #[test]
    fn a_transient_read_error_keeps_the_entry_through_a_later_compaction() {
        faults::clear();
        let folder = TempDir::new("transient-read");
        let sc = scope("transient-read");
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        for index in 0..4u64 {
            store.put(key(index), vec![index as u8; 300]).unwrap();
        }
        store.flush().unwrap();

        faults::fail_reads_covering(None, record_offset(2, 300) + 80);
        assert_eq!(store.get_checked(&key(2)), ReadOutcome::IoError);
        faults::clear();
        assert_eq!(store.corrupt_reads(), 0);
        assert_eq!(store.len(), 4);
        store.compact().unwrap();
        assert_eq!(store.get(&key(2)).unwrap(), vec![2u8; 300]);
        drop(store);

        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert_eq!(reopened.open_stats().generation, 1);
        assert_eq!(reopened.len(), 4);
        for index in 0..4u64 {
            assert_eq!(reopened.get(&key(index)).unwrap(), vec![index as u8; 300]);
        }
    }

    #[test]
    fn a_put_waiting_for_room_rechecks_as_soon_as_waiters_are_woken() {
        faults::clear();
        let folder = TempDir::new("wake-waiters");
        let (mut options, gate) = held_writer(1 << 20);
        options.room_poll = Duration::from_secs(30);
        let store = Arc::new(
            PackfileStore::open_with_options(&folder.0, "blobs", scope("wake"), options).unwrap(),
        );
        let blob = |number: u8| Arc::<[u8]>::from(vec![number; 768 << 10]);
        assert!(store.try_put(key(1), blob(1), true));

        let stop = Arc::new(AtomicBool::new(false));
        let waiting = {
            let (store, stop) = (Arc::clone(&store), Arc::clone(&stop));
            thread::spawn(move || {
                let began = Instant::now();
                let put = store.put_waiting(key(3), blob(3), true, Duration::from_secs(60), || {
                    !stop.load(Ordering::Relaxed)
                });
                (put, began)
            })
        };
        thread::sleep(Duration::from_millis(200));
        let parked = !waiting.is_finished();
        stop.store(true, Ordering::Relaxed);
        let woken = Instant::now();
        wake_waiters();
        let (put, began) = waiting.join().unwrap();
        let (woke_in, waited) = (woken.elapsed(), began.elapsed());
        release(&gate);
        store.flush().unwrap();

        assert!(parked);
        assert!(!put);
        assert!(woke_in < Duration::from_secs(2), "{woke_in:?}");
        assert!(waited < Duration::from_secs(5), "{waited:?}");
    }

    fn patterned(length: usize, salt: u8) -> Vec<u8> {
        (0..length)
            .map(|index| (index % 251) as u8 ^ salt)
            .collect()
    }

    #[test]
    fn a_shard_record_larger_than_one_merge_chunk_streams_with_bounded_buffers_and_checks_its_crc()
    {
        faults::clear();
        let big = MERGE_CHUNK_BYTES + (3 << 20) + 17;
        let folder = TempDir::new("stream-merge");
        let sc = scope("stream-merge");
        {
            let mut shard =
                PackfileShardWriter::create_tagged(&folder.0, "blobs", sc, "big").unwrap();
            shard.append(key(0), &patterned(100, 1)).unwrap();
            shard.append(key(1), &patterned(big, 2)).unwrap();
            shard.append(key(2), &patterned(200, 3)).unwrap();
            shard.finish().unwrap();
        }
        faults::record_events();
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(each_index_write_follows_a_data_sync(&faults::take_events()));
        assert!(faults::merge_peak() <= MERGE_CHUNK_BYTES + STREAM_CHUNK_BYTES);
        assert_eq!(store.open_stats().merged_shard_records, 3);
        assert_eq!(store.get(&key(0)).unwrap(), patterned(100, 1));
        assert_eq!(store.get(&key(1)).unwrap(), patterned(big, 2));
        assert_eq!(store.get(&key(2)).unwrap(), patterned(200, 3));
        drop(store);
        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(!reopened.open_stats().rebuilt_index);
        assert_eq!(reopened.get(&key(1)).unwrap(), patterned(big, 2));
        drop(reopened);
        faults::clear();

        let bad = TempDir::new("stream-merge-crc");
        let shard_path = {
            let mut shard = PackfileShardWriter::create_tagged(&bad.0, "blobs", sc, "bad").unwrap();
            shard.append(key(0), &patterned(100, 1)).unwrap();
            shard.append(key(1), &patterned(big, 2)).unwrap();
            shard.append(key(2), &patterned(200, 3)).unwrap();
            shard.finish().unwrap()
        };
        let mut raw_bytes = fs::read(&shard_path).unwrap();
        let flip = (FILE_HEADER_LEN as usize + DATA_RECORD_HEAD + 100) + DATA_RECORD_HEAD + big / 2;
        raw_bytes[flip] ^= 0x40;
        fs::write(&shard_path, &raw_bytes).unwrap();
        let store = PackfileStore::open(&bad.0, "blobs", sc).unwrap();
        assert!(faults::merge_peak() <= MERGE_CHUNK_BYTES + STREAM_CHUNK_BYTES);
        assert_eq!(store.open_stats().merged_shard_records, 1);
        assert_eq!(store.get(&key(0)).unwrap(), patterned(100, 1));
        assert!(store.get(&key(1)).is_none());
        assert!(store.get(&key(2)).is_none());
        drop(store);
        let data_length = fs::metadata(bad.0.join("blobs.data")).unwrap().len();
        assert_eq!(
            data_length,
            FILE_HEADER_LEN + (DATA_RECORD_HEAD + 100) as u64
        );
        let reopened = PackfileStore::open(&bad.0, "blobs", sc).unwrap();
        assert!(reopened.get(&key(1)).is_none());
        assert_eq!(reopened.open_stats().truncated_data_bytes, 0);
    }

    #[test]
    fn delete_of_missing_key_writes_no_tombstone() {
        let folder = TempDir::new("delete-missing-noop");
        let sc = scope("delete-missing-noop");
        let store = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        store.put(key(1), b"present".to_vec()).unwrap();
        store.flush().unwrap();
        let data_before = fs::metadata(folder.0.join("blobs.data")).unwrap().len();
        let index_before = fs::metadata(folder.0.join("blobs.index")).unwrap().len();

        // Deleting absent keys (e.g. cold-boot cache misses) must not enqueue
        // pending entries or append pointless tombstones to .data/.index.
        for index in 10..60u64 {
            store.delete(key(index));
        }
        {
            let waiting = store.shared.pending.lock().unwrap();
            assert!(
                waiting.entries.is_empty(),
                "absent deletes must not populate pending.entries"
            );
            assert!(
                waiting.queue.is_empty(),
                "absent deletes must not enqueue WriteOp::Delete"
            );
        }
        store.flush().unwrap();
        assert_eq!(
            fs::metadata(folder.0.join("blobs.data")).unwrap().len(),
            data_before
        );
        assert_eq!(
            fs::metadata(folder.0.join("blobs.index")).unwrap().len(),
            index_before
        );

        // Deleting a key that IS present still writes a persistent tombstone.
        store.delete(key(1));
        store.flush().unwrap();
        assert!(store.get(&key(1)).is_none());
        drop(store);
        let reopened = PackfileStore::open(&folder.0, "blobs", sc).unwrap();
        assert!(reopened.get(&key(1)).is_none());
    }
}
