//! Readback objects: the buffers the title creates with the readback mark
//! (bit 2 of the GPU's kind, `(mem_flags >> 3) & 2`) and a GPU-write bind,
//! in either heap: the members of the readback rings `gbuf_readback_create`
//! 0x141D40F90 makes. The GPU
//! writes them
//! (shaders through UAV views, copies into the ring's write slot), the
//! title marks the write at its recording (`gbuf_readback_mark_written`,
//! a frame stamp, no fence) and reads the member 2 to 3 frames later
//! through `gbuf_readback_try_lock` (a `tex_lock` of mode 1, a Map for
//! reading) [V].
//!
//! Each is the GPU's from its creation to its release (taken at
//! `crate::wcheap::registering`): one card buffer, never refreshed from
//! title memory, never asked about, snapshotted or compared. The ranges the
//! lists of a submission declare written in it are copied behind the
//! submission ([`copies`], in the list `super::behind` records) and land at
//! the title's address once it has run ([`land`]), as the layer's own write.
//! A read lock waits for nothing: it finds the newest copy landed, and is
//! counted by what it finds ([`locked`]).
//!
//! The CPU writes one kind of them: the vfx triangle collection's members
//! (`pass_vfx_triangle_collection_create_q`, 2000 x 4 B, GPU's kind 3),
//! into which `sub_141F79B60` copies the CPU's records while it holds the
//! read lock, before `sub_1401DB890` unlocks it; the next GPU use of the
//! member reads them [V]. So at each lock's close title memory is compared
//! with what the layer last left there (the last landing, or the last
//! upload) and, where it differs, the whole member goes up to the card
//! ahead of the next submission ([`closing`]).

use crate::barriers;
use crate::barriers::ACCESS_COMMON;
use crate::barriers::ACCESS_COPY_SOURCE;
use crate::barriers::ACCESS_NO_ACCESS;
use crate::barriers::Buffer;
use crate::barriers::SYNC_ALL;
use crate::barriers::SYNC_COPY;
use crate::barriers::SYNC_NONE;
use crate::frame;
use crate::host;
use crate::hostmem::Pool;
use crate::shadow;
use crate::watch;
use std::collections::{BTreeMap, VecDeque};
use std::ptr;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::RwLockReadGuard;
use std::sync::RwLockWriteGuard;
#[cfg(feature = "diagnostics")]
use std::sync::Weak;
use std::sync::atomic;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{Host, HostList};
use crate::shadow::{Shadow, joined};

#[cfg(test)]
mod tests;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// A readback object.
pub(crate) struct Readback {
    pub(crate) start: usize,
    pub(crate) len: usize,
    /// In the coherent heap (else the write-combined heap).
    #[cfg(feature = "diagnostics")]
    coherent: bool,
    /// False once released. Holds release off while a landing is writing.
    alive: Mutex<bool>,
    /// Its copy on the card, once made (the check's compares).
    #[cfg(feature = "diagnostics")]
    copy: Mutex<Weak<Shadow>>,
    /// Read-back buffers with the submission that last used each.
    buffers: Mutex<Vec<(ID3D12Resource, u64)>>,
    /// The frames the copies in the air were sent in, oldest first.
    in_air: Mutex<VecDeque<u64>>,
    /// The frame the last landed copy was sent in, plus one (0: none).
    landed_sent: AtomicU64,
    /// Copies sent (not the check's compares).
    sent: AtomicU64,
    /// Odd while the layer writes its title memory (a landing); moved by
    /// every landing and every upload.
    seq: AtomicU64,
    /// The hash of its title memory as the layer last left it (a landing)
    /// or sent it up (an upload); `None` before either.
    hash: Mutex<Option<[u8; 32]>>,
    #[cfg(feature = "diagnostics")]
    landings: AtomicU64,
    /// Read locks by what they found ([`Found`]).
    #[cfg(feature = "diagnostics")]
    reads: [AtomicU64; FOUND],
    /// CPU writes found at a lock's close.
    #[cfg(feature = "diagnostics")]
    cpu_writes: AtomicU64,
    /// With the check: title memory's hash at a read with no copy in the
    /// air, with `seq` and `sent` then, for a copy that only compares; and
    /// the frame of the last such read, plus one.
    #[cfg(feature = "diagnostics")]
    verify: Mutex<Option<([u8; 32], u64, u64)>>,
    #[cfg(feature = "diagnostics")]
    verified: AtomicU64,
    /// The frame the check last judged a read in, plus one.
    #[cfg(feature = "diagnostics")]
    checked: AtomicU64,
    #[cfg(feature = "diagnostics")]
    said: AtomicBool,
}

/// What a read lock found.
#[cfg(feature = "diagnostics")]
const FOUND: usize = 4;

