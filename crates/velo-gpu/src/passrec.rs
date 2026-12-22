//! Diagnostics: the pass recorder. For chosen
//! programs (`VELO_RECORD`), everything an execution reads and writes, on
//! the card: its textures copied before and after it, its tables' constants
//! as the title had them at the bind and at the submission and as the card
//! reads them, and where it stands among the run's submissions. The title's
//! clears are lines among them ([`clear`]).
//!
//! Two ways to keep it:
//! - The ring: the copies go into one buffer on the card, the records of the
//!   last [`RING_FRAMES`] frames are kept, and nothing is read back
//!   until a trigger fires (a flash in the presented picture,
//!   `VELO_RECORD_FLASH=1`). Then the ring is read back and saved as
//!   `record-<frame>-<n>/`.
//! - The toggle (F8): every
//!   frame's copies go straight into read-back buffers of a pool, and a
//!   writer thread saves each once the card has run its list, into
//!   `record-toggle-<first frame>/`.
//!
//! A copy goes into a buffer with the texture's placed footprint (the bytes
//! a texture of the same format holds, row by row), as `PRB1` files hold
//! them. The toggle's copies are not files of their own: a read-back chunk
//! is one file and a frame's constants are one, and `packs.txt` says where
//! each name lies in them ([`write_chunks`]). Nothing here changes a texture's layout for the title: a copy takes its
//! texture from the layout the list's last use of it needs to the copy
//! source layout and back (`crate::barriers::read_first`).

use crate::barriers;
use crate::barriers::Wait;
use crate::capture;
use crate::heapfeed;
use crate::host;
use crate::hostmem;
use crate::queue;
use crate::resource;
use crate::resource::HostTexture;
use std::collections::{HashMap, VecDeque};
use std::env;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::mem;
use std::path::{Path, PathBuf};
use std::ptr;
use std::slice;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::Builder;
use std::time::Duration;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// Placed footprints start on 512 bytes.
const ALIGN: u64 = 512;
/// The read-back buffer a save of the ring goes through.
const STAGING: u64 = 64 << 20;
/// Frames after which a list's watched executions that were never
/// submitted, and a toggle chunk's copies whose lists were never submitted,
/// are given up.
const GIVE_UP: u64 = 120;

// ----------------------------------------------------------------------------
// Switches

struct Watch {
    /// 8 or 16 lowercase hex digits: the program hash's first digits.
    prefix: String,
    /// Textures too (no `:c` suffix).
    textures: bool,
}

/// Frames the ring keeps, sized to the flash detector's 4 slots (`SLOTS`): a
/// flash in frame b is found once frame b+1's rows are read, up to 3
/// presents later, so at that present the ring must still hold b-1 to b+4.
const RING_FRAMES: usize = 8;
/// The most bytes of one constant range kept.
const CONST_MAX: u32 = 4096;
/// Saves of the ring at most, and the frames between two.
const MOST_SAVES: u32 = 6;
const REARM: u64 = 120;
/// The flash detector: rows and columns of blocks sampled in the presented
/// picture (rows a multiple of 4), the jump from both neighbours that is a
/// flash where the neighbours agree within `AGREE`, and the blocks that must
/// show it.
const FLASH_ROWS: u32 = 36;
const FLASH_COLUMNS: u32 = 32;
const JUMP: f32 = 0.06;
const AGREE: f32 = 0.02;
const FLASH_BLOCKS: u32 = 1;
/// The crop applies to textures of this many texels or more a side.
const CROP_MIN: u32 = 64;

struct Config {
    watch: Vec<Watch>,
    /// Executions of a watched program recorded in full per frame.
    first: u32,
    /// Texture copies and constant ranges a frame.
    copies: u32,
    consts: u32,
    ring: u64,
    flash: bool,
    /// x, y, w, h in fractions of each texture.
    crop: Option<[f32; 4]>,
    /// Depth textures are copied too.
    depth: bool,
    pool: u64,
    chunk: u64,
    backlog: u64,
    session_cap: u64,
}

fn var<T: std::str::FromStr>(name: &str, default: T) -> T {
    env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

fn config() -> Option<&'static Config> {
    static CONFIG: OnceLock<Option<Config>> = OnceLock::new();
    CONFIG.get_or_init(read_config).as_ref()
}

fn read_config() -> Option<Config> {
    let list = env::var("VELO_RECORD").ok()?;
    let mut watch = Vec::new();
    for entry in list
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let (hash, mode) = entry.split_once(':').unwrap_or((entry, ""));
        let hash = hash.trim().trim_start_matches("0x").to_ascii_lowercase();
        let mode = mode.trim();
        if !matches!(hash.len(), 8 | 16)
            || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !matches!(mode, "" | "c")
        {
            tracing::warn!(
                "VELO_RECORD: {entry:?} is not 8 or 16 hex digits with an optional :c; left out"
            );
            continue;
        }
        watch.push(Watch {
            prefix: hash,
            textures: mode != "c",
        });
    }
    if watch.is_empty() {
        tracing::warn!("VELO_RECORD: names no program, the pass recorder is off");
        return None;
    }
    let crop = env::var("VELO_RECORD_CROP").ok().and_then(|v| {
        let f: Vec<f32> = v.split(',').filter_map(|item| item.trim().parse().ok()).collect();
        let succeeded = f.len() == 4
            && f.iter().all(|item| (0.0..=1.0).contains(item))
            && f[2] > 0.0
            && f[3] > 0.0
            && f[0] + f[2] <= 1.0 + 1e-6
            && f[1] + f[3] <= 1.0 + 1e-6;
        if !succeeded {
            tracing::warn!("VELO_RECORD_CROP: {v:?} is not x,y,w,h in fractions of a texture, textures are copied whole");
        }
        succeeded.then(|| [f[0], f[1], f[2], f[3]])
    });
    let megabytes = |name: &str, default: u64| var(name, default).max(1) << 20;
    let c = Config {
        watch,
        first: var("VELO_RECORD_FIRST", 4u32).max(1),
        copies: var("VELO_RECORD_COPIES", 64u32),
        consts: var("VELO_RECORD_CONSTANTS", 512u32),
        ring: megabytes("VELO_RECORD_RING_MB", 2048),
        flash: env::var_os("VELO_RECORD_FLASH").is_some_and(|value| value == "1"),
        crop,
        depth: var("VELO_RECORD_DEPTH", 1u32) != 0,
        pool: megabytes("VELO_RECORD_POOL_MB", 1024),
        chunk: megabytes("VELO_RECORD_CHUNK_MB", 128),
        backlog: megabytes("VELO_RECORD_BACKLOG_MB", 1536),
        session_cap: var("VELO_RECORD_TOGGLE_GB", 40u64).max(1) << 30,
    };
    let watched: Vec<String> = c
        .watch
        .iter()
        .map(|this_watch| {
            format!(
                "{}{}",
                this_watch.prefix,
                if this_watch.textures { "" } else { ":c" }
            )
        })
        .collect();
    tracing::debug!(
        "pass recorder (VELO_RECORD): watching {}; the first {} executions of each a frame in full; {} frames kept, \
         ring {} MiB, at most {} texture copies and {} constant ranges ({} bytes each) a frame; flash detector {}; \
         {} saves at most, {} frames apart; toggle pool {} MiB in chunks of {} MiB, backlog {} MiB, {} GiB a session; \
         crop {}, depth textures {}; F8 starts and stops continuous recording",
        watched.join(", "),
        c.first,
        RING_FRAMES,
        c.ring >> 20,
        c.copies,
        c.consts,
        CONST_MAX,
        if c.flash {
            format!(
                "on ({} rows, {} columns, a block jumps by more than {} from both neighbours that agree within {}, {} \
                 block(s))",
                FLASH_ROWS, FLASH_COLUMNS, JUMP, AGREE, FLASH_BLOCKS
            )
        } else {
            "off".to_owned()
        },
        MOST_SAVES,
        REARM,
        c.pool >> 20,
        c.chunk >> 20,
        c.backlog >> 20,
        c.session_cap >> 30,
        c.crop.map_or_else(
            || "none".to_owned(),
            |f| format!("{:?} (textures of {} texels or more a side)", f, CROP_MIN)
        ),
        if c.depth { "copied whole" } else { "left out" },
    );
    Some(c)
}

/// Whether the recorder is on (`VELO_RECORD` names a program).
pub fn on() -> bool {
    config().is_some()
}

/// The watched entry a stage of `p` matches first, and whether any entry it
/// matches wants textures.
fn watched(host_pipeline: &HostPipeline) -> Option<(usize, bool)> {
    let config_result = config()?;
    let mut located = None;
    let mut textures = false;
    for stage in &host_pipeline.stages {
        let digest = stage.shader.hash.as_bytes();
        for (index, w) in config_result.watch.iter().enumerate() {
            if digest.len() >= w.prefix.len()
                && digest[..w.prefix.len()].eq_ignore_ascii_case(w.prefix.as_bytes())
            {
                located.get_or_insert(index);
                textures |= w.textures;
            }
        }
    }
    located.map(|this_located| (this_located, textures))
}

// ----------------------------------------------------------------------------
// Counts

mod at {
    pub(super) const WATCHED: usize = 0;
    pub(super) const FULL: usize = 1;
    pub(super) const COUNTED: usize = 2;
    pub(super) const COPIES: usize = 3;
    pub(super) const COPY_BYTES: usize = 4;
    pub(super) const CAP: usize = 5;
    pub(super) const ROOM: usize = 6;
    pub(super) const FROZEN: usize = 7;
    pub(super) const STATE: usize = 8;
    pub(super) const KIND: usize = 9;
    pub(super) const DROPPED: usize = 10;
    pub(super) const SAME: usize = 11;
    pub(super) const ASSET: usize = 12;
    pub(super) const CONSTS: usize = 13;
    pub(super) const CONSTS_CAP: usize = 14;
    pub(super) const CONSTS_CUT: usize = 15;
    pub(super) const CARD: usize = 16;
    pub(super) const CARD_NONE: usize = 17;
    pub(super) const PENDING_LOST: usize = 18;
    pub(super) const ROWS: usize = 19;
    pub(super) const ROWS_BUSY: usize = 20;
    pub(super) const TOGGLE_FRAMES: usize = 21;
    pub(super) const TOGGLE_DROPPED: usize = 22;
    pub(super) const QUEUED_BYTES: usize = 23;
    pub(super) const WRITTEN_BYTES: usize = 24;
    pub(super) const LOST: usize = 25;
    pub(super) const RING_BYTES: usize = 26;
    pub(super) const N: usize = 27;
}

