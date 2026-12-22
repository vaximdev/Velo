//! XGameSave: the user's game saves, kept on the host under the title's
//! data directory, next to persistent local storage (`runtime::Title::
//! saves`), never in the cache. A provider is a folder per user and
//! service configuration, a container a folder in it.
//!
//! An update is all or nothing, as documented: each one writes a complete
//! new version of the container (`v<N>.new/`, unchanged blobs hard-linked
//! from the previous version), flushed to disk, and one directory rename
//! commits it (`v<N>`); the highest committed version is the container.
//! A crash leaves the old version or the new one, never a mix; leftovers
//! are removed on sight. Deleting a container renames it away first.
//!
//! Names are exact: a version's `manifest` holds the container's name, its
//! display name and the blob names (blob `i` is the file `i`), so case,
//! characters the host forbids, reserved device names and length never
//! reach a file name. A container's folder is its name made safe (and
//! shortened) plus a hash of the exact name, so names differing only in
//! case get different folders. Offline there is no cloud copy, so nothing
//! ever needs a sync.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::env;
use std::ffi::{CString, c_char, c_void};
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Write as _;
use std::panic;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::{Condvar, Mutex};
use std::thread;
use std::thread::Builder;
use std::time::UNIX_EPOCH;
use velo_core::switch;

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};
use super::{storage, xuser};
use crate::runtime;

pub const PROVIDER: Guid = Guid::new(
    0x704c_3f58,
    0xe629,
    0x4cc2,
    [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2],
);
/// As the title (2026) asks for it; every slot it calls takes
/// the public API's arguments in the same order as under the provider's
/// own id (older titles).
pub const IID_2026: Guid = Guid::new(
    0x1bff_f3af,
    0xf14a,
    0x40a3,
    [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9],
);

pub static OBJECT: Object = Object::new("game save", &VTABLE);
pub const INTERFACES: &[Interface] =
    &[(PROVIDER, PROVIDER, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

// The public API's error codes.
pub const INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
pub const NO_ACCESS: HRESULT = 0x8083_0002_u32 as i32;
pub const OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
pub const UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
pub const QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
pub const BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
pub const BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;

/// Per user and title, as documented.
const QUOTA: u64 = 256 << 20;
/// What one update may write in all, as documented.
const MAX_UPDATE: usize = 16 << 20;
const MANIFEST: &str = "manifest";
/// Readable part of a container's folder name, at most.
const READABLE: usize = 100;

/// Every save operation, so none sees another's half-made version.
struct Saves {
    next: u64,
    serving: u64,
    worker: bool,
    pending: VecDeque<Submission>,
}

struct Submission {
    ticket: u64,
    update: Update,
    is_cancelled: Box<dyn FnOnce() -> bool + Send>,
    complete: Box<dyn FnOnce(HRESULT) + Send>,
}

static SAVES: Mutex<Saves> = Mutex::new(Saves {
    next: 0,
    serving: 0,
    worker: false,
    pending: VecDeque::new(),
});
static READY: Condvar = Condvar::new();

fn saves() -> MutexGuard<'static, Saves> {
    SAVES.lock().unwrap_or_else(|error| error.into_inner())
}

impl Saves {
    fn reserve(&mut self) -> u64 {
        let ticket = self.next;
        self.next += 1;
        ticket
    }
}

struct Turn;

impl Drop for Turn {
    fn drop(&mut self) {
        saves().serving += 1;
        READY.notify_all();
    }
}

fn saves_lock() -> Turn {
    let mut current_state = saves();
    let ticket = current_state.reserve();
    while current_state.serving != ticket {
        current_state = READY
            .wait(current_state)
            .unwrap_or_else(|error| error.into_inner());
    }
    Turn
}

fn drain(timeout: std::time::Duration) -> bool {
    use std::sync::TryLockError;
    use std::time::{Duration, Instant};

    let begin = Instant::now();
    let mut target = None;
    loop {
        let current_state = match SAVES.try_lock() {
            Ok(current_state) => Some(current_state),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        };
        if let Some(current_state) = current_state
            && current_state.serving >= *target.get_or_insert(current_state.next)
        {
            return true;
        }
        let remaining = timeout.saturating_sub(begin.elapsed());
        if remaining.is_zero() {
            return false;
        }
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

pub(super) fn drain_on_exit() {
    if !drain(std::time::Duration::from_secs(5)) {
        tracing::warn!(
            "game save: queued saves still unwritten after 5 s at exit; they may be lost"
        );
    }
}

struct WorkerGuard;

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        saves().worker = false;
        READY.notify_all();
    }
}

fn save_worker() {
    let _worker = WorkerGuard;
    loop {
        let mut current_state = saves();
        while !current_state
            .pending
            .front()
            .is_some_and(|task| task.ticket == current_state.serving)
        {
            current_state = READY
                .wait(current_state)
                .unwrap_or_else(|error| error.into_inner());
        }
        let task = current_state
            .pending
            .pop_front()
            .expect("front checked above");
        drop(current_state);
        let turn = Turn;
        let Submission {
            update,
            is_cancelled,
            complete,
            ..
        } = task;
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            (!is_cancelled()).then(|| update.submit(&turn))
        }));
        let status_code = match result {
            Ok(Some(status_code)) => status_code,
            Ok(None) => continue,
            Err(_) => E_FAIL,
        };
        drop(turn);
        let _ = panic::catch_unwind(AssertUnwindSafe(|| complete(status_code)));
    }
}

fn async_gamesave_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    switch::word_in(
        "VELO_ASYNC_GAMESAVE",
        value,
        &["0", "off", "false", "no", "1", "on", "true", "yes"],
    )
    .is_none_or(|word| !matches!(word, "0" | "off" | "false" | "no"))
}

fn async_gamesave() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        velo_loader::set_before_detach(drain_on_exit);
        let on = async_gamesave_enabled(env::var_os("VELO_ASYNC_GAMESAVE").as_deref());
        tracing::info!(
            on,
            "game save: submits written off the title thread (VELO_ASYNC_GAMESAVE)"
        );
        on
    })
}