impl Readback {
    fn lock_alive(&self) -> MutexGuard<'_, bool> {
        self.alive.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Its copy on the card is `shadow` (`crate::shadow`, when it is made).
    pub(crate) fn copy_made(&self, shadow: &Arc<Shadow>) {
        #[cfg(feature = "diagnostics")]
        {
            *self.copy.lock().unwrap_or_else(|error| error.into_inner()) = Arc::downgrade(shadow);
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = shadow;
    }

    /// A read-back buffer of its size that no submission in the air uses,
    /// noted as used by `number`.
    fn buffer(&self, host: &Host, number: u64) -> Option<ID3D12Resource> {
        const MOST: usize = 4;
        let finished = host::finished();
        let mut buffers = self
            .buffers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(this_buffers) = buffers
            .iter_mut()
            .find(|(_, consumed)| *consumed <= finished)
        {
            this_buffers.1 = number;
            return Some(this_buffers.0.clone());
        }
        let buffer = host.read_back_buffer(Pool::ReadBack, self.len as u64)?;
        host::name(&buffer, || {
            format!(
                "readback object {:#x}+{:#x}, copied back",
                self.start, self.len
            )
        });
        add(BUFFERS, 1);
        add(BUFFER_BYTES, self.len as u64);
        if buffers.len() < MOST {
            buffers.push((buffer.clone(), number));
        }
        Some(buffer)
    }

    /// Marks the start of a landing write to title memory (even -> odd `seq`).
    fn begin_land(&self) {
        self.seq.fetch_add(1, Ordering::AcqRel);
        atomic::fence(Ordering::Release);
    }

    /// Publishes `hash` and ends a landing write (odd -> even `seq`) under
    /// `self.hash` so readers cannot compare a pre-landing byte snapshot
    /// against a post-landing hash.
    fn finish_land(&self, digest: Option<[u8; 32]>) {
        let mut slot = self.hash.lock().unwrap_or_else(|error| error.into_inner());
        *slot = digest;
        self.seq.fetch_add(1, Ordering::Release);
    }

    /// Publishes an uploaded hash and advances `seq` by 2 under `self.hash`.
    fn finish_upload(&self, digest: [u8; 32]) {
        let mut slot = self.hash.lock().unwrap_or_else(|error| error.into_inner());
        *slot = Some(digest);
        self.seq.fetch_add(2, Ordering::Release);
    }

    /// Evaluates `sample()` under the `seq` seqlock and compares it against
    /// `self.hash` only if `seq` remained unchanged and even across both the
    /// sample read and the `self.hash` lookup.
    fn compare_seqlocked(&self, sample: impl FnOnce() -> Option<[u8; 32]>) -> Compared {
        let sequence = self.seq.load(Ordering::Acquire);
        if sequence % 2 != 0 {
            return Compared::NotJudged;
        }
        let Some(current_time) = sample() else {
            return Compared::NotJudged;
        };
        atomic::fence(Ordering::Acquire);
        let slot = self.hash.lock().unwrap_or_else(|error| error.into_inner());
        if self.seq.load(Ordering::Acquire) != sequence {
            return Compared::NotJudged;
        }
        match *slot {
            Some(expected) if expected == current_time => Compared::Equal(current_time, sequence),
            Some(_) => Compared::Different {
                now: current_time,
                seq: sequence,
                had_hash: true,
            },
            None => Compared::Different {
                now: current_time,
                seq: sequence,
                had_hash: false,
            },
        }
    }
}

/// Outcome of [`Readback::compare_seqlocked`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compared {
    /// A landing or upload ran concurrently, or title memory was unreadable.
    NotJudged,
    /// Sample matched `self.hash` at the observed even `seq`.
    Equal([u8; 32], u64),
    /// Sample differed from `self.hash` (or `self.hash` was `None`) at an
    /// uncontested even `seq`.
    Different {
        #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
        now: [u8; 32],
        #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
        seq: u64,
        #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
        had_hash: bool,
    },
}

/// By start; they do not overlap.
static OBJECTS: RwLock<BTreeMap<usize, Arc<Readback>>> = RwLock::new(BTreeMap::new());
/// Whether any was made (one relaxed load at every lock otherwise).
static ANY: AtomicBool = AtomicBool::new(false);

fn objects() -> RwLockReadGuard<'static, BTreeMap<usize, Arc<Readback>>> {
    OBJECTS.read().unwrap_or_else(|error| error.into_inner())
}

fn objects_mut() -> RwLockWriteGuard<'static, BTreeMap<usize, Arc<Readback>>> {
    OBJECTS.write().unwrap_or_else(|error| error.into_inner())
}

// ----- Counts (since the start) -----