/// Since the last report.
static COUNTS: [AtomicU64; at::N] = [const { AtomicU64::new(0) }; at::N];
/// Since the start: flashes found, triggers that were not saved (no saves
/// left, not re-armed, the toggle on), saves written.
static TRIGGERS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Bytes handed to the writer and not yet written.
static QUEUED: AtomicU64 = AtomicU64::new(0);
/// The largest flash score since the last report (f32 bits).
static BEST: AtomicU32 = AtomicU32::new(0);

fn add(number: usize, this_number: u64) {
    COUNTS[number].fetch_add(this_number, Relaxed);
}

// ----------------------------------------------------------------------------
// Records

/// Where a copy's bytes are on the card.
#[derive(Clone, Copy)]
enum Dest {
    /// At this position of the ring's stream (the byte is `pos % cap`).
    Ring { pos: u64, len: u64 },
    /// In a toggle chunk.
    Pool { chunk: usize, offset: u64 },
}

/// What came of a texture copy.
enum Outcome {
    Copied(Dest),
    /// Copied before (this frame as an input, or this session as an asset
    /// texture): the execution and the place of that copy.
    Same(u64, String),
    Refused(&'static str),
}

struct TexCopy {
    /// `in` (before the execution) or `out` (after it).
    role: &'static str,
    place: String,
    /// The title's resource and the host texture.
    resource: usize,
    host: usize,
    format: u32,
    /// The footprint's format, and the texture's size (w, h, depth or
    /// slices).
    footprint: u32,
    size: [u32; 3],
    /// The box copied, in texels: x, y, w, h.
    boxed: [u32; 4],
    pitch: u32,
    rows: u32,
    state: u32,
    outcome: Outcome,
}

impl TexCopy {
    fn tail(&self, exec: u64) -> String {
        format!("e{exec}-{}-{}.prb", self.role, file_word(&self.place))
    }

    fn header(&self) -> [u32; 5] {
        [
            self.boxed[2],
            self.boxed[3],
            self.footprint,
            self.pitch,
            self.rows,
        ]
    }
}

struct ConstRange {
    place: String,
    address: u64,
    /// The bytes kept, and the view's size.
    size: u32,
    view: u32,
    bind: Vec<u8>,
    submit: Option<Vec<u8>>,
    card: Result<Dest, &'static str>,
}

struct Exec {
    id: u64,
    program: String,
    what: String,
    list: u64,
    /// Its place among the list's watched executions.
    pos: u32,
    record_frame: u64,
    toggle: bool,
    /// Set at the list's submission: the run's submission ordinal, the
    /// list's place in it, the frame.
    submission: u64,
    in_submission: u32,
    frame: u64,
    full: bool,
    copies: Vec<TexCopy>,
    consts: Vec<ConstRange>,
}

#[derive(Default)]
struct Frame {
    frame: u64,
    /// Submission ordinals at the title's heap flips, at its present, and
    /// after the host's present.
    flips: Vec<u64>,
    present: Option<u64>,
    host_present: Option<u64>,
    execs: Vec<Exec>,
    /// Executions counted only: program, count, first and last submission.
    counted: Vec<(String, u64, u64, u64)>,
}

#[derive(Default)]
struct Frames {
    ring: VecDeque<Frame>,
    toggle: VecDeque<Frame>,
}

fn frame_in(frames: &mut VecDeque<Frame>, frame: u64) -> &mut Frame {
    let location = match frames
        .iter()
        .rposition(|this_frame| this_frame.frame == frame)
    {
        Some(location) => location,
        None => {
            let location = frames
                .iter()
                .rposition(|this_frame| this_frame.frame < frame)
                .map_or(0, |value| value + 1);
            frames.insert(
                location,
                Frame {
                    frame,
                    ..Frame::default()
                },
            );
            location
        }
    };
    &mut frames[location]
}

static FRAMES: Mutex<Frames> = Mutex::new(Frames {
    ring: VecDeque::new(),
    toggle: VecDeque::new(),
});
/// Watched executions of lists not yet submitted, by list id.
static PENDING: Mutex<Option<HashMap<u64, Vec<Exec>>>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Per watched entry: the frame and the executions of it so far.
static FIRSTS: Mutex<Vec<(u64, u32)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|error| error.into_inner())
}

// ----------------------------------------------------------------------------
// The card's side: the ring and the pool

struct Ring {
    buffer: ID3D12Resource,
    cap: u64,
    head: u64,
}

struct Entry {
    offset: u64,
    len: u64,
    record_frame: u64,
    tail: String,
    head: Option<[u32; 5]>,
    ordinal: Option<u64>,
    path: Option<PathBuf>,
    dropped: bool,
}

struct Chunk {
    buffer: ID3D12Resource,
    used: u64,
    /// Taken from the free chunks, and not given back yet.
    busy: bool,
    /// The frame it was sealed at (no copy goes in after).
    sealed: Option<u64>,
    writing: bool,
    entries: Vec<Entry>,
}

#[derive(Default)]
struct Alloc {
    /// The frame (at recording) the per-frame caps count.
    frame: u64,
    copies: u32,
    consts: u32,
    /// Host textures copied as inputs this frame: the execution and place.
    inputs: HashMap<usize, (u64, String)>,
    ring: Option<Ring>,
    ring_failed: bool,
    frozen: bool,
    chunks: Vec<Chunk>,
    current: Option<usize>,
    /// The current frame's toggle copies are dropped.
    dropped_now: bool,
    /// Frames (at recording) whose toggle copies were dropped.
    dropped: Vec<u64>,
    /// Asset textures copied this session: (resource, host texture).
    assets: HashMap<(usize, usize), (u64, String)>,
}

static ALLOC: Mutex<Option<Alloc>> = Mutex::new(None);

fn with_alloc<R>(callback: impl FnOnce(&mut Alloc) -> R) -> R {
    let mut lock_result = lock(&ALLOC);
    callback(lock_result.get_or_insert_with(Alloc::default))
}

/// The caps, the inputs copied and the toggle's chunk are a frame's; a
/// thread still recording for the frame before (lists straddle a present)
/// counts into the newer one.
fn frame_turn(allocation: &mut Alloc, frame: u64) {
    if frame <= allocation.frame {
        return;
    }
    allocation.frame = frame;
    allocation.copies = 0;
    allocation.consts = 0;
    allocation.inputs.clear();
    allocation.dropped_now = false;
    seal(allocation);
}

fn seal(allocation: &mut Alloc) {
    if let Some(this_current) = allocation.current.take() {
        allocation.chunks[this_current].sealed = Some(queue::presented());
    }
}

fn buffer(
    category: D3D12_HEAP_TYPE,
    size: u64,
    current_state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let host = host::host()?;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: category,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut created: Option<ID3D12Resource> = None;
    // SAFETY: plain creation.
    unsafe {
        host.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            current_state,
            None,
            &mut created,
        )
    }
    .ok()?;
    created.inspect(|this_created| {
        hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, this_created)
    })
}

/// Room for `len` bytes of a copy recorded at `record_frame`: the
/// buffer and the byte the copy goes to, and where that is.
fn alloc(
    this_allocation: &mut Alloc,
    length: u64,
    record_frame: u64,
    tail: String,
    head: Option<[u32; 5]>,
) -> Result<(ID3D12Resource, u64, Dest), &'static str> {
    let c = config().ok_or("off")?;
    if this_allocation.frozen {
        return Err("the ring was being saved");
    }
    if TOGGLE.load(Relaxed) {
        if this_allocation.dropped_now {
            return Err("the frame's copies were dropped");
        }
        if length > c.chunk {
            return Err("larger than a chunk of the pool");
        }
        let waiting: u64 = this_allocation
            .chunks
            .iter()
            .filter(|character| character.busy && character.sealed.is_some())
            .map(|character| character.used)
            .sum();
        let fits = this_allocation.current.is_some_and(|this_current| {
            this_allocation.chunks[this_current]
                .used
                .next_multiple_of(ALIGN)
                + length
                <= c.chunk
        });
        let behind = waiting + QUEUED.load(Relaxed) > c.backlog;
        if !fits {
            seal(this_allocation);
            let free = if behind {
                None
            } else {
                this_allocation
                    .chunks
                    .iter()
                    .position(|character| !character.busy)
            };
            match free {
                Some(this_free) => {
                    this_allocation.chunks[this_free].busy = true;
                    this_allocation.chunks[this_free].used = 0;
                    this_allocation.current = Some(this_free);
                }
                None => {
                    drop_frame(this_allocation, record_frame);
                    return Err(if behind {
                        "the writer was behind"
                    } else {
                        "the pool was empty"
                    });
                }
            }
        } else if behind {
            drop_frame(this_allocation, record_frame);
            return Err("the writer was behind");
        }
        let ok_or_result = this_allocation.current.ok_or("no chunk")?;
        let character = &mut this_allocation.chunks[ok_or_result];
        let displacement = character.used.next_multiple_of(ALIGN);
        character.used = displacement + length;
        character.entries.push(Entry {
            offset: displacement,
            len: length,
            record_frame,
            tail,
            head,
            ordinal: None,
            path: None,
            dropped: false,
        });
        return Ok((
            character.buffer.clone(),
            displacement,
            Dest::Pool {
                chunk: ok_or_result,
                offset: displacement,
            },
        ));
    }
    if this_allocation.ring.is_none() && !this_allocation.ring_failed {
        this_allocation.ring = buffer(D3D12_HEAP_TYPE_DEFAULT, c.ring, D3D12_RESOURCE_STATE_COMMON)
            .map(|buffer| Ring {
                buffer,
                cap: c.ring,
                head: 0,
            });
        this_allocation.ring_failed = this_allocation.ring.is_none();
        if this_allocation.ring_failed {
            tracing::warn!(
                "pass recorder: no ring of {} MiB on the card; nothing is recorded into it",
                c.ring >> 20
            );
        }
    }
    let ring = this_allocation.ring.as_mut().ok_or("no ring")?;
    if length > ring.cap / 2 {
        return Err("larger than half the ring");
    }
    let mut pos = ring.head.next_multiple_of(ALIGN);
    if pos % ring.cap + length > ring.cap {
        pos = pos.next_multiple_of(ring.cap);
    }
    ring.head = pos + length;
    add(at::RING_BYTES, length);
    Ok((
        ring.buffer.clone(),
        pos % ring.cap,
        Dest::Ring { pos, len: length },
    ))
}