/// Runs `f` while no save is being written: the bug bundle reads the newest one under it.
pub(crate) fn with_saves_locked(callback: &mut dyn FnMut()) {
    let _saves = saves_lock();
    callback();
}

/// `name` as a file name: letters, digits, `-` and `_` stay, every other
/// byte becomes `%XX`. The result never contains a dot.
fn file_name(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (byte as char).to_string(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// The name behind a file name from [`file_name`]; `None` for other files.
fn decode(file: &str) -> Option<String> {
    if file.contains('.') {
        return None;
    }
    let mut output = Vec::new();
    let mut raw_bytes = file.bytes();
    while let Some(byte) = raw_bytes.next() {
        if byte == b'%' {
            let hex = [raw_bytes.next()?, raw_bytes.next()?];
            output.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            output.push(byte);
        }
    }
    String::from_utf8(output).ok()
}

/// The container's folder: its name made safe, cut short, then `~` and a
/// hash of the exact name (64-bit FNV-1a, stable across builds).
fn container_dir(root: &Path, name: &str) -> PathBuf {
    let digest = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable = file_name(name);
    readable.truncate(READABLE); // ASCII only
    root.join(format!("{readable}~{digest:016x}"))
}

/// Documented: the path part (up to the last `/`) letters, digits, `_` and
/// `/`; the file part letters, digits, `_`, `.` and `-`, not empty, not
/// ending in `.`, no `..`; 256 characters at most.
fn valid_container(name: &str) -> bool {
    let (file_path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && file_path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// A committed version of a container.
struct Version {
    dir: PathBuf,
    /// Includes occupied newer numbers whose version could not be read.
    highest: u64,
    name: String,
    display: String,
    /// Blob names; blob `i` is the file `i`.
    blobs: Vec<String>,
}

impl Version {
    fn blob(&self, number: usize) -> PathBuf {
        self.dir.join(number.to_string())
    }

    fn sizes(&self) -> Vec<(String, u64)> {
        let size = |i| fs::metadata(self.blob(i)).map_or(0, |value| value.len());
        let blobs = self.blobs.iter().enumerate();
        blobs.map(|(i, n)| (n.clone(), size(i))).collect()
    }
}

/// The manifest: length-prefixed strings (u32 LE): container name, display
/// name, then each blob name.
fn manifest(name: &str, display: &str, blobs: &[&str]) -> Vec<u8> {
    let mut output = Vec::new();
    for item in [name, display].into_iter().chain(blobs.iter().copied()) {
        output.extend_from_slice(&(item.len() as u32).to_le_bytes());
        output.extend_from_slice(item.as_bytes());
    }
    output
}

fn parse_manifest(raw_bytes: &[u8]) -> Option<Vec<String>> {
    let mut output = Vec::new();
    let mut remainder = raw_bytes;
    while !remainder.is_empty() {
        let (length, tail) = remainder.split_first_chunk::<4>()?;
        let length = u32::from_le_bytes(*length) as usize;
        output.push(String::from_utf8(tail.get(..length)?.to_vec()).ok()?);
        remainder = &tail[length..];
    }
    (output.len() >= 2).then_some(output)
}

fn version_number(name: &str) -> Option<u64> {
    let digits = name.strip_prefix('v')?;
    if digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

/// Save recovery rule: establish a readable version before pruning
/// any older one. A broken newer directory keeps its number, not its priority.
fn current(folder: &Path) -> io::Result<Option<Version>> {
    let mut committed = Vec::new();
    let mut highest = 0;
    for record in fs::read_dir(folder)? {
        let record = record?;
        let file = record.file_name();
        let file = file.to_string_lossy();
        if let Some(n) = version_number(&file) {
            highest = highest.max(n);
            if record.file_type()?.is_dir() {
                committed.push(n);
            }
        } else if file.strip_suffix(".new").and_then(version_number).is_some() {
            let _ = fs::remove_dir_all(record.path());
        }
    }
    committed.sort_unstable_by(|first, second| second.cmp(first));
    for (index, number) in committed.iter().enumerate() {
        let file_path = folder.join(format!("v{number}"));
        let manifest = match fs::read(file_path.join(MANIFEST)) {
            Ok(raw_bytes) => raw_bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let Some(mut names) = parse_manifest(&manifest) else {
            continue;
        };
        let blobs = names.split_off(2);
        let Ok([name, display]) = <[String; 2]>::try_from(names) else {
            continue;
        };
        let expected = container_dir(Path::new(""), &name);
        if !folder
            .file_name()
            .zip(expected.file_name())
            .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
        {
            continue;
        }
        let complete =
            (0..blobs.len()).try_fold(true, |succeeded, second| -> io::Result<bool> {
                match fs::metadata(file_path.join(second.to_string())) {
                    Ok(m) => Ok(succeeded && m.is_file()),
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                }
            })?;
        if !complete {
            continue;
        }
        for previous in &committed[index + 1..] {
            let _ = fs::remove_dir_all(folder.join(format!("v{previous}")));
        }
        return Ok(Some(Version {
            dir: file_path,
            highest,
            name,
            display,
            blobs,
        }));
    }
    if highest == 0 {
        Ok(None)
    } else {
        Err(io::Error::new(
            ErrorKind::InvalidData,
            "no complete committed save version",
        ))
    }
}

/// The version of container `name` in `dir`; none for a missing container
/// or another name that hashes alike.
fn current_named(folder: &Path, name: &str) -> io::Result<Option<Version>> {
    match current(folder) {
        Ok(v) => Ok(v.filter(|item| item.name == name)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A blob of a new version: new data, or the previous version's file.
enum Source<'a> {
    Data(&'a [u8]),
    Kept(PathBuf),
}

/// Writes version `number` of the container in `dir` and commits it.
fn commit(
    folder: &Path,
    number: u64,
    name: &str,
    display: &str,
    blobs: &[(&str, Source<'_>)],
) -> io::Result<()> {
    let staged = folder.join(format!("v{number}.new"));
    if staged.exists() {
        fs::remove_dir_all(&staged)?;
    }
    fs::create_dir_all(&staged)?;
    let write = |file_path: PathBuf, raw_bytes: &[u8]| -> io::Result<()> {
        let mut file = File::create(file_path)?;
        file.write_all(raw_bytes)?;
        file.sync_all()
    };
    for (index, (_, source)) in blobs.iter().enumerate() {
        let file_path = staged.join(index.to_string());
        match source {
            Source::Data(payload) => write(file_path, payload)?,
            // Files are never changed in place, so sharing one is safe.
            Source::Kept(retained) => fs::hard_link(retained, &file_path)
                .or_else(|_| fs::copy(retained, &file_path).map(drop))?,
        }
    }
    let names: Vec<&str> = blobs.iter().map(|(n, _)| *n).collect();
    write(staged.join(MANIFEST), &manifest(name, display, &names))?;
    fs::rename(&staged, folder.join(format!("v{number}")))?;
    Ok(())
}

/// The containers under a provider's root, by exact name; containers in
/// the old one-file-per-blob layout are converted first.
fn containers(root: &Path) -> Vec<(String, PathBuf)> {
    let mut output = Vec::new();
    for record in fs::read_dir(root).into_iter().flatten().flatten() {
        let file_path = record.path();
        let file = record.file_name().to_string_lossy().into_owned();
        if !file_path.is_dir() {
            continue;
        }
        if file.ends_with(".gone") {
            let _ = fs::remove_dir_all(&file_path);
        } else if file.contains('~') {
            if let Ok(Some(v)) = current(&file_path) {
                output.push((v.name, file_path));
            }
        } else if let Some(name) = decode(&file)
            && let Some(folder) = migrate(root, &name, &file_path)
        {
            output.push((name, folder));
        }
    }
    output.sort();
    output
}

/// Moves a container of the old layout (blob files named by encoded name,
/// a `.display` file) into a committed version, then removes it.
fn migrate(root: &Path, name: &str, previous: &Path) -> Option<PathBuf> {
    let folder = container_dir(root, name);
    let finished = current_named(&folder, name).ok()?.is_some(); // a crash after the commit
    if !finished {
        let display = fs::read_to_string(previous.join(".display")).unwrap_or_default();
        let mut blobs: Vec<(String, Vec<u8>)> = fs::read_dir(previous)
            .ok()?
            .flatten()
            .filter_map(|item| {
                let blob = decode(item.file_name().to_str()?)?;
                Some((blob, fs::read(item.path()).ok()?))
            })
            .collect();
        blobs.sort();
        let sources: Vec<_> = blobs
            .iter()
            .map(|(n, d)| (n.as_str(), Source::Data(d)))
            .collect();
        commit(&folder, 1, name, &display, &sources).ok()?;
    }
    fs::remove_dir_all(previous).ok()?;
    tracing::debug!(container = name, "game save: moved to the versioned layout");
    Some(folder)
}

fn used_bytes(root: &Path) -> u64 {
    containers(root)
        .iter()
        .filter_map(|(name, folder)| current_named(folder, name).ok().flatten())
        .map(|item| item.sizes().iter().map(|(_, size)| size).sum::<u64>())
        .sum()
}

struct Provider {
    root: PathBuf,
}
struct Container {
    name: String,
    dir: PathBuf,
}
#[derive(Clone)]
struct Update {
    name: String,
    dir: PathBuf,
    display: Option<String>,
    /// Blob writes (`Some`) and deletions (`None`), in order.
    changes: Vec<(String, Option<Vec<u8>>)>,
}

/// A handle we gave out.
fn get<'a, T>(raw_handle: *const T) -> Option<&'a T> {
    // SAFETY: handles are boxes we created and the title has not closed.
    unsafe { raw_handle.as_ref() }
}
fn give<T>(value: T) -> *mut T {
    Box::into_raw(Box::new(value))
}
fn take<T>(raw_handle: *mut T) {
    if !raw_handle.is_null() {
        // SAFETY: as in `get`; closing ends the handle.
        drop(unsafe { Box::from_raw(raw_handle) });
    }
}

impl Provider {
    /// The provider for the only user and `config` (the service
    /// configuration id), under `saves`. An empty id names no
    /// configuration, like none: as a folder name it would be the user's
    /// folder itself, where the other configurations' folders are.
    fn open(saves: &Path, config: Option<&str>) -> Result<Provider, HRESULT> {
        let config = config
            .filter(|this_config| !this_config.is_empty())
            .unwrap_or("default");
        let root = saves
            .join(format!("{:016X}", xuser::XUID))
            .join(file_name(config));
        fs::create_dir_all(&root).map_err(|_| NO_ACCESS)?;
        let _saves = saves_lock();
        containers(&root); // converts old containers now
        Ok(Provider { root })
    }

    fn remaining(&self) -> u64 {
        let _saves = saves_lock();
        remaining(&self.root)
    }

    fn container(&self, name: &str) -> Container {
        Container {
            name: name.to_owned(),
            dir: container_dir(&self.root, name),
        }
    }
}

/// Quota left under a provider's root, or less if the host disk is fuller.
fn remaining(root: &Path) -> u64 {
    QUOTA
        .saturating_sub(used_bytes(root))
        .min(storage::disk_free(root))
}

/// Why an update writing `written` bytes, `replaced` of them over blobs it
/// replaces, does not fit: past the per-user quota (`used` bytes kept), or
/// past the host disk's `free` bytes, which is not the user's quota (the
/// new version is written before the old one goes, so nothing it replaces
/// counts there).
fn no_room(stored: u64, replaced: u64, consumed: u64, free: u64) -> Option<HRESULT> {
    if stored > QUOTA.saturating_sub(consumed) + replaced {
        Some(QUOTA_EXCEEDED)
    } else if stored > free {
        Some(OUT_OF_LOCAL_STORAGE)
    } else {
        None
    }
}

fn io_error(dir: &Path, e: &io::Error) -> HRESULT {
    tracing::warn!(dir = %dir.display(), %e, "game save: failed");
    if e.kind() == ErrorKind::StorageFull {
        OUT_OF_LOCAL_STORAGE
    } else {
        NO_ACCESS
    }
}

impl Update {
    /// Applies the update as one new version of the container.
    fn submit(&self, _turn: &Turn) -> HRESULT {
        let current = match current(&self.dir) {
            Ok(v) => v,
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return io_error(&self.dir, &error),
        };
        if current
            .as_ref()
            .is_some_and(|this_current| this_current.name != self.name)
        {
            // Another container's name hashes alike: never mix the two.
            return NO_ACCESS;
        }
        // The blobs after the update: name → new data or the kept file.
        let mut blobs: Vec<(&str, Source<'_>)> = current
            .iter()
            .flat_map(|this_current| {
                let retained = this_current.blobs.iter().enumerate();
                retained.map(|(i, n)| (n.as_str(), Source::Kept(this_current.blob(i))))
            })
            .collect();
        for (name, payload) in &self.changes {
            blobs.retain(|(n, _)| n != name);
            if let Some(payload) = payload {
                blobs.push((name, Source::Data(payload)));
            }
        }
        blobs.sort_by(|first, second| first.0.cmp(second.0));
        let stored: usize = blobs
            .iter()
            .map(|(_, s)| match s {
                Source::Data(data) => data.len(),
                Source::Kept(_) => 0,
            })
            .sum();
        if stored > MAX_UPDATE {
            return UPDATE_TOO_BIG;
        }
        let replaced: u64 = current.as_ref().map_or(0, |this_current| {
            let sizes = this_current.sizes();
            let modified = sizes
                .iter()
                .filter(|(n, _)| self.changes.iter().any(|(c, _)| c == n));
            modified.map(|(_, size)| size).sum()
        });
        let root = self.dir.parent().unwrap_or(&self.dir);
        let free = storage::disk_free(root);
        if let Some(status_code) = no_room(stored as u64, replaced, used_bytes(root), free) {
            return status_code;
        }
        let display = self.display.as_deref();
        let display = display.or(current
            .as_ref()
            .map(|this_current| this_current.display.as_str()));
        let Some(number) = current
            .as_ref()
            .map_or(Some(1), |this_current| this_current.highest.checked_add(1))
        else {
            return NO_ACCESS;
        };
        if let Err(error) = commit(&self.dir, number, &self.name, display.unwrap_or(""), &blobs) {
            return io_error(&self.dir, &error);
        }
        // The old version is garbage now; a crash here leaves it for later.
        if let Some(previous) = &current {
            let _ = fs::remove_dir_all(&previous.dir);
        }
        S_OK
    }
}

#[cfg(test)]
#[test]
fn a_bad_newer_version_does_not_displace_the_last_complete_save() {
    let unique = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = env::temp_dir().join(format!("velo-recover-{}-{unique}", std::process::id()));
    let folder = container_dir(&root, "test");
    commit(
        &folder,
        1,
        "test",
        "",
        &[("checkpoint", Source::Data(b"last good"))],
    )
    .unwrap();
    fs::create_dir(folder.join("v2")).unwrap();
    fs::write(folder.join("v2/manifest"), b"torn").unwrap();
    fs::create_dir(folder.join("v3")).unwrap();
    fs::write(
        folder.join("v3/manifest"),
        manifest("test", "", &["missing"]),
    )
    .unwrap();
    commit(
        &folder,
        4,
        "another slot",
        "",
        &[("checkpoint", Source::Data(b"wrong slot"))],
    )
    .unwrap();
    fs::create_dir(folder.join("v09")).unwrap();
    let container = Container {
        dir: folder.clone(),
        name: "test".into(),
    };
    assert_eq!(read(&container, None).unwrap()[0].1, b"last good");
    let update = Update {
        dir: folder.clone(),
        name: "test".into(),
        display: None,
        changes: vec![("checkpoint".into(), Some(b"next".to_vec()))],
    };
    assert_eq!(update.submit(&saves_lock()), S_OK);
    assert!(folder.join("v5/manifest").is_file());
    assert_eq!(read(&container, None).unwrap()[0].1, b"next");
    assert!(folder.join("v09").is_dir());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
fn test_root(marker: &str) -> PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = env::temp_dir().join(format!("velo-{marker}-{}-{unique}", std::process::id()));
    fs::create_dir(&root).unwrap();
    root
}

#[cfg(test)]
fn test_block() -> Box<AsyncBlock> {
    Box::new(AsyncBlock {
        queue: ptr::null(),
        context: ptr::null_mut(),
        callback: None,
        internal: [0; 4],
    })
}

#[cfg(test)]
#[test]
fn queued_submits_own_their_data_and_precede_reads_and_deletes() {
    use xasync::{E_PENDING, XAsyncGetStatus};

    let root = test_root("fifo");
    let container = Container {
        dir: container_dir(&root, "slot"),
        name: "slot".into(),
    };
    let update = Update {
        dir: container.dir.clone(),
        name: container.name.clone(),
        display: None,
        changes: vec![("a".into(), Some(vec![1])), ("b".into(), Some(vec![1]))],
    };
    let (mut left, mut right, mut error) = (test_block(), test_block(), test_block());
    let (first, second, failed) = (&raw mut *left, &raw mut *right, &raw mut *error);
    let busy = saves_lock();
    let raw_handle = give(update.clone());
    assert_eq!(submit_async(&OBJECT, raw_handle, first), S_OK);
    close_update(&OBJECT, raw_handle);
    let mut following = update.clone();
    following.changes = vec![("b".into(), Some(vec![2]))];
    assert_eq!(submit_async(&OBJECT, &following, second), S_OK);
    following.name = "wrong slot".into();
    assert_eq!(submit_async(&OBJECT, &following, failed), S_OK);
    assert_eq!(XAsyncGetStatus(first, false), E_PENDING);
    assert_eq!(XAsyncGetStatus(second, false), E_PENDING);
    assert_eq!(XAsyncGetStatus(failed, false), E_PENDING);
    assert!(!container.dir.exists());
    assert!(!drain(std::time::Duration::from_millis(10)));
    drop(busy);

    let result = read(&container, None);
    assert_eq!(XAsyncGetStatus(first, false), S_OK);
    assert_eq!(XAsyncGetStatus(second, false), S_OK);
    assert_eq!(XAsyncGetStatus(failed, true), NO_ACCESS);
    assert_eq!(submit_result(&OBJECT, first), S_OK);
    assert_eq!(submit_result(&OBJECT, failed), NO_ACCESS);
    assert_eq!(
        result.unwrap(),
        vec![("a".into(), vec![1]), ("b".into(), vec![2])]
    );

    let busy = saves_lock();
    assert_eq!(submit_async(&OBJECT, &update, first), S_OK);
    drop(busy);
    let deleted = delete(&root, &container.name);
    assert_eq!(XAsyncGetStatus(first, true), S_OK);
    assert_eq!(deleted, S_OK);
    assert_eq!(read(&container, None), Err(BLOB_NOT_FOUND));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn container_queries_wait_for_queued_submits() {
    let root = test_root("query");
    let container = Container {
        dir: container_dir(&root, "slot"),
        name: "slot".into(),
    };
    let update = Update {
        dir: container.dir.clone(),
        name: container.name.clone(),
        display: Some("Slot".into()),
        changes: vec![("checkpoint".into(), Some(vec![5; 3]))],
    };
    let mut block = test_block();
    let busy = saves_lock();
    assert_eq!(submit_async(&OBJECT, &update, &raw mut *block), S_OK);
    drop(busy);
    extern "system" fn found(
        container_details: *const ContainerInfo,
        visited: *mut c_void,
    ) -> bool {
        let details = unsafe { &*container_details };
        unsafe { *visited.cast::<(u32, u64)>() = (details.blob_count, details.total_size) };
        true
    }
    let mut visited = (0u32, 0u64);
    report(&root, |n| n == "slot", (&raw mut visited).cast(), found);
    assert_eq!(visited, (1, 3));
    assert_eq!(xasync::XAsyncGetStatus(&raw mut *block, true), S_OK);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn cancelling_a_queued_submit_skips_the_write_and_releases_its_turn() {
    let root = test_root("cancel");
    let update = Update {
        dir: container_dir(&root, "slot"),
        name: "slot".into(),
        display: None,
        changes: vec![("checkpoint".into(), Some(vec![1]))],
    };
    let mut block = test_block();
    let pointer = &raw mut *block;
    let busy = saves_lock();
    assert_eq!(submit_async(&OBJECT, &update, pointer), S_OK);
    xasync::XAsyncCancel(pointer);
    drop(busy);
    let _next = saves_lock();
    assert_eq!(xasync::XAsyncGetStatus(pointer, false), xasync::E_ABORT);
    assert!(!update.dir.exists());
    fs::remove_dir(root).unwrap();
}

#[cfg(test)]
#[test]
fn panicking_jobs_complete_and_do_not_stop_the_worker() {
    let root = test_root("panic");
    let update = Update {
        dir: container_dir(&root, "slot"),
        name: "slot".into(),
        display: None,
        changes: Vec::new(),
    };
    let (send, receive) = std::sync::mpsc::channel();
    let (panic_result, next_result, last_result) = (send.clone(), send.clone(), send);
    let tasks: Vec<(
        Box<dyn FnOnce() -> bool + Send>,
        Box<dyn FnOnce(HRESULT) + Send>,
    )> = vec![
        (
            Box::new(|| panic!("test cancellation panic")),
            Box::new(move |status_code| panic_result.send((0, status_code)).unwrap()),
        ),
        (
            Box::new(|| false),
            Box::new(move |status_code| next_result.send((1, status_code)).unwrap()),
        ),
        (
            Box::new(|| false),
            Box::new(|_| panic!("test completion panic")),
        ),
        (
            Box::new(|| false),
            Box::new(move |status_code| last_result.send((3, status_code)).unwrap()),
        ),
    ];
    let busy = saves_lock();
    let mut current_state = saves();
    if !current_state.worker {
        Builder::new()
            .name("game-save".into())
            .spawn(save_worker)
            .unwrap();
        current_state.worker = true;
    }
    for (index, (is_cancelled, complete)) in tasks.into_iter().enumerate() {
        let mut update = update.clone();
        update.changes = vec![("checkpoint".into(), Some(vec![index as u8]))];
        let ticket = current_state.reserve();
        current_state.pending.push_back(Submission {
            ticket,
            update,
            is_cancelled,
            complete,
        });
    }
    drop(current_state);
    drop(busy);

    let timeout = std::time::Duration::from_secs(10);
    assert_eq!(receive.recv_timeout(timeout), Ok((0, E_FAIL)));
    assert_eq!(receive.recv_timeout(timeout), Ok((1, S_OK)));
    assert_eq!(receive.recv_timeout(timeout), Ok((3, S_OK)));
    let container = Container {
        dir: update.dir.clone(),
        name: update.name.clone(),
    };
    assert_eq!(
        read(&container, None).unwrap(),
        vec![("checkpoint".into(), vec![3])]
    );
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn spawn_failure_allows_immediate_callback_to_reenter_saves() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    extern "system" fn callback(_: *mut AsyncBlock) {
        let _turn = saves_lock();
        CALLS.fetch_add(1, Ordering::SeqCst);
    }
    let mut queue = ptr::null();
    assert_eq!(xasync::XTaskQueueCreate(0, 3, &mut queue), S_OK);
    let mut block = AsyncBlock {
        queue,
        context: ptr::null_mut(),
        callback: Some(callback),
        internal: [0; 4],
    };
    assert_eq!(spawn_failed(saves(), &raw mut block), S_OK);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(submit_result(&OBJECT, &raw mut block), NO_ACCESS);
    xasync::XTaskQueueCloseHandle(queue);
}

#[cfg(test)]
#[test]
fn drain_times_out_even_with_the_queue_locked() {
    let _locked = saves();
    assert!(!drain(std::time::Duration::from_millis(10)));
}

#[cfg(test)]
#[test]
fn drain_on_exit_writes_every_queued_save_before_returning() {
    let root = test_root("drain");
    let container = Container {
        dir: container_dir(&root, "slot"),
        name: "slot".into(),
    };
    let mut blocks: Vec<Box<AsyncBlock>> = (0..4).map(|_| test_block()).collect();
    let busy = saves_lock();
    for (index, block) in blocks.iter_mut().enumerate() {
        let update = Update {
            dir: container.dir.clone(),
            name: container.name.clone(),
            display: None,
            changes: vec![(format!("blob{index}"), Some(vec![index as u8; 4]))],
        };
        assert_eq!(submit_async(&OBJECT, &update, &raw mut **block), S_OK);
    }
    let release = thread::spawn(move || {
        thread::sleep(std::time::Duration::from_millis(50));
        drop(busy);
    });
    drain_on_exit();
    let landed = current_named(&container.dir, &container.name)
        .unwrap()
        .expect("drained saves are on disk");
    assert_eq!(landed.blobs, ["blob0", "blob1", "blob2", "blob3"]);
    for block in &mut blocks {
        assert_eq!(xasync::XAsyncGetStatus(&raw mut **block, true), S_OK);
    }
    release.join().unwrap();
    let expected: Vec<(String, Vec<u8>)> = (0..4)
        .map(|index| (format!("blob{index}"), vec![index as u8; 4]))
        .collect();
    assert_eq!(read(&container, None).unwrap(), expected);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn async_gamesave_defaults_on_and_has_a_kill_switch() {
    use std::ffi::OsStr;
    assert!(async_gamesave_enabled(None));
    for enabled in ["", "1", "on", "TRUE", "yes", "bogus"] {
        assert!(
            async_gamesave_enabled(Some(OsStr::new(enabled))),
            "{enabled}"
        );
    }
    for off in ["0", "off", "False", " no "] {
        assert!(!async_gamesave_enabled(Some(OsStr::new(off))), "{off}");
    }
}

/// Deletes a container: renamed away (one step), then removed.
fn delete(root: &Path, name: &str) -> HRESULT {
    let _saves = saves_lock();
    let folder = container_dir(root, name);
    match current_named(&folder, name) {
        Ok(Some(_)) => {}
        Ok(None) => return S_OK,
        Err(error) => return io_error(&folder, &error),
    }
    let missing = folder.with_extension("gone");
    let _ = fs::remove_dir_all(&missing);
    if let Err(error) = fs::rename(&folder, &missing) {
        return io_error(&folder, &error);
    }
    let _ = fs::remove_dir_all(&missing);
    S_OK
}

/// Reads the named blobs (all of them for `None`) of a container.
fn read(
    container: &Container,
    names: Option<Vec<String>>,
) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _saves = saves_lock();
    let version = current_named(&container.dir, &container.name)
        .map_err(|error| io_error(&container.dir, &error))?
        .ok_or(BLOB_NOT_FOUND)?;
    let names = names.unwrap_or_else(|| version.blobs.clone());
    names
        .into_iter()
        .map(|name| {
            let ok_or_result = version
                .blobs
                .iter()
                .position(|this_blob| *this_blob == name)
                .ok_or(BLOB_NOT_FOUND)?;
            let payload = fs::read(version.blob(ok_or_result))
                .map_err(|error| io_error(&container.dir, &error))?;
            Ok((name, payload))
        })
        .collect()
}

/// One blob as the public API lays it out: name, size, data.
const BLOB: usize = 24;

/// Blobs laid out as the title reads them: the blob array, then each name
/// (NUL-terminated) and its data, with pointers `base` plus offset.
fn layout(blobs: &[(String, Vec<u8>)], base: usize) -> Vec<u8> {
    let mut output = vec![0u8; blobs.len() * BLOB];
    for (index, (name, payload)) in blobs.iter().enumerate() {
        let name_at = base + output.len();
        output.extend_from_slice(name.as_bytes());
        output.push(0);
        let data_at = base + output.len();
        output.extend_from_slice(payload);
        let record = &mut output[index * BLOB..(index + 1) * BLOB];
        record[..8].copy_from_slice(&name_at.to_le_bytes());
        record[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        record[16..].copy_from_slice(&data_at.to_le_bytes());
    }
    output
}

/// The names a title passes (`count` strings, or all blobs if null).
fn names(names: *const *const c_char, total: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    // SAFETY: the title passes `count` strings.
    let names = unsafe { slice::from_raw_parts(names, total as usize) };
    Some(
        names
            .iter()
            .map(|&name| text(name).unwrap_or_default())
            .collect(),
    )
}

type This = *const Object;
type ContainerCallback = extern "system" fn(*const ContainerInfo, *mut c_void) -> bool;
type BlobCallback = extern "system" fn(*const BlobInfo, *mut c_void) -> bool;

#[repr(C)]
pub struct ContainerInfo {
    pub name: *const c_char,
    pub display_name: *const c_char,
    pub blob_count: u32,
    pub total_size: u64,
    pub last_modified: i64,
    pub needs_sync: bool,
}

#[repr(C)]
pub struct BlobInfo {
    pub name: *const c_char,
    pub size: u32,
}

/// Calls `callback` with the information of each container that passes
/// `keep` until it returns false; never under our lock (it may call us).
fn report(
    root: &Path,
    keep: impl Fn(&str) -> bool,
    context: *mut c_void,
    callback: ContainerCallback,
) {
    let infos: Vec<(CString, CString, u32, u64, i64)> = {
        let _saves = saves_lock();
        containers(root)
            .into_iter()
            .filter(|(name, _)| keep(name))
            .filter_map(|(name, folder)| current_named(&folder, &name).ok().flatten())
            .map(|item| {
                let modified = fs::metadata(item.dir.join(MANIFEST))
                    .and_then(|value| value.modified())
                    .ok()
                    .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |value| value.as_secs() as i64);
                let size = item.sizes().iter().map(|(_, s)| s).sum();
                let total = item.blobs.len() as u32;
                (
                    cstring(&item.name),
                    cstring(&item.display),
                    total,
                    size,
                    modified,
                )
            })
            .collect()
    };
    for (name, display, blob_count, total_size, last_modified) in &infos {
        let container_details = ContainerInfo {
            name: name.as_ptr(),
            display_name: display.as_ptr(),
            blob_count: *blob_count,
            total_size: *total_size,
            last_modified: *last_modified,
            needs_sync: false,
        };
        if !callback(&container_details, context) {
            break;
        }
    }
}

fn cstring(contents: &str) -> CString {
    CString::new(contents.replace('\0', "")).unwrap_or_default()
}

static INIT: u8 = 0;
static QUOTA_CALL: u8 = 0;
static DELETE: u8 = 0;
static READ: u8 = 0;
static SUBMIT: u8 = 0;

extern "system" fn initialize_async(
    _: This,
    _user: *const c_void,
    config: *const c_char,
    _sync_on_demand: bool,
    block: *mut AsyncBlock,
) -> HRESULT {
    let saves = runtime::title().saves();
    let result = if saves
        .parent()
        .is_none_or(|value| value.as_os_str().is_empty())
    {
        Err(NO_ACCESS)
    } else {
        Provider::open(&saves, text(config).as_deref())
            .map(|provider| xasync::bytes(give(provider)))
    };
    xasync::finished_with(block, (&raw const INIT).cast(), result)
}
extern "system" fn initialize_result(
    _: This,
    block: *mut AsyncBlock,
    provider: *mut *mut Provider,
) -> HRESULT {
    xasync::result(block, (&raw const INIT).cast(), provider)
}
extern "system" fn close_provider(_: This, provider: *mut Provider) {
    take(provider);
}

extern "system" fn quota_async(
    _: This,
    provider: *const Provider,
    block: *mut AsyncBlock,
) -> HRESULT {
    let result = get(provider)
        .ok_or(E_INVALIDARG)
        .map(|item| xasync::bytes(item.remaining() as i64));
    xasync::finished_with(block, (&raw const QUOTA_CALL).cast(), result)
}
extern "system" fn quota_result(_: This, block: *mut AsyncBlock, output: *mut i64) -> HRESULT {
    xasync::result(block, (&raw const QUOTA_CALL).cast(), output)
}

extern "system" fn delete_async(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    block: *mut AsyncBlock,
) -> HRESULT {
    let status_code = match (get(provider), text(name)) {
        (Some(p), Some(name)) if valid_container(&name) => delete(&p.root, &name),
        (Some(_), Some(_)) => INVALID_CONTAINER_NAME,
        _ => E_INVALIDARG,
    };
    xasync::finished(block, (&raw const DELETE).cast(), status_code)
}
extern "system" fn delete_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const DELETE).cast(), 0, none, none.cast())
}

/// Reports the container if it exists; a missing one is no error, the
/// callback just does not run.
extern "system" fn container_info(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(name), Some(callback)) = (get(provider), text(name), callback) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    report(&p.root, |n| n == name, context, callback);
    S_OK
}

extern "system" fn enumerate_containers(
    _: This,
    provider: *const Provider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(callback)) = (get(provider), callback) else {
        return E_INVALIDARG;
    };
    report(&p.root, |_| true, context, callback);
    S_OK
}

/// The container exists once an update to it is submitted.
extern "system" fn create_container(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    output: *mut *mut Container,
) -> HRESULT {
    let (Some(p), Some(name)) = (get(provider), text(name)) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    put(output, give(p.container(&name)))
}
extern "system" fn close_container(_: This, container: *mut Container) {
    take(container);
}

extern "system" fn enumerate_blobs(
    _: This,
    container: *const Container,
    prefix: *const c_char,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> HRESULT {
    let (Some(c), Some(callback)) = (get(container), callback) else {
        return E_INVALIDARG;
    };
    let prefix = text(prefix).unwrap_or_default();
    let blobs = {
        let _saves = saves_lock();
        let version = current_named(&c.dir, &c.name).ok().flatten();
        version
            .map(|this_version| this_version.sizes())
            .unwrap_or_default()
    };
    for (name, size) in blobs.into_iter().filter(|(n, _)| n.starts_with(&prefix)) {
        let name = cstring(&name);
        let blob_details = BlobInfo {
            name: name.as_ptr(),
            size: size as u32,
        };
        if !callback(&blob_details, context) {
            break;
        }
    }
    S_OK
}

extern "system" fn read_blobs(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    total: *mut u32,
    size: usize,
    output: *mut u8,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: the title passes its count.
    let desired = unsafe { total.as_ref() }.copied().unwrap_or(0);
    let blobs = match read(c, names(blob_names, desired)) {
        Ok(blobs) => blobs,
        Err(error) => return error,
    };
    let raw_bytes = layout(&blobs, output as usize);
    if output.is_null() || size < raw_bytes.len() {
        return BUFFER_TOO_SMALL;
    }
    // SAFETY: the buffer holds `size` bytes, checked above.
    unsafe { output.copy_from_nonoverlapping(raw_bytes.as_ptr(), raw_bytes.len()) };
    put(total, blobs.len() as u32)
}

/// Read at once; the result holds the layout with pointers relative to the
/// title's buffer, fixed up when the title takes it.
extern "system" fn read_async(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    total: u32,
    block: *mut AsyncBlock,
) -> HRESULT {
    let result = match get(container) {
        Some(c) => read(c, names(blob_names, total)).map(|blobs| layout(&blobs, 0)),
        None => Err(E_INVALIDARG),
    };
    xasync::finished_with(block, (&raw const READ).cast(), result)
}
extern "system" fn read_result(
    _: This,
    block: *mut AsyncBlock,
    size: usize,
    output: *mut u8,
    total: *mut u32,
) -> HRESULT {
    let mut consumed = 0;
    let status_code = xasync::XAsyncGetResult(
        block,
        (&raw const READ).cast(),
        size,
        output.cast(),
        &mut consumed,
    );
    // The documented error for a small buffer; the result stays for a
    // retry with a larger one.
    if status_code == xasync::E_NOT_SUFFICIENT_BUFFER {
        return BUFFER_TOO_SMALL;
    }
    if status_code < 0 {
        return status_code;
    }
    // The first name follows the blob array, so its offset gives the count.
    let blobs = if consumed == 0 {
        0
    } else {
        // SAFETY: the result holds at least one blob entry.
        unsafe { output.cast::<usize>().read_unaligned() / BLOB }
    };
    for index in 0..blobs {
        for field in [0, 16] {
            // SAFETY: within the blob array just written.
            unsafe {
                let cast_result = output.add(index * BLOB + field).cast::<usize>();
                cast_result.write_unaligned(cast_result.read_unaligned() + output as usize);
            }
        }
    }
    put(total, blobs as u32)
}

extern "system" fn create_update(
    _: This,
    container: *const Container,
    display: *const c_char,
    update: *mut *mut Update,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    put(
        update,
        give(Update {
            name: c.name.clone(),
            dir: c.dir.clone(),
            display: text(display),
            changes: Vec::new(),
        }),
    )
}
extern "system" fn close_update(_: This, update: *mut Update) {
    take(update);
}

extern "system" fn write_blob(
    _: This,
    update: *mut Update,
    name: *const c_char,
    payload: *const u8,
    size: usize,
) -> HRESULT {
    // SAFETY: a handle we gave out; the title does not use it concurrently.
    let (Some(update), Some(name)) = (unsafe { update.as_mut() }, text(name)) else {
        return E_INVALIDARG;
    };
    if name.is_empty() || (payload.is_null() && size > 0) {
        return E_INVALIDARG;
    }
    if size > MAX_UPDATE {
        return UPDATE_TOO_BIG;
    }
    let payload = if size == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `size` bytes.
        unsafe { slice::from_raw_parts(payload, size) }.to_vec()
    };
    update.changes.push((name, Some(payload)));
    S_OK
}

extern "system" fn delete_blob(_: This, update: *mut Update, name: *const c_char) -> HRESULT {
    // SAFETY: as in `write_blob`.
    match (unsafe { update.as_mut() }, text(name)) {
        (Some(update), Some(name)) if !name.is_empty() => {
            update.changes.push((name, None));
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

fn spawn_failed(current_state: MutexGuard<'_, Saves>, block: *mut AsyncBlock) -> HRESULT {
    drop(current_state);
    xasync::finished(block, (&raw const SUBMIT).cast(), NO_ACCESS)
}

extern "system" fn submit_async(_: This, update: *const Update, block: *mut AsyncBlock) -> HRESULT {
    let identity = (&raw const SUBMIT).cast();
    let Some(update) = get(update).cloned() else {
        return xasync::finished(block, identity, E_INVALIDARG);
    };
    if !async_gamesave() {
        let status_code = update.submit(&saves_lock());
        return xasync::finished(block, identity, status_code);
    }
    let mut current_state = saves();
    if !current_state.worker {
        if Builder::new()
            .name("game-save".into())
            .spawn(save_worker)
            .is_err()
        {
            return spawn_failed(current_state, block);
        }
        current_state.worker = true;
    }
    let (is_cancelled, complete) = match xasync::begin_deferred(block, identity) {
        Ok(pair) => pair,
        Err(error) => return error,
    };
    let ticket = current_state.reserve();
    current_state.pending.push_back(Submission {
        ticket,
        update,
        is_cancelled: Box::new(is_cancelled),
        complete: Box::new(complete),
    });
    drop(current_state);
    READY.notify_all();
    S_OK
}
extern "system" fn submit_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const SUBMIT).cast(), 0, none, none.cast())
}

static VTABLE: Methods<30> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),         // 0x18 initialize (blocking)
    initialize_async as *const (),     // 0x20
    initialize_result as *const (),    // 0x28
    close_provider as *const (),       // 0x30
    missing::<7> as *const (),         // 0x38 remaining quota (blocking)
    quota_async as *const (),          // 0x40
    quota_result as *const (),         // 0x48
    missing::<10> as *const (),        // 0x50 delete (blocking)
    delete_async as *const (),         // 0x58
    delete_result as *const (),        // 0x60
    container_info as *const (),       // 0x68
    enumerate_containers as *const (), // 0x70
    missing::<15> as *const (),        // 0x78 by name prefix
    create_container as *const (),     // 0x80
    close_container as *const (),      // 0x88
    missing::<18> as *const (),        // 0x90 all blob info
    enumerate_blobs as *const (),      // 0x98 by name prefix
    read_blobs as *const (),           // 0xa0
    read_async as *const (),           // 0xa8
    read_result as *const (),          // 0xb0
    create_update as *const (),        // 0xb8
    close_update as *const (),         // 0xc0
    write_blob as *const (),           // 0xc8
    delete_blob as *const (),          // 0xd0
    missing::<27> as *const (),        // 0xd8 submit (blocking)
    submit_async as *const (),         // 0xe0
    submit_result as *const (),        // 0xe8
]);