const MADE: usize = 0; // + heap (0 write-combined, 1 coherent)
const MADE_BYTES: usize = 2; // + heap
const RELEASED: usize = 4;
const OVER: usize = 5;
const WRITER_SUBMISSIONS: usize = 6;
const COPIES: usize = 7;
const COPY_BYTES: usize = 8;
const NO_BUFFER: usize = 9;
const NO_LIST: usize = 10;
const BUFFERS: usize = 11;
const BUFFER_BYTES: usize = 12;
const LANDED: usize = 13;
const LANDED_BYTES: usize = 14;
const LATENCY_FRAMES: usize = 15;
const LATENCY_MOST: usize = 16;
const GONE: usize = 17;
const NOT_MAPPED: usize = 18;
/// Read locks: every copy sent had landed; a newer copy in the air with
/// the last landed sent up to 1, 2, 3 or more frames before; a copy in the
/// air and none landed; no copy ever sent (the GPU never wrote it).
const READ_CURRENT: usize = 19;
const READ_IN_AIR: usize = 20; // + 0..3
const READ_NOTHING: usize = 23;
const READ_NEVER: usize = 24;
const WRITE_LOCKS: usize = 25;
/// At a lock's close: title memory as the layer left it; differing (a CPU
/// write), sent up whole, and its bytes; of them with a copy in the air;
/// of them before the copy was made (sent when it is); not judged (a
/// landing under way, not readable).
const CLOSES: usize = 26;
const CLOSE_UNCHANGED: usize = 27;
const CPU_WRITES: usize = 28;
const CPU_WRITE_BYTES: usize = 29;
const CPU_WRITES_IN_AIR: usize = 30;
const CPU_WRITES_NO_COPY: usize = 31;
const CLOSE_NOT_JUDGED: usize = 32;
/// The check.
#[cfg(feature = "diagnostics")]
const C_READS: usize = 33;
#[cfg(feature = "diagnostics")]
const C_EQUAL: usize = 34;
#[cfg(feature = "diagnostics")]
const C_DIFFERENT: usize = 35;
#[cfg(feature = "diagnostics")]
const C_NOT_HASHED: usize = 36;
#[cfg(feature = "diagnostics")]
const VERIFY_COPIES: usize = 37;
#[cfg(feature = "diagnostics")]
const VERIFY_EQUAL: usize = 38;
#[cfg(feature = "diagnostics")]
const VERIFY_DIFFERENT: usize = 39;
#[cfg(feature = "diagnostics")]
const VERIFY_SKIPPED: usize = 40;
const N: usize = 41;

static EVER: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(number: usize, this_number: u64) {
    EVER[number].fetch_add(this_number, Relaxed);
}

/// With the check: compares asked for and not yet sent.
#[cfg(feature = "diagnostics")]
static VERIFY_WAITING: AtomicBool = AtomicBool::new(false);

// ----- Naming -----

/// The title's creation of `[start, start + len)`, a readback object, was
/// taken as the GPU's (`crate::wcheap::registering`). Another one still
/// standing over its bytes (its release not seen) is let go (counted).
pub(crate) fn created(start: usize, len: usize, coherent: bool) {
    let rb = Arc::new(Readback {
        start,
        len,
        #[cfg(feature = "diagnostics")]
        coherent,
        alive: Mutex::new(true),
        #[cfg(feature = "diagnostics")]
        copy: Mutex::new(Weak::new()),
        buffers: Mutex::default(),
        in_air: Mutex::default(),
        landed_sent: AtomicU64::new(0),
        sent: AtomicU64::new(0),
        seq: AtomicU64::new(0),
        hash: Mutex::new(None),
        #[cfg(feature = "diagnostics")]
        landings: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        reads: [const { AtomicU64::new(0) }; FOUND],
        #[cfg(feature = "diagnostics")]
        cpu_writes: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        verify: Mutex::new(None),
        #[cfg(feature = "diagnostics")]
        verified: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        checked: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        said: AtomicBool::new(false),
    });
    // What the layer leaves there to begin with is what the creation left:
    // a lock closed before the card copy is made (the title's forced reads)
    // is then judged against it, not taken for a CPU write.
    *rb.hash.lock().unwrap_or_else(|error| error.into_inner()) = title_hash(&rb);
    let finish = start + len;
    let mut mapping = objects_mut();
    let over: Vec<usize> = mapping
        .range(..finish)
        .rev()
        .take_while(|(s, r)| *s + r.len > start)
        .map(|(s, _)| *s)
        .collect();
    for item in over {
        if let Some(previous) = mapping.remove(&item) {
            *previous.lock_alive() = false;
            add(OVER, 1);
        }
    }
    mapping.insert(start, rb);
    ANY.store(true, Ordering::Release);
    drop(mapping);
    add(MADE + usize::from(coherent), 1);
    add(MADE_BYTES + usize::from(coherent), len as u64);
    tracing::debug!(
        start = format_args!("{start:#x}"),
        len,
        heap = if coherent {
            "coherent"
        } else {
            "write-combined"
        },
        "a readback object: the GPU's, copied back behind its writers"
    );
}

/// The readback object that starts at `start`.
pub(crate) fn at(begin: usize) -> Option<Arc<Readback>> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    objects().get(&begin).cloned()
}

pub(crate) fn overlaps(begin: usize, length: usize) -> bool {
    ANY.load(Ordering::Acquire)
        && objects()
            .range(..begin.saturating_add(length))
            .next_back()
            .is_some_and(|(&location, rb)| location.saturating_add(rb.len) > begin)
}

/// The readback object over exactly `[start, start + len)`.
pub(crate) fn of(begin: usize, length: usize) -> Option<Arc<Readback>> {
    at(begin).filter(|item| item.len == length)
}