fn drop_frame(allocation: &mut Alloc, record_frame: u64) {
    allocation.dropped_now = true;
    if !allocation.dropped.contains(&record_frame) {
        allocation.dropped.push(record_frame);
        add(at::TOGGLE_DROPPED, 1);
    }
    for chunk in allocation.chunks.iter_mut().filter(|chunk| chunk.busy) {
        for record in chunk
            .entries
            .iter_mut()
            .filter(|record| record.record_frame == record_frame)
        {
            record.dropped = true;
        }
    }
}

// ----------------------------------------------------------------------------
// Recording, on the title's recording threads

/// A view a table of the bound pipeline names: the stage, root parameter,
/// entry and the title's record.
pub(crate) struct Named {
    pub(crate) stage: &'static str,
    pub(crate) slot: u8,
    pub(crate) entry: u32,
    pub(crate) view: View,
}

/// What [`after`] copies of an execution [`before`] took.
pub(crate) struct Token {
    list: u64,
    id: u64,
    record_frame: u64,
    outputs: Vec<(Arc<HostTexture>, String, usize)>,
}

/// The texture a view shows: the title's resource and whether it is
/// unordered access.
fn texture_of(resource_view: &View) -> Option<(usize, bool)> {
    let positioned = crate::descriptor::host::placed_texture(resource_view);
    let resource_view = positioned.as_ref().unwrap_or(resource_view);
    let texture = |number: &usize| resource::buffer_bytes(*number as This).is_none();
    match resource_view {
        View::Shader(r, _) if texture(r) => Some((*r, false)),
        View::Unordered(r, _, _) if texture(r) => Some((*r, true)),
        _ => None,
    }
}

/// The host texture a use of title texture `resource` reaches: the colour
/// twin for unordered access to a depth texture.
fn host_texture(resource: usize, uav: bool) -> Option<Arc<HostTexture>> {
    const DEPTH_STENCIL: u32 = 0x2;
    let duplicate = resource::host_copy_made(resource as This)?;
    if uav
        && duplicate.flags() & DEPTH_STENCIL != 0
        && let Some((_, Some(twin))) = resource::host_side(resource as This)
    {
        return Some(twin.colour.clone());
    }
    Some(duplicate)
}

/// Before an execution of `p` on `list` (`what`: the command and its
/// counts as recorded), with the views its tables name (`views`), its
/// render targets and its depth target (and whether it writes it). Records
/// what it reads; [`after`] what it wrote.
pub(crate) fn before(
    host_list: &HostList,
    host_pipeline: &HostPipeline,
    subject: impl FnOnce() -> String,
    views: impl FnOnce() -> Vec<Named>,
    targets: &[usize],
    depth: Option<(usize, bool)>,
) -> Option<Token> {
    let config_result = config()?;
    let (record, textures) = watched(host_pipeline)?;
    add(at::WATCHED, 1);
    let record_frame = queue::presented() + 1;
    let full = {
        let mut firsts = lock(&FIRSTS);
        if firsts.len() < config_result.watch.len() {
            firsts.resize(config_result.watch.len(), (0, 0));
        }
        let this_first = &mut firsts[record];
        // A thread still recording for the frame before counts into this one.
        if this_first.0 < record_frame {
            *this_first = (record_frame, 0);
        }
        this_first.1 += 1;
        this_first.1 <= config_result.first
    };
    let identifier = NEXT.fetch_add(1, Relaxed);
    let list_id = host_list.id();
    let program = host_pipeline
        .stages
        .iter()
        .map(|this_stage| format!("{}:{}", this_stage.shader.stage, this_stage.shader.hash))
        .collect::<Vec<_>>()
        .join(",");
    let toggle = TOGGLE.load(Relaxed);
    let mut exec = Exec {
        id: identifier,
        program,
        what: subject(),
        list: list_id,
        pos: 0,
        record_frame,
        toggle,
        submission: 0,
        in_submission: 0,
        frame: 0,
        full,
        copies: Vec::new(),
        consts: Vec::new(),
    };
    let mut outputs = Vec::new();
    if full {
        add(at::FULL, 1);
        let named = views();
        let mut waited = false;
        let mut visited: Vec<(u64, u32)> = Vec::new();
        for item in &named {
            if let View::Constant(address, size) = item.view
                && !visited.contains(&(address, size))
            {
                visited.push((address, size));
                let place = format!("{} t{}+{} cbv", item.stage, item.slot, item.entry);
                constants(
                    host_list,
                    config_result,
                    &mut exec,
                    place,
                    address,
                    size,
                    &mut waited,
                );
            }
        }
        if waited {
            // The copies' reads done before the execution may write the bytes.
            barriers::wait(host_list, Wait::CopyAfter);
        }
        if textures {
            let mut inputs: Vec<(Arc<HostTexture>, String, usize)> = Vec::new();
            let named_twice = |list: &[(Arc<HostTexture>, String, usize)],
                               tex: &Arc<HostTexture>| {
                list.iter().any(|this_list| Arc::ptr_eq(&this_list.0, tex))
            };
            for item in &named {
                let Some((resource, uav)) = texture_of(&item.view) else {
                    continue;
                };
                let Some(tex) = host_texture(resource, uav) else {
                    continue;
                };
                let place = format!(
                    "{} t{}+{} {}",
                    item.stage,
                    item.slot,
                    item.entry,
                    if uav { "uav" } else { "srv" }
                );
                if !named_twice(&inputs, &tex) {
                    inputs.push((tex.clone(), place.clone(), resource));
                }
                if uav && !named_twice(&outputs, &tex) {
                    outputs.push((tex, place, resource));
                }
            }
            for (index, &this_target) in targets
                .iter()
                .enumerate()
                .filter(|(_, this_target)| **this_target != 0)
            {
                if let Some(tex) = resource::host_copy_made(this_target as This) {
                    outputs.push((tex, format!("target {index}"), this_target));
                }
            }
            if let Some((d, stored)) = depth.filter(|this_depth| this_depth.0 != 0)
                && let Some(tex) = resource::host_copy_made(d as This)
            {
                if stored {
                    outputs.push((tex, "depth".to_owned(), d));
                } else {
                    inputs.push((tex, "depth (tested)".to_owned(), d));
                }
            }
            for (tex, place, resource) in inputs {
                let duplicate = texture(
                    host_list,
                    config_result,
                    &tex,
                    "in",
                    place,
                    resource,
                    identifier,
                    record_frame,
                );
                exec.copies.push(duplicate);
            }
        }
    } else {
        add(at::COUNTED, 1);
    }
    let mut waiting = lock(&PENDING);
    let execs = waiting
        .get_or_insert_with(HashMap::new)
        .entry(list_id)
        .or_default();
    exec.pos = execs.len() as u32;
    execs.push(exec);
    drop(waiting);
    Some(Token {
        list: list_id,
        id: identifier,
        record_frame,
        outputs,
    })
}

/// The title's clear of `resource` on `list` (`what`: its value and
/// rectangles), a line among the list's recorded executions with no copy
/// and no constants. A texture a watched execution reads may have been
/// written by none of them: a clear between two of them is the write the
/// copies cannot show, and its line places it.
pub(crate) fn clear(host_list: &HostList, resource: usize, subject: impl FnOnce() -> String) {
    if config().is_none() {
        return;
    }
    let list_id = host_list.id();
    let mut exec = Exec {
        id: NEXT.fetch_add(1, Relaxed),
        program: format!("clear:{resource:#x}"),
        what: subject(),
        list: list_id,
        pos: 0,
        record_frame: queue::presented() + 1,
        toggle: TOGGLE.load(Relaxed),
        submission: 0,
        in_submission: 0,
        frame: 0,
        full: true,
        copies: Vec::new(),
        consts: Vec::new(),
    };
    let mut waiting = lock(&PENDING);
    let execs = waiting
        .get_or_insert_with(HashMap::new)
        .entry(list_id)
        .or_default();
    exec.pos = execs.len() as u32;
    execs.push(exec);
}

/// After the execution [`before`] gave `token` for: copies of what it wrote.
pub(crate) fn after(host_list: &HostList, token: Option<Token>) {
    let Some(token) = token else { return };
    let Some(c) = config() else { return };
    if token.outputs.is_empty() {
        return;
    }
    let copies: Vec<TexCopy> = token
        .outputs
        .iter()
        .map(|(tex, place, resource)| {
            texture(
                host_list,
                c,
                tex,
                "out",
                place.clone(),
                *resource,
                token.id,
                token.record_frame,
            )
        })
        .collect();
    let mut waiting = lock(&PENDING);
    if let Some(e) = waiting
        .as_mut()
        .and_then(|this_pending| this_pending.get_mut(&token.list))
        .and_then(|value| value.iter_mut().rev().find(|item| item.id == token.id))
    {
        e.copies.extend(copies);
    }
}

fn file_word(place: &str) -> String {
    place
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// Block-compressed formats (4x4 texel blocks).
fn compressed(format: u32) -> bool {
    matches!(format, 70..=84 | 94..=99)
}

/// The box of a texture `w` x `h` the crop takes: x, y, w, h.
fn crop_box(config: &Config, w: u32, number: u32, block: bool, depth_stencil: bool) -> [u32; 4] {
    let Some(this_crop) = config.crop else {
        return [0, 0, w, number];
    };
    if depth_stencil || w < CROP_MIN || number < CROP_MIN {
        return [0, 0, w, number];
    }
    let mut x = ((this_crop[0] * w as f32) as u32).min(w - 1);
    let mut y = ((this_crop[1] * number as f32) as u32).min(number - 1);
    let mut bw = ((this_crop[2] * w as f32).ceil() as u32).clamp(1, w - x);
    let mut bh = ((this_crop[3] * number as f32).ceil() as u32).clamp(1, number - y);
    if block {
        x &= !3;
        y &= !3;
        bw = bw.next_multiple_of(4).min(w - x);
        bh = bh.next_multiple_of(4).min(number - y);
    }
    [x, y, bw, bh]
}

/// Records a copy of subresource 0 of `tex` (in the layout the list's last
/// use of it needs, `crate::barriers::read_first`) on `list`, into the
/// ring or the pool.
#[allow(clippy::too_many_arguments)]
fn texture(
    host_list: &HostList,
    config: &Config,
    tex: &Arc<HostTexture>,
    role: &'static str,
    place: String,
    resource: usize,
    exec: u64,
    record_frame: u64,
) -> TexCopy {
    let host = Arc::as_ptr(tex) as usize;
    // SAFETY: a live texture.
    let d = unsafe { tex.texture.GetDesc() };
    let three = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let depth = if three {
        u32::from(d.DepthOrArraySize)
    } else {
        1
    };
    let mut duplicate = TexCopy {
        role,
        place,
        resource,
        host,
        format: d.Format.0 as u32,
        footprint: 0,
        size: [d.Width as u32, d.Height, u32::from(d.DepthOrArraySize)],
        boxed: [0, 0, d.Width as u32, d.Height],
        pitch: 0,
        rows: 0,
        state: 0,
        outcome: Outcome::Refused("not copied"),
    };
    let refuse = |mut duplicate: TexCopy, reason: &'static str, counter: usize| {
        add(counter, 1);
        duplicate.outcome = Outcome::Refused(reason);
        duplicate
    };
    if d.SampleDesc.Count > 1 || d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return refuse(duplicate, "multisampled or a buffer", at::KIND);
    }
    let Some(current_state) = host_list.last_use(tex) else {
        return refuse(duplicate, "the list has no use of it", at::STATE);
    };
    duplicate.state = current_state;
    let toggle = TOGGLE.load(Relaxed);
    // Copied once a frame as an input, once a session as an asset texture
    // (one the host neither renders to nor writes) in the toggle.
    let asset = toggle && tex.title_written();
    {
        let earlier = with_alloc(|a| {
            frame_turn(a, record_frame);
            if asset && let Some(this_asset) = a.assets.get(&(resource, host)) {
                return Some((this_asset.clone(), true));
            }
            if role == "in"
                && let Some(input) = a.inputs.get(&host)
            {
                return Some((input.clone(), false));
            }
            None
        });
        if let Some(((e, p), was_asset)) = earlier {
            add(if was_asset { at::ASSET } else { at::SAME }, 1);
            duplicate.outcome = Outcome::Same(e, p);
            return duplicate;
        }
    }
    const DEPTH_STENCIL: u32 = 0x2;
    let depth_stencil = d.Flags.0 as u32 & DEPTH_STENCIL != 0;
    // A depth texture is copied whole (the crop cannot take a box of one):
    // tens of megabytes a copy, left out with `VELO_RECORD_DEPTH=0`.
    if depth_stencil && !config.depth {
        return refuse(duplicate, "depth textures are left out", at::KIND);
    }
    duplicate.boxed = crop_box(
        config,
        d.Width as u32,
        d.Height,
        compressed(duplicate.format),
        depth_stencil,
    );
    let entire = duplicate.boxed == [0, 0, d.Width as u32, d.Height];
    let Some(host_device) = host::host() else {
        return refuse(duplicate, "no host", at::KIND);
    };
    let shape = D3D12_RESOURCE_DESC {
        Width: u64::from(duplicate.boxed[2]),
        Height: duplicate.boxed[3],
        DepthOrArraySize: if three { d.DepthOrArraySize } else { 1 },
        MipLevels: 1,
        Alignment: 0,
        ..d
    };
    let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut table_rows = 0u32;
    let mut row_bytes = 0u64;
    let mut total = 0u64;
    // SAFETY: outputs for one subresource of a description.
    unsafe {
        host_device.device.GetCopyableFootprints(
            &shape,
            0,
            1,
            0,
            Some(&mut fp),
            Some(&mut table_rows),
            Some(&mut row_bytes),
            Some(&mut total),
        )
    };
    if total == 0 || total == u64::MAX || table_rows == 0 {
        return refuse(duplicate, "no footprint", at::KIND);
    }
    duplicate.footprint = fp.Footprint.Format.0 as u32;
    duplicate.pitch = fp.Footprint.RowPitch;
    duplicate.rows = table_rows * depth;
    let length = u64::from(duplicate.pitch) * u64::from(duplicate.rows);
    let tail = duplicate.tail(exec);
    let header = duplicate.header();
    let actual = with_alloc(|a| {
        frame_turn(a, record_frame);
        if a.copies >= config.copies {
            return Err(("the frame's copies were at the cap", at::CAP));
        }
        let actual = alloc(a, length, record_frame, tail, Some(header)).map_err(|reason| {
            let counter = match reason {
                "the ring was being saved" => at::FROZEN,
                "the frame's copies were dropped"
                | "the writer was behind"
                | "the pool was empty" => at::DROPPED,
                _ => at::ROOM,
            };
            (reason, counter)
        })?;
        a.copies += 1;
        // An input is copied again after a watched execution wrote it.
        if role == "in" {
            a.inputs.insert(host, (exec, duplicate.place.clone()));
        } else {
            a.inputs.remove(&host);
        }
        if asset {
            a.assets
                .insert((resource, host), (exec, duplicate.place.clone()));
        }
        Ok(actual)
    });
    let (into, displacement, dest) = match actual {
        Ok(actual) => actual,
        Err((reason, counter)) => return refuse(duplicate, reason, counter),
    };
    fp.Offset = displacement;
    let boxed = D3D12_BOX {
        left: duplicate.boxed[0],
        top: duplicate.boxed[1],
        front: 0,
        right: duplicate.boxed[0] + duplicate.boxed[2],
        bottom: duplicate.boxed[1] + duplicate.boxed[3],
        back: depth,
    };
    let this_list = &host_list.list;
    // Where the title's use that is recorded has it in a layout a copy
    // does not read, there and back around the copy.
    let moved = barriers::read_first(&tex.texture, current_state, depth_stencil);
    // SAFETY: an open list; live resources; the destination range is the
    // copy's own (`alloc`), the box inside the subresource.
    unsafe {
        if let Some([read, _]) = &moved {
            barriers::record_textures(this_list, slice::from_ref(read));
        }
        let destination = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(&into),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: fp,
            },
        };
        let origin = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(&tex.texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let source_box = if entire {
            None
        } else {
            Some(&boxed as *const D3D12_BOX)
        };
        this_list.CopyTextureRegion(&destination, 0, 0, 0, &origin, source_box);
        if let Some([_, back]) = &moved {
            barriers::record_textures(this_list, slice::from_ref(back));
        }
    }
    add(at::COPIES, 1);
    add(at::COPY_BYTES, length);
    duplicate.outcome = Outcome::Copied(dest);
    duplicate
}

/// A table's constant view of `size` bytes at `address`: the title's bytes
/// now, and the card's as the execution reads them if the view is in the
/// fed heap (a copy on the list, behind a wait for everything before it).
fn constants(
    host_list: &HostList,
    config: &Config,
    exec: &mut Exec,
    place: String,
    address: u64,
    size: u32,
    waited: &mut bool,
) {
    let fits = with_alloc(|a| {
        frame_turn(a, exec.record_frame);
        if a.consts >= config.consts {
            return false;
        }
        a.consts += 1;
        true
    });
    if !fits {
        add(at::CONSTS_CAP, 1);
        return;
    }
    add(at::CONSTS, 1);
    let retained = size.min(CONST_MAX);
    add(at::CONSTS_CUT, u64::from(retained < size));
    let mut bind = vec![0u8; retained as usize];
    if !host::read_title(address as *const u8, &mut bind) {
        bind.clear();
    }
    let k = exec.consts.len();
    let card = card_constants(host_list, exec, k, address, retained, waited);
    match &card {
        Ok(_) => add(at::CARD, 1),
        Err(_) => add(at::CARD_NONE, 1),
    }
    exec.consts.push(ConstRange {
        place,
        address,
        size: retained,
        view: size,
        bind,
        submit: None,
        card,
    });
}

fn card_constants(
    host_list: &HostList,
    exec: &Exec,
    number: usize,
    address: u64,
    length: u32,
    waited: &mut bool,
) -> Result<Dest, &'static str> {
    if length == 0 {
        return Err("no bytes");
    }
    let shadow = heapfeed::holding(address, u64::from(length)).ok_or("not in the fed heap")?;
    let displacement = shadow
        .offset_in(address)
        .ok_or("not in the fed heap's card buffer")?;
    if shadow.left(address) < u64::from(length) {
        return Err("past the fed heap's card buffer");
    }
    let tail = format!("e{}-c{number}-card.bin", exec.id);
    let (into, location, destination) =
        with_alloc(|a| alloc(a, u64::from(length), exec.record_frame, tail, None))?;
    if !*waited {
        // Whatever wrote the bytes before, done before the copy reads them.
        barriers::wait(host_list, Wait::Dump);
        *waited = true;
    }
    // SAFETY: an open list; both buffers are live and the ranges inside
    // them (checked above; the destination is the copy's own).
    unsafe {
        host_list.list.CopyBufferRegion(
            &into,
            location,
            &shadow.buffer,
            displacement,
            u64::from(length),
        )
    };
    Ok(destination)
}

// ----------------------------------------------------------------------------
// The submit thread

/// The submission whose lists are being prepared, and how many so far.
static IN_SUBMISSION: Mutex<(u64, u32)> = Mutex::new((0, 0));

/// At the submission of `list` (its steps, `crate::host`): its watched
/// executions get their submission and frame, their constants' bytes now.
pub(crate) fn submitted(host_list: &HostList) {
    if !on() {
        return;
    }
    let ordinal = host::started();
    let in_submission = {
        let mut lock_result = lock(&IN_SUBMISSION);
        if lock_result.0 != ordinal {
            *lock_result = (ordinal, 0);
        }
        lock_result.1 += 1;
        lock_result.1 - 1
    };
    let Some(mut execs) = lock(&PENDING)
        .as_mut()
        .and_then(|value| value.remove(&host_list.id()))
    else {
        return;
    };
    let frame = queue::presented() + 1;
    let folder = session_folder();
    for exec in &mut execs {
        exec.submission = ordinal;
        exec.in_submission = in_submission;
        exec.frame = frame;
        for item in &mut exec.consts {
            let mut current_time = vec![0u8; item.size as usize];
            item.submit = host::read_title(item.address as *const u8, &mut current_time)
                .then_some(current_time);
        }
        // A toggle's execution after its session ended goes with the ring's.
        exec.toggle &= folder.is_some();
    }
    if let Some(folder) = &folder {
        with_alloc(|a| {
            let mut set = |destination: &Dest| {
                if let Dest::Pool {
                    chunk,
                    offset: displacement,
                    ..
                } = *destination
                    && let Some(record) = a.chunks.get_mut(chunk).and_then(|character| {
                        character
                            .entries
                            .iter_mut()
                            .find(|entry| entry.offset == displacement)
                    })
                {
                    record.ordinal = Some(ordinal);
                    record.path = Some(folder.join(format!("f{frame}-{}", record.tail)));
                }
            };
            for exec in &execs {
                for duplicate in &exec.copies {
                    if let Outcome::Copied(copied) = &duplicate.outcome {
                        set(copied);
                    }
                }
                for item in &exec.consts {
                    if let Ok(this_card) = &item.card {
                        set(this_card);
                    }
                }
            }
        });
    }
    let keep = RING_FRAMES;
    let mut frames = lock(&FRAMES);
    for exec in execs {
        let into = if exec.toggle {
            &mut frames.toggle
        } else {
            &mut frames.ring
        };
        let frame_in_result = frame_in(into, frame);
        if exec.full {
            frame_in_result.execs.push(exec);
        } else {
            match frame_in_result
                .counted
                .iter_mut()
                .find(|this_counted| this_counted.0 == exec.program)
            {
                Some(this_counted) => {
                    this_counted.1 += 1;
                    this_counted.3 = ordinal;
                }
                None => frame_in_result
                    .counted
                    .push((exec.program, 1, ordinal, ordinal)),
            }
        }
    }
    while frames.ring.len() > keep + 1 {
        frames.ring.pop_front();
    }
}