/// The readback object at `start` is released (or its creation failed):
/// its name goes and copies still in the air are not written. Whether one
/// was there.
pub(crate) fn released(begin: usize) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let mut mapping = objects_mut();
    let Some(rb) = mapping.remove(&begin) else {
        return false;
    };
    *rb.lock_alive() = false;
    add(RELEASED, 1);
    true
}

// ----- The copies -----

/// The guest-address ranges one list declared written in a card copy.
#[derive(Clone)]
pub(crate) struct Writes {
    pub(crate) shadow: Arc<Shadow>,
    /// Sorted, nonempty intervals. Overlapping and touching intervals are joined.
    pub(crate) ranges: Vec<(usize, usize)>,
}

impl Writes {
    pub(crate) fn insert(&mut self, origin: usize, destination: usize) {
        let first = self.ranges.partition_point(|&(_, finish)| finish < origin);
        let later = self
            .ranges
            .partition_point(|&(begin, _)| begin <= destination);
        if first == later {
            self.ranges.insert(first, (origin, destination));
        } else {
            self.ranges[first] = (
                origin.min(self.ranges[first].0),
                destination.max(self.ranges[later - 1].1),
            );
            self.ranges.drain(first + 1..later);
        }
    }
}

/// One object's ranges to copy behind a submission, sharing a read-back buffer.
pub(super) struct Copy {
    rb: Arc<Readback>,
    /// Holds the card buffer until the copy has run.
    shadow: Arc<Shadow>,
    buffer: ID3D12Resource,
    /// Sorted, joined ranges copied, as offsets in the object.
    ranges: Vec<(usize, usize)>,
    /// A copy that only compares (the check): title memory's hash at a
    /// read, with the object's `seq` and `sent` then.
    #[cfg(feature = "diagnostics")]
    verify: Option<([u8; 32], u64, u64)>,
}

impl Copy {
    fn bytes(&self) -> u64 {
        self.ranges
            .iter()
            .map(|&(origin, destination)| (destination - origin) as u64)
            .sum()
    }
}

/// A copy recorded behind a submission, landed once it has run.
pub(crate) struct Back {
    copy: Copy,
    /// The frame it was sent in.
    frame: u64,
}

/// The ranges of readback objects the lists of `runs` declared written
/// (`HostList::readback_writes`), joined per object generation, with one
/// read-back buffer per object; with the check,
/// the compares asked for at reads of objects this submission does not
/// write.
pub(super) fn copies(host: &Host, runs: &[&HostList], number: u64) -> Vec<Copy> {
    if !ANY.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut writes: Vec<(Arc<Readback>, Arc<Shadow>, Vec<_>)> = Vec::new();
    for run in runs {
        for Writes {
            shadow,
            ranges: mut spans,
        } in run.readback_writes()
        {
            let Some(rb) = shadow.readback().cloned() else {
                continue;
            };
            spans.retain_mut(|(origin, destination)| {
                *origin = origin.saturating_sub(rb.start);
                *destination = destination.saturating_sub(rb.start).min(rb.len);
                *origin < *destination
            });
            if spans.is_empty() {
                continue;
            }
            match writes
                .iter_mut()
                .find(|(object, _, _)| Arc::ptr_eq(object, &rb))
            {
                Some((_, _, merged)) => merged.extend(spans),
                None => writes.push((rb, shadow, spans)),
            }
        }
    }
    if !writes.is_empty() {
        add(WRITER_SUBMISSIONS, 1);
    }
    let mut output = Vec::with_capacity(writes.len());
    for (rb, shadow, spans) in writes {
        if !*rb.lock_alive() {
            continue;
        }
        let Some(buffer) = rb.buffer(host, number) else {
            add(NO_BUFFER, 1);
            continue;
        };
        output.push(Copy {
            rb,
            shadow,
            buffer,
            ranges: joined(spans),
            #[cfg(feature = "diagnostics")]
            verify: None,
        });
    }
    #[cfg(feature = "diagnostics")]
    if VERIFY_WAITING.swap(false, Relaxed) {
        let readbacks: Vec<Arc<Readback>> = objects().values().cloned().collect();
        for rb in readbacks {
            let Some(this_verify) = rb
                .verify
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            else {
                continue;
            };
            let duplicate = rb
                .copy
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .upgrade();
            let Some(shadow) = duplicate.filter(|_| {
                !output
                    .iter()
                    .any(|this_output| Arc::ptr_eq(&this_output.rb, &rb))
            }) else {
                add(VERIFY_SKIPPED, 1);
                continue;
            };
            let Some(buffer) = rb.buffer(host, number) else {
                add(VERIFY_SKIPPED, 1);
                continue;
            };
            let length = rb.len;
            output.push(Copy {
                rb,
                shadow,
                buffer,
                ranges: vec![(0, length)],
                verify: Some(this_verify),
            });
        }
    }
    output
}

/// Returns deduplicated pre-copy enhanced buffer barriers for `copies`.
pub(super) fn before_barriers(copies: &[Copy]) -> Vec<Buffer> {
    use windows::core::Interface;
    let mut visited: Vec<usize> = Vec::with_capacity(copies.len());
    let mut buffers: Vec<Buffer> = Vec::with_capacity(copies.len());
    for duplicate in copies {
        let pointer = duplicate.shadow.buffer.as_raw() as usize;
        if !visited.contains(&pointer) {
            visited.push(pointer);
            buffers.push(Buffer::whole(
                [SYNC_ALL, SYNC_COPY],
                [ACCESS_COMMON, ACCESS_COPY_SOURCE],
                &duplicate.shadow.buffer,
            ));
        }
    }
    buffers
}

/// Returns deduplicated post-copy enhanced buffer barriers for `copies`.
pub(super) fn after_barriers(copies: &[Copy]) -> Vec<Buffer> {
    use windows::core::Interface;
    let mut visited: Vec<usize> = Vec::with_capacity(copies.len());
    let mut buffers: Vec<Buffer> = Vec::with_capacity(copies.len());
    for duplicate in copies {
        let pointer = duplicate.shadow.buffer.as_raw() as usize;
        if !visited.contains(&pointer) {
            visited.push(pointer);
            buffers.push(Buffer::whole(
                [SYNC_COPY, SYNC_NONE],
                [ACCESS_COPY_SOURCE, ACCESS_NO_ACCESS],
                &duplicate.shadow.buffer,
            ));
        }
    }
    buffers
}

/// Records the raw `CopyBufferRegion` commands for `copies` without surrounding barriers.
pub(super) fn record_copies_only(list: &ID3D12GraphicsCommandList, copies: &[Copy]) {
    // SAFETY: an open list; the card buffers and read-back buffers are live
    // (the copies hold them); each range lies inside both (the read-back
    // buffer has the object's size, the card buffer at least that).
    unsafe {
        for duplicate in copies {
            for &(origin, destination) in &duplicate.ranges {
                list.CopyBufferRegion(
                    &duplicate.buffer,
                    origin as u64,
                    &duplicate.shadow.buffer,
                    origin as u64,
                    (destination - origin) as u64,
                );
            }
        }
    }
}

/// Records `copies` on `list`, behind what the submission's shaders wrote.
pub(super) fn record(list: &ID3D12GraphicsCommandList, copies: &[Copy]) {
    use windows::core::Interface;
    if copies.is_empty() {
        return;
    }
    if let Ok(list7) = list.cast::<Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList7>() {
        let earlier = before_barriers(copies);
        let later = after_barriers(copies);
        barriers::record_buffers_and_textures(&list7, &earlier, &[]);
        record_copies_only(list, copies);
        barriers::record_buffers_and_textures(&list7, &later, &[]);
    } else {
        // SAFETY: an open list; the card buffers are live while the copies hold them.
        unsafe {
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
        }
        record_copies_only(list, copies);
    }
}

/// The list holding `copies` could not be recorded.
pub(super) fn not_recorded(copies: &[Copy]) {
    add(NO_LIST, copies.len() as u64);
}

/// `copies` are recorded behind the submission `last` ends, sent in
/// `frame`: they land with it ([`land`]).
pub(super) fn recorded(latest: &HostList, copies: Vec<Copy>, frame: u64) {
    if copies.is_empty() {
        return;
    }
    let mut backs = Vec::with_capacity(copies.len());
    for this_copy in copies {
        #[cfg(feature = "diagnostics")]
        let compare = this_copy.verify.is_some();
        #[cfg(not(feature = "diagnostics"))]
        let compare = false;
        if compare {
            #[cfg(feature = "diagnostics")]
            add(VERIFY_COPIES, 1);
        } else {
            add(COPIES, 1);
            add(COPY_BYTES, this_copy.bytes());
            this_copy.rb.sent.fetch_add(1, Relaxed);
            this_copy
                .rb
                .in_air
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push_back(frame);
        }
        backs.push(Back {
            copy: this_copy,
            frame,
        });
    }
    latest.defer_readback_backs(backs);
}

/// The hash of the object's title memory now; `None` if not readable.
fn title_hash(readback: &Readback) -> Option<[u8; 32]> {
    thread_local! {
        static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    SCRATCH.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() < readback.len {
            s.resize(readback.len, 0);
        }
        let buffer = &mut s[..readback.len];
        host::read_title(readback.start as *const u8, buffer)
            .then(|| *blake3::hash(buffer).as_bytes())
    })
}