/// The title's frame heaps flipped (`crate::heapfeed::flipped`).
pub(crate) fn flip() {
    if !on() {
        return;
    }
    let ordinal = host::started();
    let frame = queue::presented() + 1;
    let mut frames = lock(&FRAMES);
    let into = if TOGGLE.load(Relaxed) {
        &mut frames.toggle
    } else {
        &mut frames.ring
    };
    frame_in(into, frame).flips.push(ordinal);
}

/// The submission ordinal at the title's present, before the host's.
static PRESENT_AT: AtomicU64 = AtomicU64::new(0);

/// At the title's present, before anything of it is sent.
pub(crate) fn present_begins() {
    if on() {
        PRESENT_AT.store(host::started(), Relaxed);
    }
}

// ----------------------------------------------------------------------------
// Keys and triggers

/// F8 (the toggle) pressed, for the next present.
static TOGGLE_ASKED: AtomicBool = AtomicBool::new(false);
/// Continuous recording is on.
static TOGGLE: AtomicBool = AtomicBool::new(false);

/// The recorder's key was pressed (`velo_hle`'s input, F8): start or
/// stop continuous recording.
pub fn key() {
    TOGGLE_ASKED.store(true, Relaxed);
}

struct Saves {
    written: u32,
    armed_at: u64,
}

static SAVES: Mutex<Saves> = Mutex::new(Saves {
    written: 0,
    armed_at: 0,
});

/// After the title's present of `frame` and the host's: the frame's
/// ordinals, the flash detector, the keys, a save, the toggle's frames.
pub(crate) fn presented(frame: u64) {
    let Some(c) = config() else { return };
    let host_present = host::started();
    {
        let mut frames = lock(&FRAMES);
        let into = if TOGGLE.load(Relaxed) {
            &mut frames.toggle
        } else {
            &mut frames.ring
        };
        let frame_in_result = frame_in(into, frame);
        frame_in_result.present = Some(PRESENT_AT.load(Relaxed));
        frame_in_result.host_present = Some(host_present);
        // Also where no watched execution is submitted (`submitted` trims
        // too): the ring holds the frames kept and the one in hand.
        while frames.ring.len() > RING_FRAMES + 1 {
            frames.ring.pop_front();
        }
    }
    // What was left on lists never submitted.
    {
        let mut waiting = lock(&PENDING);
        if let Some(this_pending) = waiting.as_mut() {
            let mut lost = 0;
            this_pending.retain(|_, v| {
                let previous = v
                    .last()
                    .is_none_or(|value| value.record_frame + GIVE_UP < frame);
                lost += if previous { v.len() as u64 } else { 0 };
                !previous
            });
            add(at::PENDING_LOST, lost);
        }
    }
    if TOGGLE_ASKED.swap(false, Relaxed) {
        if TOGGLE.load(Relaxed) {
            toggle_off(frame, "F8");
        } else {
            toggle_on(c, frame);
        }
    }
    let flash = if c.flash { flash_poll() } else { None };
    if let Some((at_frame, blocks, score)) = flash {
        TRIGGERS[0].fetch_add(1, Relaxed);
        trigger(
            frame,
            format!(
                "a flash in frame {at_frame} ({blocks} blocks, score {score:.3}), found at the present of frame {frame}"
            ),
            at_frame,
        );
    }
    if TOGGLE.load(Relaxed) {
        close_toggle_frames(frame);
        let stored = SESSION_WRITTEN.load(Relaxed);
        if stored > c.session_cap {
            toggle_off(
                frame,
                "the session's bytes on disk reached VELO_RECORD_TOGGLE_GB",
            );
        }
    }
}

fn trigger(frame: u64, why: String, named: u64) {
    let allowed = {
        let mut lock_result = lock(&SAVES);
        let succeeded = !TOGGLE.load(Relaxed)
            && lock_result.written < MOST_SAVES
            && frame >= lock_result.armed_at;
        if succeeded {
            lock_result.written += 1;
            lock_result.armed_at = frame + REARM;
        }
        succeeded.then_some(lock_result.written)
    };
    match allowed {
        Some(this_allowed) => save(frame, named, this_allowed, &why),
        None => {
            if TRIGGERS[1].fetch_add(1, Relaxed) < 16 {
                tracing::debug!(
                    "pass recorder: {why}; not saved (no saves left, not re-armed, or continuous recording on)"
                );
            }
        }
    }
}

/// The folder records go under: the run's capture folder, else the data
/// folder, else the working folder.
fn base() -> PathBuf {
    capture::folder()
        .cloned()
        .or_else(|| env::var_os("VELO_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."))
}

// ----------------------------------------------------------------------------
// The writer

enum Job {
    /// A file: an optional PRB1 header, then the bytes.
    Write(PathBuf, Option<[u32; 5]>, Vec<u8>),
    Append(PathBuf, String),
}

fn writer() -> &'static Mutex<Sender<Job>> {
    static WRITER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
    WRITER.get_or_init(|| {
        let (send, receive) = mpsc::channel::<Job>();
        let spawned = Builder::new()
            .name("pass recorder".into())
            .spawn(move || write_loop(&receive));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "pass recorder: no writer thread; nothing is saved");
        }
        Mutex::new(send)
    })
}

fn send(task: Job) {
    let raw_bytes = match &task {
        Job::Write(_, _, b) => b.len() as u64,
        Job::Append(_, t) => t.len() as u64,
    };
    QUEUED.fetch_add(raw_bytes, Relaxed);
    add(at::QUEUED_BYTES, raw_bytes);
    if lock(writer()).send(task).is_err() {
        QUEUED.fetch_sub(raw_bytes, Relaxed);
    }
}

fn write_file(path: &Path, head: Option<[u32; 5]>, raw_bytes: &[u8]) -> u64 {
    use std::io::Write;
    let created = File::create(path).and_then(|mut file| {
        if let Some(this_head) = head {
            file.write_all(b"PRB1")?;
            for item in this_head {
                file.write_all(&item.to_le_bytes())?;
            }
        }
        file.write_all(raw_bytes)
    });
    match created {
        Ok(()) => {
            let n = raw_bytes.len() as u64 + if head.is_some() { 24 } else { 0 };
            add(at::WRITTEN_BYTES, n);
            SESSION_WRITTEN.fetch_add(n, Relaxed);
            n
        }
        Err(e) => {
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) < 8 {
                tracing::warn!(error = %e, path = %path.display(), "pass recorder: a file was not written");
            }
            0
        }
    }
}

fn append(file_path: &Path, contents: &str) {
    use std::io::Write;
    let _ = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_path)
        .and_then(|mut value| value.write_all(contents.as_bytes()));
}