/// The copies of a submission that has run: each range written at the
/// title's address as the layer's own write.
pub(crate) fn land(backs: Vec<Back>) {
    let _zone = velo_tracy::zone!("copies back: readback objects land");
    let frame = frame::current();
    for back in backs {
        let this_copy = &back.copy;
        let rb = &this_copy.rb;
        #[cfg(feature = "diagnostics")]
        if let Some(this_verify) = this_copy.verify {
            verify(this_copy, this_verify);
            continue;
        }
        rb.in_air
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pop_front();
        let waited = frame.saturating_sub(back.frame);
        add(LATENCY_FRAMES, waited);
        EVER[LATENCY_MOST].fetch_max(waited, Relaxed);
        let alive = rb.lock_alive();
        if !*alive {
            add(GONE, 1);
            continue;
        }
        let mut payload = ptr::null_mut();
        let read = D3D12_RANGE {
            Begin: this_copy.ranges[0].0,
            End: this_copy.ranges.last().unwrap().1,
        };
        // SAFETY: our read-back buffer, written by the submission that has
        // run; the range lies inside it.
        if unsafe { this_copy.buffer.Map(0, Some(&read), Some(&mut payload)) }.is_err()
            || payload.is_null()
        {
            add(NOT_MAPPED, 1);
            once!("a readback object's read-back buffer could not be mapped: not written");
            continue;
        }
        rb.begin_land();
        for &(origin, destination) in &this_copy.ranges {
            let location = rb.start + origin;
            let length = destination - origin;
            watch::our_write(location, length, || {
                // SAFETY: this interval lies in the mapped range and was copied by the GPU.
                host::write_mapped(
                    location as *mut u8,
                    unsafe { payload.cast::<u8>().add(origin) },
                    length,
                );
            });
        }
        // SAFETY: mapped above; nothing written.
        unsafe { this_copy.buffer.Unmap(0, Some(&D3D12_RANGE::default())) };
        // The whole object as the layer leaves it: what a lock's close and
        // the check compare title memory with.
        rb.finish_land(title_hash(rb));
        rb.landed_sent.store(back.frame + 1, Relaxed);
        #[cfg(feature = "diagnostics")]
        rb.landings.fetch_add(1, Relaxed);
        add(LANDED, 1);
        add(LANDED_BYTES, this_copy.bytes());
    }
}

/// `bytes`, the object's title memory, went up to its card copy
/// (`crate::shadow`'s uploads): what the layer left on the card.
pub(crate) fn sent_up(readback: &Readback, raw_bytes: &[u8]) {
    readback.finish_upload(*blake3::hash(raw_bytes).as_bytes());
}

// ----- The title's locks -----

/// `tex_lock` returned true on the readback object `rb`; `read`: mode 1
/// (`gbuf_readback_try_lock` sets it). A read finds title memory as it is,
/// the newest copy landed, and is counted by what that is; nothing waits.
pub(crate) fn locked(rb: &Readback, read: bool) {
    if !read {
        add(WRITE_LOCKS, 1);
        static SAID: Once = Once::new();
        SAID.call_once(|| {
            tracing::debug!(
                start = format_args!("{:#x}", rb.start),
                len = rb.len,
                "readback objects: a lock that may write on one (its close sends a CPU write up; said once; counted)"
            );
        });
        return;
    }
    let in_air = rb
        .in_air
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .front()
        .copied();
    let landed = rb.landed_sent.load(Relaxed);
    let frame = frame::current();
    let located = match (landed, in_air) {
        (0, None) => {
            add(READ_NEVER, 1);
            3
        }
        (0, Some(_)) => {
            add(READ_NOTHING, 1);
            2
        }
        (_, Some(_)) => {
            let age = frame.saturating_sub(landed - 1).clamp(1, 3);
            add(READ_IN_AIR + age as usize - 1, 1);
            1
        }
        (_, None) => {
            add(READ_CURRENT, 1);
            0
        }
    };
    #[cfg(feature = "diagnostics")]
    {
        rb.reads[located].fetch_add(1, Relaxed);
        check(rb, in_air.is_none(), frame);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = located;
}

/// `tex_unlock` is about to run on a lock of the readback object `rb`:
/// title memory differing from what the layer last left there is a CPU
/// write, which goes up whole to the card ahead of the next submission.
pub(crate) fn closing(readback: &Readback) {
    add(CLOSES, 1);
    match readback.compare_seqlocked(|| title_hash(readback)) {
        Compared::NotJudged => {
            add(CLOSE_NOT_JUDGED, 1);
            return;
        }
        Compared::Equal(_, _) => {
            add(CLOSE_UNCHANGED, 1);
            return;
        }
        Compared::Different { .. } => {}
    }
    add(CPU_WRITES, 1);
    add(CPU_WRITE_BYTES, readback.len as u64);
    #[cfg(feature = "diagnostics")]
    readback.cpu_writes.fetch_add(1, Relaxed);
    if !readback
        .in_air
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_empty()
    {
        add(CPU_WRITES_IN_AIR, 1);
    }
    if !shadow::readback_written(readback.start as u64) {
        add(CPU_WRITES_NO_COPY, 1);
    }
}

// ----- The check -----

/// The check at a read lock (diagnostics builds), once a frame per
/// object: title memory against what the layer last left there; and every
/// few frames, with no copy in the air, a copy behind the next submission
/// that only compares the card's bytes with title memory at this read.
#[cfg(feature = "diagnostics")]
fn check(rb: &Readback, nothing_in_air: bool, frame: u64) {
    if rb.checked.swap(frame + 1, Relaxed) == frame + 1 {
        return;
    }
    add(C_READS, 1);
    let (have, sequence, equal) = match rb.compare_seqlocked(|| title_hash(rb)) {
        Compared::NotJudged => {
            add(C_NOT_HASHED, 1);
            return;
        }
        Compared::Equal(have, sequence) => (have, sequence, Some(true)),
        Compared::Different {
            now: current_time,
            seq: sequence,
            had_hash,
        } => (current_time, sequence, had_hash.then_some(false)),
    };
    const VERIFY_EVERY: u64 = 8;
    let latest = rb.verified.load(Relaxed);
    if nothing_in_air && (latest == 0 || frame + 1 >= latest + VERIFY_EVERY) {
        rb.verified.store(frame + 1, Relaxed);
        *rb.verify.lock().unwrap_or_else(|error| error.into_inner()) =
            Some((have, sequence, rb.sent.load(Relaxed)));
        VERIFY_WAITING.store(true, Relaxed);
    }
    match equal {
        None => add(C_NOT_HASHED, 1),
        Some(true) => add(C_EQUAL, 1),
        Some(false) => {
            add(C_DIFFERENT, 1);
            if !rb.said.swap(true, Relaxed) {
                tracing::debug!(
                    start = format_args!("{:#x}", rb.start),
                    len = rb.len,
                    "readback objects checked: title memory at a read lock differs from what the layer last left \
                     there (said once per object)"
                );
            }
        }
    }
}

/// A copy that only compares: the card's bytes, unchanged by any landing,
/// upload or copy sent since the read, against title memory's hash then.
#[cfg(feature = "diagnostics")]
fn verify(duplicate: &Copy, (digest, sequence, dispatched): ([u8; 32], u64, u64)) {
    let rb = &duplicate.rb;
    if !*rb.lock_alive()
        || rb.seq.load(Ordering::Acquire) != sequence
        || rb.sent.load(Relaxed) != dispatched
    {
        add(VERIFY_SKIPPED, 1);
        return;
    }
    let mut payload = ptr::null_mut();
    let read = D3D12_RANGE {
        Begin: 0,
        End: rb.len,
    };
    // SAFETY: our read-back buffer of the object's size, written by the
    // submission that has run.
    if unsafe { duplicate.buffer.Map(0, Some(&read), Some(&mut payload)) }.is_err()
        || payload.is_null()
    {
        add(VERIFY_SKIPPED, 1);
        return;
    }
    // SAFETY: mapped above, `len` bytes.
    let card = *blake3::hash(unsafe {
        std::slice::from_raw_parts(payload.cast::<u8>().cast_const(), rb.len)
    })
    .as_bytes();
    // SAFETY: mapped above; nothing written.
    unsafe { duplicate.buffer.Unmap(0, Some(&D3D12_RANGE::default())) };
    if card == digest {
        add(VERIFY_EQUAL, 1);
    } else {
        add(VERIFY_DIFFERENT, 1);
        static SAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
        if !said.contains(&rb.start) {
            said.push(rb.start);
            tracing::warn!(
                start = format_args!("{:#x}", rb.start),
                len = rb.len,
                "readback objects checked: the card's bytes differ from title memory at a read lock with no copy in \
                 the air (said once per object)"
            );
        }
    }
}

// ----- The report -----

/// The frame lines (diagnostics; `super::report`).
#[cfg(feature = "diagnostics")]
pub(super) fn report(frames: f64) {
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);
    let ever: [u64; N] = std::array::from_fn(|i| EVER[i].load(Relaxed));
    let d: [u64; N] = {
        let mut latest = LAST.lock().unwrap_or_else(|error| error.into_inner());
        let from_fn_result = std::array::from_fn(|i| ever[i] - latest[i]);
        *latest = ever;
        from_fn_result
    };
    let per = |number: usize| d[number] as f64 / frames;
    let mb = |number: usize| d[number] as f64 / 1e6 / frames;
    // Now, by heap and size: objects, and since their making copies sent,
    // landed, read locks by what they found, CPU writes found.
    #[derive(Default)]
    struct Group {
        n: u64,
        sent: u64,
        landed: u64,
        reads: [u64; FOUND],
        cpu: u64,
    }
    let mut groups: BTreeMap<(bool, usize), Group> = BTreeMap::new();
    let mut now = [(0u64, 0u64); 2];
    for rb in objects().values() {
        let or_default_result = groups.entry((rb.coherent, rb.len)).or_default();
        or_default_result.n += 1;
        or_default_result.sent += rb.sent.load(Relaxed);
        or_default_result.landed += rb.landings.load(Relaxed);
        for (index, this_read) in rb.reads.iter().enumerate() {
            or_default_result.reads[index] += this_read.load(Relaxed);
        }
        or_default_result.cpu += rb.cpu_writes.load(Relaxed);
        let h = &mut now[usize::from(rb.coherent)];
        h.0 += 1;
        h.1 += rb.len as u64;
    }
    let landed = d[LANDED] + d[GONE] + d[NOT_MAPPED];
    tracing::debug!(
        "  copies back of readback objects (the GPU's from their creation, copied back behind the submissions that \
         write them; never refreshed or asked about): now {} in the coherent heap ({:.3} MB), {} in the write-combined \
         heap ({:.3} MB); since the start made {} / {} ({:.2} / {:.2} MB), released {}, let go under a creation over them \
         {} (expected 0). Per frame: submissions writing one {:.1}; copies {:.1} ({:.3} MB); not made: no read-back \
         buffer {:.2}, no list {:.2}; read-back buffers made {:.2} ({:.3} MB); landed {:.1} ({:.3} MB), frames from send \
         to landing mean {:.2} (most since the start {}); not written: released {:.2}, not mapped {:.2}",
        now[1].0,
        now[1].1 as f64 / 1e6,
        now[0].0,
        now[0].1 as f64 / 1e6,
        ever[MADE + 1],
        ever[MADE],
        ever[MADE_BYTES + 1] as f64 / 1e6,
        ever[MADE_BYTES] as f64 / 1e6,
        ever[RELEASED],
        ever[OVER],
        per(WRITER_SUBMISSIONS),
        per(COPIES),
        mb(COPY_BYTES),
        per(NO_BUFFER),
        per(NO_LIST),
        per(BUFFERS),
        mb(BUFFER_BYTES),
        per(LANDED),
        mb(LANDED_BYTES),
        if landed > 0 {
            d[LATENCY_FRAMES] as f64 / landed as f64
        } else {
            0.0
        },
        ever[LATENCY_MOST],
        per(GONE),
        per(NOT_MAPPED),
    );
    tracing::debug!(
        "  readback objects' locks per frame: read locks {:.2}: every copy sent had landed (the newest GPU write \
         handed back) {:.2}, a newer copy in the air (the last landed handed back, its copy sent up to 1 frame before \
         {:.2}, 2 {:.2}, 3 or more {:.2}), a copy in the air and none landed {:.2}, no copy ever sent (the GPU never \
         wrote it) {:.2}; locks that may write {:.2} (since the start {}); at a lock's close {:.2}: title memory as the \
         layer left it {:.2}, a CPU write found and the object sent up whole {:.2} ({:.3} MB; of them with a copy in the \
         air {:.2}, before its card copy was made {:.2}), not judged {:.2}; the read waits for no copy (0 ms); since the \
         start {} read locks, {} with a copy in the air, {} CPU writes found",
        per(READ_CURRENT)
            + per(READ_IN_AIR)
            + per(READ_IN_AIR + 1)
            + per(READ_IN_AIR + 2)
            + per(READ_NOTHING)
            + per(READ_NEVER),
        per(READ_CURRENT),
        per(READ_IN_AIR),
        per(READ_IN_AIR + 1),
        per(READ_IN_AIR + 2),
        per(READ_NOTHING),
        per(READ_NEVER),
        per(WRITE_LOCKS),
        ever[WRITE_LOCKS],
        per(CLOSES),
        per(CLOSE_UNCHANGED),
        per(CPU_WRITES),
        mb(CPU_WRITE_BYTES),
        per(CPU_WRITES_IN_AIR),
        per(CPU_WRITES_NO_COPY),
        per(CLOSE_NOT_JUDGED),
        (READ_CURRENT..=READ_NEVER).map(|i| ever[i]).sum::<u64>(),
        (READ_IN_AIR..=READ_NOTHING).map(|i| ever[i]).sum::<u64>(),
        ever[CPU_WRITES],
    );
    for ((coherent, len), g) in &groups {
        tracing::debug!(
            "  readback objects of {len} B in the {} heap: {} now; since their making copies sent {}, landed {}; read \
             locks {} (every copy landed {}, a newer copy in the air {}, a copy in the air and none landed {}, never \
             written {}); CPU writes found at a lock's close {}",
            if *coherent {
                "coherent"
            } else {
                "write-combined"
            },
            g.n,
            g.sent,
            g.landed,
            g.reads.iter().sum::<u64>(),
            g.reads[0],
            g.reads[1],
            g.reads[2],
            g.reads[3],
            g.cpu,
        );
    }
    tracing::debug!(
        "  readback objects checked per frame, read locks judged (once a frame per \
         object) {:.2}: title memory against what the layer last left there: equal {:.2}, different {:.2}, not \
         hashed {:.2}; copies that only compare {:.2}: the card's bytes equal to title memory at the read {:.2}, \
         different {:.2} (expected 0), not judged {:.2}; since the start {} judged, {} different, {} compares, {} \
         the card different",
        per(C_READS),
        per(C_EQUAL),
        per(C_DIFFERENT),
        per(C_NOT_HASHED),
        per(VERIFY_COPIES),
        per(VERIFY_EQUAL),
        per(VERIFY_DIFFERENT),
        per(VERIFY_SKIPPED),
        ever[C_READS],
        ever[C_DIFFERENT],
        ever[VERIFY_EQUAL] + ever[VERIFY_DIFFERENT],
        ever[VERIFY_DIFFERENT],
    );
}