/// The writer thread: every job queued, then the chunks that are ready. The
/// jobs come first and all of them, so that a frame's index lines are not
/// kept waiting behind the chunks of the frames before it.
fn write_loop(receive: &Receiver<Job>) {
    let run = |task: Job| match task {
        Job::Write(file_path, head, raw_bytes) => {
            write_file(&file_path, head, &raw_bytes);
            QUEUED.fetch_sub(raw_bytes.len() as u64, Relaxed);
        }
        Job::Append(file_path, contents) => {
            append(&file_path, &contents);
            QUEUED.fetch_sub(contents.len() as u64, Relaxed);
        }
    };
    loop {
        match receive.recv_timeout(Duration::from_millis(4)) {
            Ok(task) => {
                run(task);
                while let Ok(task) = receive.try_recv() {
                    run(task);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        write_chunks();
    }
}

/// The toggle's chunks whose copies have all run on the card (or whose
/// lists were never submitted): written out and given back to the pool.
/// A chunk is written as one file, `pack-<n>.bin`, and each copy in it is a
/// line of the folder's `packs.txt`: the copy's name as the index has it,
/// the pack, the copy's first byte and length in it, and for a texture the
/// five words a `PRB1` header holds. A file for each copy is some two
/// hundred files a frame, and under Proton the writer makes a few hundred a
/// second: the pool then stood full and ten frames in eleven were dropped.
fn write_chunks() {
    use std::fmt::Write;
    static PACKS: AtomicU64 = AtomicU64::new(0);
    let finished = host::finished();
    let current_time = queue::presented();
    let prepared: Vec<(usize, ID3D12Resource, u64, Vec<Entry>)> = with_alloc(|a| {
        let mut prepared = Vec::new();
        for (index, chunk) in a.chunks.iter_mut().enumerate() {
            let Some(sealed) = chunk.sealed else { continue };
            if !chunk.busy || chunk.writing {
                continue;
            }
            let given_up = current_time > sealed + GIVE_UP;
            // A dropped copy is still the card's to write until its list ran.
            let done = chunk.entries.iter().all(|record| {
                record
                    .ordinal
                    .map_or(given_up, |this_ordinal| this_ordinal <= finished)
            });
            if done {
                chunk.writing = true;
                prepared.push((
                    index,
                    chunk.buffer.clone(),
                    chunk.used,
                    mem::take(&mut chunk.entries),
                ));
            }
        }
        prepared
    });
    for (i, buffer, consumed, entries) in prepared {
        let mut payload = ptr::null_mut();
        let span = D3D12_RANGE {
            Begin: 0,
            End: consumed as usize,
        };
        // SAFETY: a read-back buffer whose copies have run.
        let mapped =
            unsafe { buffer.Map(0, Some(&span), Some(&mut payload)) }.is_ok() && !payload.is_null();
        let pack = format!("pack-{}.bin", PACKS.fetch_add(1, Relaxed));
        let mut lines = String::new();
        let mut folder = None;
        for record in &entries {
            match (
                &record.path,
                mapped
                    && !record.dropped
                    && record
                        .ordinal
                        .is_some_and(|this_ordinal| this_ordinal <= finished),
            ) {
                (Some(file_path), true) => {
                    let name = file_path
                        .file_name()
                        .map_or(String::new(), |value| value.to_string_lossy().into_owned());
                    let _ = write!(lines, "{name} {pack} {} {}", record.offset, record.len);
                    for item in record.head.iter().flatten() {
                        let _ = write!(lines, " {item}");
                    }
                    lines.push('\n');
                    folder = folder.or(file_path.parent());
                }
                _ => add(at::LOST, u64::from(!record.dropped)),
            }
        }
        if let Some(folder) = folder {
            // SAFETY: the mapped range (a line was written only if mapped).
            let raw_bytes =
                unsafe { slice::from_raw_parts(payload.cast::<u8>(), consumed as usize) };
            if write_file(&folder.join(&pack), None, raw_bytes) > 0 {
                append(&folder.join("packs.txt"), &lines);
            }
        }
        if mapped {
            // SAFETY: mapped above; nothing written.
            unsafe { buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
        }
        with_alloc(|a| {
            let chunk = &mut a.chunks[i];
            (chunk.used, chunk.busy, chunk.sealed, chunk.writing) = (0, false, None, false);
        });
    }
}

// ----------------------------------------------------------------------------
// The ring's save

/// The list a save reads the ring back with, and the read-back buffer.
struct Saver {
    list: HostList,
    staging: ID3D12Resource,
}

// SAFETY: the host's objects are free-threaded (as `crate::host::Host`'s,
// which holds lists likewise); the list is used under the lock alone.
unsafe impl Send for Saver {}

static SAVER: Mutex<Option<Saver>> = Mutex::new(None);

fn save(frame: u64, named: u64, number: u32, why: &str) {
    let started = Instant::now();
    let frames: Vec<Frame> = {
        let mut everything = lock(&FRAMES);
        let count_result = everything
            .ring
            .iter()
            .take_while(|this_ring| this_ring.frame <= frame)
            .count();
        everything.ring.drain(..count_result).collect()
    };
    let (ring, head, limit) = match with_alloc(|a| {
        a.frozen = true;
        a.ring
            .as_ref()
            .map(|this_ring| (this_ring.buffer.clone(), this_ring.head, this_ring.cap))
    }) {
        Some(r) => r,
        None => {
            with_alloc(|a| a.frozen = false);
            tracing::debug!("pass recorder: {why}; nothing in the ring to save");
            return;
        }
    };
    let folder = base().join(format!("record-{named}-{number}"));
    if let Err(e) = fs::create_dir_all(&folder) {
        with_alloc(|a| a.frozen = false);
        tracing::warn!(error = %e, folder = %folder.display(), "pass recorder: no folder for the save");
        return;
    }
    // The ring's copies still there: (byte in the ring, bytes, file, header).
    let mut reads: Vec<(u64, u64, PathBuf, Option<[u32; 5]>)> = Vec::new();
    let valid = |position: u64| head <= position + limit;
    for this_frame in &frames {
        for exec in &this_frame.execs {
            for duplicate in &exec.copies {
                if let Outcome::Copied(Dest::Ring {
                    pos: position,
                    len: length,
                }) = duplicate.outcome
                    && valid(position)
                {
                    reads.push((
                        position % limit,
                        length,
                        folder.join(format!("f{}-{}", exec.frame, duplicate.tail(exec.id))),
                        Some(duplicate.header()),
                    ));
                }
            }
            for (this_index, c) in exec.consts.iter().enumerate() {
                if let Ok(Dest::Ring {
                    pos: position,
                    len: length,
                }) = c.card
                    && valid(position)
                {
                    reads.push((
                        position % limit,
                        length,
                        folder.join(format!(
                            "f{}-e{}-c{this_index}-card.bin",
                            exec.frame, exec.id
                        )),
                        None,
                    ));
                }
            }
        }
    }
    let total: u64 = reads.iter().map(|this_read| this_read.1).sum();
    let read = read_back(&ring, &reads);
    with_alloc(|a| a.frozen = false);
    let index = index_text(
        &frames,
        "ring save",
        why,
        Some((&|position: u64| valid(position)) as &dyn Fn(u64) -> bool),
        &[],
    );
    send(Job::Write(
        folder.join("index.txt"),
        None,
        index.into_bytes(),
    ));
    for this_frame in &frames {
        constant_files(&folder, this_frame);
    }
    TRIGGERS[2].fetch_add(1, Relaxed);
    tracing::debug!(
        "pass recorder: {why}: saved {} frames ({}..{}) to {}: {} of {} copies read back from the ring ({} MiB), the \
         title held {:.1} ms",
        frames.len(),
        frames.first().map_or(0, |f| f.frame),
        frames.last().map_or(0, |f| f.frame),
        folder.display(),
        read,
        reads.len(),
        total >> 20,
        started.elapsed().as_secs_f64() * 1e3,
    );
}

/// Reads `reads` back from `ring` in batches through the read-back buffer,
/// each batch a list run and waited for; hands the bytes to the writer.
/// The copies read back.
fn read_back(ring: &ID3D12Resource, reads: &[(u64, u64, PathBuf, Option<[u32; 5]>)]) -> usize {
    let Some(host) = host::host() else {
        return 0;
    };
    let mut saver = lock(&SAVER);
    if saver.is_none() {
        let closed_list = host.new_closed_list().ok();
        let staging = buffer(
            D3D12_HEAP_TYPE_READBACK,
            STAGING,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        if let (Some(list), Some(staging)) = (closed_list, staging) {
            *saver = Some(Saver { list, staging });
        }
    }
    let Some(this_saver) = saver.as_ref() else {
        tracing::warn!("pass recorder: no list or read-back buffer for a save");
        return 0;
    };
    let mut finished = 0;
    let mut i = 0;
    while i < reads.len() {
        // A batch: what fits the staging buffer; a copy larger than it alone,
        // through a buffer of its own.
        let mut finish = i;
        let mut consumed = 0u64;
        while finish < reads.len() && consumed.next_multiple_of(ALIGN) + reads[finish].1 <= STAGING
        {
            consumed = consumed.next_multiple_of(ALIGN) + reads[finish].1;
            finish += 1;
        }
        let owned = (finish == i)
            .then(|| {
                buffer(
                    D3D12_HEAP_TYPE_READBACK,
                    reads[i].1,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )
            })
            .flatten();
        if finish == i {
            finish = i + 1;
            if owned.is_none() {
                i = finish;
                continue;
            }
        }
        let into = owned.as_ref().unwrap_or(&this_saver.staging);
        this_saver.list.reset();
        this_saver.list.mark_work();
        let mut location = Vec::with_capacity(finish - i);
        let mut displacement = 0u64;
        for item in &reads[i..finish] {
            displacement = displacement.next_multiple_of(ALIGN);
            // SAFETY: an open list; live buffers; ranges inside both.
            unsafe {
                this_saver
                    .list
                    .list
                    .CopyBufferRegion(into, displacement, ring, item.0, item.1)
            };
            location.push(displacement);
            displacement += item.1;
        }
        this_saver.list.close();
        host.execute(&[&this_saver.list]);
        let mut payload = ptr::null_mut();
        let span = D3D12_RANGE {
            Begin: 0,
            End: displacement as usize,
        };
        // SAFETY: the list was waited for; the mapping spans its copies.
        if unsafe { into.Map(0, Some(&span), Some(&mut payload)) }.is_ok() && !payload.is_null() {
            for (r, &o) in reads[i..finish].iter().zip(&location) {
                // SAFETY: inside the mapped range.
                let raw_bytes = unsafe {
                    slice::from_raw_parts(payload.cast::<u8>().add(o as usize), r.1 as usize)
                }
                .to_vec();
                send(Job::Write(r.2.clone(), r.3, raw_bytes));
                finished += 1;
            }
            // SAFETY: mapped above; nothing written.
            unsafe { into.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
        }
        i = finish;
    }
    finished
}

/// The constants' title bytes of frame `f`'s executions, as raw files.
/// A frame's constants as the title had them at the bind and at the
/// submission: one file, `f<frame>-consts.bin`, each range a line of
/// `packs.txt` as a chunk's copies are ([`write_chunks`]).
fn constant_files(folder: &Path, this_frame: &Frame) {
    use std::fmt::Write;
    let pack = format!("f{}-consts.bin", this_frame.frame);
    let (mut raw_bytes, mut lines) = (Vec::new(), String::new());
    let mut put = |name: String, bytes: &[u8]| {
        let _ = writeln!(lines, "{name} {pack} {} {}", raw_bytes.len(), bytes.len());
        raw_bytes.extend_from_slice(bytes);
    };
    for exec in &this_frame.execs {
        for (index, c) in exec.consts.iter().enumerate() {
            if !c.bind.is_empty() {
                put(
                    format!("f{}-e{}-c{index}-bind.bin", exec.frame, exec.id),
                    &c.bind,
                );
            }
            if let Some(this_submit) = &c.submit {
                put(
                    format!("f{}-e{}-c{index}-submit.bin", exec.frame, exec.id),
                    this_submit,
                );
            }
        }
    }
    if !raw_bytes.is_empty() {
        send(Job::Write(folder.join(&pack), None, raw_bytes));
        send(Job::Append(folder.join("packs.txt"), lines));
    }
}

/// The index's text for `frames`. `valid`: for the ring, whether a copy at
/// a stream position is still there; `dropped`: for the toggle, the frames
/// (at recording) whose copies were dropped.
fn index_text(
    frames: &[Frame],
    category: &str,
    reason: &str,
    valid: Option<&dyn Fn(u64) -> bool>,
    discarded: &[u64],
) -> String {
    use std::fmt::Write;
    let mut t = String::new();
    if !category.is_empty() {
        let _ = writeln!(t, "# pass record: {category}; {reason}");
        let _ = writeln!(
            t,
            "# watched: {}",
            config().map_or(String::new(), |value| value
                .watch
                .iter()
                .map(|this_watch| format!(
                    "{}{}",
                    this_watch.prefix,
                    if this_watch.textures { "" } else { ":c" }
                ))
                .collect::<Vec<_>>()
                .join(" "))
        );
        let _ = writeln!(
            t,
            "# lines: frame <n> flips <ordinals> present <ordinal> host-present <ordinal>; exec <id> frame <n> submission \
             <ordinal> list-in-submission <k> list <id> pos <p> recorded-at-frame <n> program <stage:hash,...> what <command> \
             (a clear by the title: program clear:<title resource>, what its value); \
             copy (file <name>|same-as exec <id> place <place>|refused <why>) role in|out place <place> resource <title> \
             host <host texture> format <texture format> footprint <format> size <w>x<h>x<d> box <x>,<y>,<w>,<h> pitch <p> \
             rows <r> state <hex>; constants place <place> address <hex> bytes <kept> view <size> bind <file|-> submission \
             <file|-> card (<file>|- <why>); counted <program> <count> submissions <first>..<last>"
        );
        let _ = writeln!(
            t,
            "# files: a name that is no file of the folder is a line of packs.txt: <name> <file> <first byte> <bytes>, and \
             for a texture <box w> <box h> <footprint format> <pitch> <rows>"
        );
    }
    let name = |this_exec: &Exec, destination: &Dest, tail: String| -> String {
        let there = match (destination, valid) {
            (Dest::Ring { pos: position, .. }, Some(v)) => v(*position),
            // Recorded for continuous recording that ended before its list's
            // submission: never written.
            (Dest::Pool { .. }, Some(_)) => false,
            _ => true,
        };
        let dropped_here = discarded.contains(&this_exec.record_frame);
        if dropped_here {
            "- dropped (the frame's copies were dropped)".to_owned()
        } else if there {
            format!("f{}-{tail}", this_exec.frame)
        } else {
            "- lost (overwritten in the ring, or recorded for continuous recording that had ended)"
                .to_owned()
        }
    };
    for this_frame in frames {
        let flips: Vec<String> = this_frame.flips.iter().map(u64::to_string).collect();
        let _ = writeln!(
            t,
            "frame {} flips {} present {} host-present {}",
            this_frame.frame,
            if flips.is_empty() {
                "-".to_owned()
            } else {
                flips.join(",")
            },
            this_frame
                .present
                .map_or("-".to_owned(), |this_present| this_present.to_string()),
            this_frame
                .host_present
                .map_or("-".to_owned(), |this_host_present| this_host_present
                    .to_string()),
        );
        let mut execs: Vec<&Exec> = this_frame.execs.iter().collect();
        execs.sort_by_key(|this_exec| {
            (this_exec.submission, this_exec.in_submission, this_exec.pos)
        });
        for this_exec in execs {
            let _ = writeln!(
                t,
                "exec {} frame {} submission {} list-in-submission {} list {} pos {} recorded-at-frame {} program {} what {}",
                this_exec.id,
                this_exec.frame,
                this_exec.submission,
                this_exec.in_submission,
                this_exec.list,
                this_exec.pos,
                this_exec.record_frame,
                this_exec.program,
                this_exec.what
            );
            for this_copy in &this_exec.copies {
                let file = match &this_copy.outcome {
                    Outcome::Copied(copied) => {
                        let name_result = name(this_exec, copied, this_copy.tail(this_exec.id));
                        if name_result.starts_with('-') {
                            name_result
                        } else {
                            format!("file {name_result}")
                        }
                    }
                    Outcome::Same(x, p) => format!("same-as exec {x} place {p}"),
                    Outcome::Refused(reason) => format!("refused {reason}"),
                };
                let _ = writeln!(
                    t,
                    "  copy {file} role {} place {} resource {:#x} host {:#x} format {} footprint {} size {}x{}x{} box {},{},{},{} \
                     pitch {} rows {} state {:#x}",
                    this_copy.role,
                    this_copy.place,
                    this_copy.resource,
                    this_copy.host,
                    this_copy.format,
                    this_copy.footprint,
                    this_copy.size[0],
                    this_copy.size[1],
                    this_copy.size[2],
                    this_copy.boxed[0],
                    this_copy.boxed[1],
                    this_copy.boxed[2],
                    this_copy.boxed[3],
                    this_copy.pitch,
                    this_copy.rows,
                    this_copy.state,
                );
            }
            for (index, c) in this_exec.consts.iter().enumerate() {
                let card = match &c.card {
                    Ok(this_card) => name(
                        this_exec,
                        this_card,
                        format!("e{}-c{index}-card.bin", this_exec.id),
                    ),
                    Err(reason) => format!("- {reason}"),
                };
                let _ = writeln!(
                    t,
                    "  constants place {} address {:#x} bytes {} view {} bind {} submission {} card {card}",
                    c.place,
                    c.address,
                    c.size,
                    c.view,
                    if c.bind.is_empty() {
                        "- (not readable)".to_owned()
                    } else {
                        format!("f{}-e{}-c{index}-bind.bin", this_exec.frame, this_exec.id)
                    },
                    if c.submit.is_some() {
                        format!("f{}-e{}-c{index}-submit.bin", this_exec.frame, this_exec.id)
                    } else {
                        "- (not readable)".to_owned()
                    },
                );
            }
        }
        for (program, n, first, latest) in &this_frame.counted {
            let _ = writeln!(t, "counted {program} {n} submissions {first}..{latest}");
        }
    }
    t
}

// ----------------------------------------------------------------------------
// The toggle

struct Session {
    folder: PathBuf,
    first: u64,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static SESSION_WRITTEN: AtomicU64 = AtomicU64::new(0);

fn session_folder() -> Option<PathBuf> {
    lock(&SESSION).as_ref().map(|item| item.folder.clone())
}

fn toggle_on(c: &Config, frame: u64) {
    let first = frame + 1;
    let folder = base().join(format!("record-toggle-{first}"));
    if let Err(e) = fs::create_dir_all(&folder) {
        tracing::warn!(error = %e, folder = %folder.display(), "pass recorder: no folder for continuous recording");
        return;
    }
    let made = with_alloc(|a| {
        let expected = (c.pool / c.chunk).max(2) as usize;
        while a.chunks.len() < expected {
            match buffer(
                D3D12_HEAP_TYPE_READBACK,
                c.chunk,
                D3D12_RESOURCE_STATE_COPY_DEST,
            ) {
                Some(buffer) => a.chunks.push(Chunk {
                    buffer,
                    used: 0,
                    busy: false,
                    sealed: None,
                    writing: false,
                    entries: Vec::new(),
                }),
                None => break,
            }
        }
        a.assets.clear();
        a.dropped.clear();
        a.dropped_now = false;
        a.chunks.len()
    });
    if made == 0 {
        tracing::warn!("pass recorder: no read-back buffers for continuous recording");
        return;
    }
    SESSION_WRITTEN.store(0, Relaxed);
    let header = index_text(
        &[],
        "continuous recording",
        &format!("from frame {first}"),
        None,
        &[],
    );
    send(Job::Write(
        folder.join("index.txt"),
        None,
        header.into_bytes(),
    ));
    *lock(&SESSION) = Some(Session {
        folder: folder.clone(),
        first,
    });
    // Writer started before any chunk is sealed.
    let _ = writer();
    TOGGLE.store(true, Relaxed);
    tracing::debug!(
        "pass recorder: continuous recording on from frame {first} into {} ({made} read-back chunks of {} MiB)",
        folder.display(),
        c.chunk >> 20
    );
}

fn toggle_off(frame: u64, why: &str) {
    TOGGLE.store(false, Relaxed);
    with_alloc(seal);
    // The frames left: closed as they are (their executions were recorded
    // before the toggle went off).
    close_toggle_frames(u64::MAX);
    let s = lock(&SESSION).take();
    if let Some(s) = s {
        tracing::debug!(
            "pass recorder: continuous recording off at frame {frame} ({why}): frames {}..{frame} in {}, {} MiB written so \
             far (the writer finishes the rest)",
            s.first,
            s.folder.display(),
            SESSION_WRITTEN.load(Relaxed) >> 20,
        );
    }
}

/// The toggle's frames up to `upto`, all of whose lists were submitted: their
/// lines appended to the session's index, their constants written.
fn close_toggle_frames(upto: u64) {
    let Some(folder) = session_folder() else {
        return;
    };
    let closing: Vec<Frame> = {
        let mut frames = lock(&FRAMES);
        let count_result = frames
            .toggle
            .iter()
            .take_while(|this_toggle| this_toggle.frame <= upto)
            .count();
        frames.toggle.drain(..count_result).collect()
    };
    if closing.is_empty() {
        return;
    }
    add(at::TOGGLE_FRAMES, closing.len() as u64);
    let discarded = with_alloc(|a| a.dropped.clone());
    let contents = index_text(&closing, "", "", None, &discarded);
    send(Job::Append(folder.join("index.txt"), contents));
    for item in &closing {
        constant_files(&folder, item);
    }
}

// ----------------------------------------------------------------------------
// The flash detector

struct Slot {
    buffer: ID3D12Resource,
    bytes: u64,
    frame: u64,
    /// The submission that copies the rows (0: not sent yet).
    ordinal: u64,
    pending: bool,
    width: u32,
    format: u32,
    stride: u64,
}

#[derive(Default)]
struct Rows {
    slots: Vec<Slot>,
    /// The slot the present in hand recorded into.
    last: Option<usize>,
    /// Block means of the latest frames read, in frame order.
    history: VecDeque<(u64, Vec<f32>)>,
    said: bool,
}

static ROWS: Mutex<Option<Rows>> = Mutex::new(None);
/// Read-back slots for the presented rows: a present's rows are read when
/// its copy has run, up to this many presents later.
const SLOTS: usize = 4;

fn bytes_per_texel(format: u32) -> Option<u64> {
    match format {
        24 | 28 | 29 | 87 | 91 => Some(4),
        10 => Some(8),
        _ => None,
    }
}

/// In the host's present list, with `texture` (the presented picture)
/// where a copy reads it: every Nth row copied into a read-back slot.
/// Whether it was.
pub(crate) fn rows(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource, frame: u64) -> bool {
    if !config().is_some_and(|value| value.flash) {
        return false;
    }
    // SAFETY: a live texture.
    let d = unsafe { texture.GetDesc() };
    let format = d.Format.0 as u32;
    let mut lock_guard = lock(&ROWS);
    let or_insert_with = lock_guard.get_or_insert_with(Rows::default);
    or_insert_with.last = None;
    let Some(bpp) = bytes_per_texel(format) else {
        if !or_insert_with.said {
            or_insert_with.said = true;
            tracing::warn!(
                format,
                "pass recorder: the flash detector does not read this presented format; it is off"
            );
        }
        return false;
    };
    let (width, height) = (d.Width as u32, d.Height);
    if height < FLASH_ROWS {
        return false;
    }
    let stride = (u64::from(width) * bpp).next_multiple_of(ALIGN);
    let raw_bytes = stride * u64::from(FLASH_ROWS);
    let fitting = or_insert_with
        .slots
        .iter()
        .position(|this_slot| !this_slot.pending && this_slot.bytes >= raw_bytes);
    let location = match fitting {
        Some(location) => location,
        None => {
            // A new slot, or one too small made again.
            let space_left = if or_insert_with.slots.len() < SLOTS {
                Some(or_insert_with.slots.len())
            } else {
                or_insert_with
                    .slots
                    .iter()
                    .position(|this_slot| !this_slot.pending)
            };
            let Some(space_left) = space_left else {
                add(at::ROWS_BUSY, 1);
                return false;
            };
            let Some(buffer) = buffer(
                D3D12_HEAP_TYPE_READBACK,
                raw_bytes,
                D3D12_RESOURCE_STATE_COPY_DEST,
            ) else {
                return false;
            };
            let slot = Slot {
                buffer,
                bytes: raw_bytes,
                frame,
                ordinal: 0,
                pending: false,
                width,
                format,
                stride,
            };
            if space_left == or_insert_with.slots.len() {
                or_insert_with.slots.push(slot);
            } else {
                or_insert_with.slots[space_left] = slot;
            }
            space_left
        }
    };
    let this_slot = &mut or_insert_with.slots[location];
    (
        this_slot.frame,
        this_slot.ordinal,
        this_slot.pending,
        this_slot.width,
        this_slot.format,
        this_slot.stride,
    ) = (frame, 0, true, width, format, stride);
    for index in 0..FLASH_ROWS {
        let y = (2 * index + 1) * height / (2 * FLASH_ROWS);
        let destination = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location does not release.
            pResource: unsafe { mem::transmute_copy(&this_slot.buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: stride * u64::from(index),
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: d.Format,
                        Width: width,
                        Height: 1,
                        Depth: 1,
                        RowPitch: stride as u32,
                    },
                },
            },
        };
        let origin = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let table_row = D3D12_BOX {
            left: 0,
            top: y,
            front: 0,
            right: width,
            bottom: y + 1,
            back: 1,
        };
        // SAFETY: an open list; the texture in the copy source state; the
        // row inside it and the slot's range.
        unsafe { list.CopyTextureRegion(&destination, 0, 0, 0, &origin, Some(&table_row)) };
    }
    or_insert_with.last = Some(location);
    add(at::ROWS, 1);
    true
}

/// The present list [`rows`] recorded into was sent: `flown`, the
/// submission it flies as, or 0 if it was run and waited for.
pub(crate) fn rows_sent(recorded: bool, flown: u64) {
    if !recorded {
        return;
    }
    let mut lock_guard = lock(&ROWS);
    if let Some(this_lock_guard) = lock_guard.as_mut()
        && let Some(location) = this_lock_guard.last.take()
    {
        this_lock_guard.slots[location].ordinal = if flown != 0 {
            flown
        } else {
            host::started().max(1)
        };
    }
}

/// A 16-bit float.
fn half(number: u16) -> f32 {
    let (sign, exp, man) = (
        u32::from(number >> 15),
        u32::from((number >> 10) & 0x1f),
        u32::from(number & 0x3ff),
    );
    let magnitude = match exp {
        0 => man as f32 / 1024.0 / 16384.0,
        31 => f32::INFINITY,
        _ => f32::from_bits(((exp + 112) << 23) | (man << 13)),
    };
    if sign == 1 { -magnitude } else { magnitude }
}

fn luma(format: u32, raw_bytes: &[u8]) -> f32 {
    match format {
        28 | 29 => {
            (0.2126 * f32::from(raw_bytes[0])
                + 0.7152 * f32::from(raw_bytes[1])
                + 0.0722 * f32::from(raw_bytes[2]))
                / 255.0
        }
        87 | 91 => {
            (0.2126 * f32::from(raw_bytes[2])
                + 0.7152 * f32::from(raw_bytes[1])
                + 0.0722 * f32::from(raw_bytes[0]))
                / 255.0
        }
        24 => {
            let from_le_bytes_result =
                u32::from_le_bytes([raw_bytes[0], raw_bytes[1], raw_bytes[2], raw_bytes[3]]);
            let character =
                |number: u32| ((from_le_bytes_result >> number) & 0x3ff) as f32 / 1023.0;
            0.2126 * character(0) + 0.7152 * character(10) + 0.0722 * character(20)
        }
        10 => {
            let callback = |number: usize| {
                half(u16::from_le_bytes([
                    raw_bytes[2 * number],
                    raw_bytes[2 * number + 1],
                ]))
            };
            0.2126 * callback(0) + 0.7152 * callback(1) + 0.0722 * callback(2)
        }
        _ => 0.0,
    }
}

/// The rows read back so far reduced to block means, and the newest three
/// frames compared: a flash's frame, its blocks and its score.
fn flash_poll() -> Option<(u64, u32, f32)> {
    let finished = host::finished();
    let mut lock_guard = lock(&ROWS);
    let this_lock_guard = lock_guard.as_mut()?;
    let mut read: Vec<(u64, Vec<f32>)> = Vec::new();
    for slot in this_lock_guard
        .slots
        .iter_mut()
        .filter(|slot| slot.pending && slot.ordinal != 0 && slot.ordinal <= finished)
    {
        slot.pending = false;
        let Some(bpp) = bytes_per_texel(slot.format) else {
            continue;
        };
        let mut payload = ptr::null_mut();
        let length = slot.stride * u64::from(FLASH_ROWS);
        let span = D3D12_RANGE {
            Begin: 0,
            End: length as usize,
        };
        // SAFETY: the copy has run; the mapping spans the rows.
        if unsafe { slot.buffer.Map(0, Some(&span), Some(&mut payload)) }.is_err()
            || payload.is_null()
        {
            continue;
        }
        // SAFETY: mapped above.
        let raw_bytes = unsafe { slice::from_raw_parts(payload.cast::<u8>(), length as usize) };
        let columns = FLASH_COLUMNS as usize;
        let bands = (FLASH_ROWS / 4) as usize;
        let mut sums = vec![0f32; bands * columns];
        let mut counts = vec![0u32; bands * columns];
        for table_row in 0..FLASH_ROWS as usize {
            let text_line = &raw_bytes[table_row * slot.stride as usize..];
            for index in 0..slot.width as usize {
                let second = (table_row / 4) * columns + index * columns / slot.width as usize;
                sums[second] += luma(
                    slot.format,
                    &text_line[index * bpp as usize..][..bpp as usize],
                );
                counts[second] += 1;
            }
        }
        // SAFETY: mapped above; nothing written.
        unsafe {
            slot.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }))
        };
        read.push((
            slot.frame,
            sums.iter()
                .zip(&counts)
                .map(|(running_sum, &total)| running_sum / total.max(1) as f32)
                .collect(),
        ));
    }
    read.sort_by_key(|this_read| this_read.0);
    let mut located = None;
    for (frame, means) in read {
        if this_lock_guard
            .history
            .back()
            .is_some_and(|value| value.0 + 1 != frame || value.1.len() != means.len())
        {
            this_lock_guard.history.clear();
        }
        this_lock_guard.history.push_back((frame, means));
        while this_lock_guard.history.len() > 3 {
            this_lock_guard.history.pop_front();
        }
        if this_lock_guard.history.len() < 3 {
            continue;
        }
        let (left, right, cc) = (
            &this_lock_guard.history[0].1,
            &this_lock_guard.history[1].1,
            &this_lock_guard.history[2].1,
        );
        let mut blocks = 0;
        let mut best = 0f32;
        for index in 0..right.len() {
            let (d1, d2, d3) = (
                (right[index] - left[index]).abs(),
                (right[index] - cc[index]).abs(),
                (left[index] - cc[index]).abs(),
            );
            if d3 < AGREE {
                let score = d1.min(d2);
                best = best.max(score);
                if d1 > JUMP && d2 > JUMP {
                    blocks += 1;
                }
            }
        }
        if best > f32::from_bits(BEST.load(Relaxed)) {
            BEST.store(best.to_bits(), Relaxed);
        }
        if blocks >= FLASH_BLOCKS && located.is_none() {
            located = Some((this_lock_guard.history[1].0, blocks, best));
        }
    }
    located
}

// ----------------------------------------------------------------------------
// The report

/// The report's line, per frame.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let n: Vec<u64> = COUNTS.iter().map(|total| total.swap(0, Relaxed)).collect();
    let f = |number: usize| n[number] as f64 / frames;
    let waiting: u64 = with_alloc(|a| {
        a.chunks
            .iter()
            .filter(|chunk| chunk.busy && chunk.sealed.is_some())
            .map(|chunk| chunk.used)
            .sum()
    });
    tracing::debug!(
        "  pass recorder, per frame: {:.1} watched executions, {:.1} in full, {:.1} counted only; texture copies {:.1} \
         ({:.1} MiB), refused {:.2} at the frame's cap, {:.2} for room, {:.2} while saving, {:.2} the list had no use of, {:.2} \
         multisampled or other, {:.2} dropped with their frame; {:.1} inputs copied before this frame, {:.1} asset \
         textures copied before this session; constant ranges {:.1} ({:.2} over the cap, {:.2} cut short), {:.1} read on \
         the card, {:.1} not; ring {:.1} MiB a frame of {} MiB; {:.2} executions on lists never submitted; flash detector: {:.2} \
         frames read, {:.2} with no free slot, largest score {:.3}; triggers since the start: {} flashes, {} not \
         saved, {} saves written; toggle {}: {:.2} frames closed, {} dropped, {:.1} MiB queued to the writer and {:.1} \
         written, backlog {:.1} MiB, {:.2} copies lost",
        f(at::WATCHED),
        f(at::FULL),
        f(at::COUNTED),
        f(at::COPIES),
        f(at::COPY_BYTES) / f64::from(1 << 20),
        f(at::CAP),
        f(at::ROOM),
        f(at::FROZEN),
        f(at::STATE),
        f(at::KIND),
        f(at::DROPPED),
        f(at::SAME),
        f(at::ASSET),
        f(at::CONSTS),
        f(at::CONSTS_CAP),
        f(at::CONSTS_CUT),
        f(at::CARD),
        f(at::CARD_NONE),
        f(at::RING_BYTES) / f64::from(1 << 20),
        config().map_or(0, |c| c.ring >> 20),
        f(at::PENDING_LOST),
        f(at::ROWS),
        f(at::ROWS_BUSY),
        f32::from_bits(BEST.swap(0, Relaxed)),
        TRIGGERS[0].load(Relaxed),
        TRIGGERS[1].load(Relaxed),
        TRIGGERS[2].load(Relaxed),
        if TOGGLE.load(Relaxed) { "on" } else { "off" },
        f(at::TOGGLE_FRAMES),
        n[at::TOGGLE_DROPPED],
        f(at::QUEUED_BYTES) / f64::from(1 << 20),
        f(at::WRITTEN_BYTES) / f64::from(1 << 20),
        (QUEUED.load(Relaxed) + waiting) as f64 / f64::from(1 << 20),
        f(at::LOST),
    );
}
