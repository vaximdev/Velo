//! Ray-tracing CPU and VRAM optimizations (on by default; each individually
//! disableable via `VELO_OPT_RT_*=0`):
//!
//! - `VELO_OPT_RT_PREBUILD_MEMO`: caches `GetRaytracingAccelerationStructurePrebuildInfo`
//!   by input geometry shape.
//! - `VELO_OPT_RT_KEPT_PLACE`: reuses a standing acceleration structure's buffer/span
//!   when rebuilding or updating at the same address and size, avoiding the title's
//!   arena lock and duplicate span reservation.
//! - `VELO_OPT_RT_LIVE_LEAN`: builds `rt::Live` in one pass, deduplicating host
//!   buffers before cloning COM pointers (eliminating redundant `AddRef`/`Release` ops).
//! - `VELO_OPT_RT_NO_POSITIONS`: when `VELO_SHADER_REPLACE=0` (and no shader binds
//!   the positions pool), skips copying BLAS triangle positions into the pool.
//! - `VELO_OPT_RT_ONE_READ`: reads the 24-byte RT header and 56-byte geometry desc
//!   from title memory in a single contiguous read instead of per-field reads.
//! - `VELO_OPT_RT_SAID_LOCAL`: per-thread cache ahead of `walks_bound` / `walks_unbuilt`
//!   so repeated binds skip even the shared `RwLock`.

use super::BOTTOMS;
use super::Holds;
use super::LIVE;
use super::Live;
use super::LiveRanges;
use super::NONE;
use super::Span;
use super::TABLES;
use super::map_read;
use super::upload_live;
use crate::host;
use crate::safecopy;
use crate::shader_replace;
use std::collections::{HashMap, HashSet};
use std::env;
use std::hash::{BuildHasherDefault, Hasher};
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

struct Switches {
    memo: bool,
    kept: bool,
    lean: bool,
    no_positions: bool,
    one_read: bool,
    said_local: bool,
    replace_off: bool,
}

static SWITCHES: OnceLock<Switches> = OnceLock::new();

fn enabled(name: &str) -> bool {
    !env::var(name).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

#[inline]
fn switches() -> &'static Switches {
    if let Some(switch) = SWITCHES.get() {
        return switch;
    }
    switches_init()
}

#[cold]
#[inline(never)]
fn switches_init() -> &'static Switches {
    SWITCHES.get_or_init(|| {
        let s = Switches {
            memo: enabled("VELO_OPT_RT_PREBUILD_MEMO"),
            kept: enabled("VELO_OPT_RT_KEPT_PLACE"),
            lean: enabled("VELO_OPT_RT_LIVE_LEAN"),
            no_positions: enabled("VELO_OPT_RT_NO_POSITIONS"),
            one_read: enabled("VELO_OPT_RT_ONE_READ"),
            said_local: enabled("VELO_OPT_RT_SAID_LOCAL"),
            replace_off: shader_replace::switched_off(),
        };
        tracing::info!(
            prebuild_memo = s.memo,
            kept_place = s.kept,
            live_lean = s.lean,
            no_positions = s.no_positions && s.replace_off,
            one_read = s.one_read,
            said_local = s.said_local,
            "ray tracing CPU optimizations (VELO_OPT_RT_*)"
        );
        s
    })
}

// ---- PREBUILD_MEMO ----

// Prebuild info depends on shape and address presence. No GPU virtual
// addresses enter this cache, so a BLAS move preserves compatible entries.
fn key_into(
    k: &mut Vec<u64>,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
) -> bool {
    k.clear();
    if inputs.DescsLayout != D3D12_ELEMENTS_LAYOUT_ARRAY {
        return false;
    }
    let present = |number: u64| u64::from(number != 0);
    let head = (u64::from(inputs.Type.0 as u32) << 32) | u64::from(inputs.Flags.0 as u32);
    if inputs.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL {
        // SAFETY: top-level inputs use `InstanceDescs`.
        let instances = unsafe { inputs.Anonymous.InstanceDescs };
        k.extend([head, (u64::from(inputs.NumDescs) << 1) | present(instances)]);
        return true;
    }
    if geometries.len() != inputs.NumDescs as usize {
        return false;
    }
    k.reserve(2 + 4 * geometries.len());
    k.push(head);
    k.push(u64::from(inputs.NumDescs) << 1);
    for geometry in geometries {
        if geometry.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
            k.clear();
            return false;
        }
        // SAFETY: checked `Type == TRIANGLES`.
        let t = unsafe { geometry.Anonymous.Triangles };
        k.push(
            (u64::from(geometry.Flags.0 as u32) << 32)
                | (present(t.Transform3x4) << 2)
                | (present(t.IndexBuffer) << 1)
                | present(t.VertexBuffer.StartAddress),
        );
        k.push((u64::from(t.IndexFormat.0 as u32) << 32) | u64::from(t.VertexFormat.0 as u32));
        k.push((u64::from(t.IndexCount) << 32) | u64::from(t.VertexCount));
        k.push(t.VertexBuffer.StrideInBytes);
    }
    true
}

#[derive(Default)]
struct Words(u64);

impl Hasher for Words {
    fn write(&mut self, raw_bytes: &[u8]) {
        for chunk in raw_bytes.chunks(8) {
            let mut w = [0u8; 8];
            w[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(w));
        }
    }

    fn write_u64(&mut self, number: u64) {
        self.0 = (self.0.rotate_left(5) ^ number).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn write_usize(&mut self, number: usize) {
        self.write_u64(number as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

struct Slot {
    key: Arc<[u64]>,
    answer: [u64; 3],
    asked: bool,
}

struct Memo {
    index: HashMap<Arc<[u64]>, usize, BuildHasherDefault<Words>>,
    slots: Vec<Slot>,
    hand: usize,
    most: usize,
}

const MEMO_MOST: usize = 1 << 17;

impl Memo {
    fn new(most: usize) -> Memo {
        Memo {
            index: HashMap::default(),
            slots: Vec::new(),
            hand: 0,
            most: most.max(1),
        }
    }

    fn get(&mut self, lookup_key: &[u64]) -> Option<[u64; 3]> {
        let &get_result = self.index.get(lookup_key)?;
        let slot = &mut self.slots[get_result];
        slot.asked = true;
        Some(slot.answer)
    }

    fn put(&mut self, lookup_key: &[u64], answer: [u64; 3]) -> bool {
        if let Some(&i) = self.index.get(lookup_key) {
            self.slots[i].answer = answer;
            return false;
        }
        let lookup_key: Arc<[u64]> = Arc::from(lookup_key);
        if self.slots.len() < self.most {
            self.index.insert(lookup_key.clone(), self.slots.len());
            self.slots.push(Slot {
                key: lookup_key,
                answer,
                asked: false,
            });
            return false;
        }
        while self.slots[self.hand].asked {
            self.slots[self.hand].asked = false;
            self.hand = (self.hand + 1) % self.slots.len();
        }
        let this_hand = self.hand;
        self.hand = (this_hand + 1) % self.slots.len();
        let previous = mem::replace(
            &mut self.slots[this_hand],
            Slot {
                key: lookup_key.clone(),
                answer,
                asked: false,
            },
        );
        self.index.remove(&previous.key);
        self.index.insert(lookup_key, this_hand);
        true
    }
}

static MEMO: Mutex<Option<Memo>> = Mutex::new(None);
static MEMO_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(super) fn memo_counts() -> [u64; 3] {
    MEMO_COUNTS
        .each_ref()
        .map(|item| item.load(Ordering::Relaxed))
}

#[derive(Clone, Copy)]
enum Pending {
    Nothing,
    Keep,
}

thread_local! {
    static KEY: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
    static PENDING: std::cell::Cell<Pending> = const { std::cell::Cell::new(Pending::Nothing) };
}

fn info_words(details: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO) -> [u64; 3] {
    [
        details.ResultDataMaxSizeInBytes,
        details.ScratchDataSizeInBytes,
        details.UpdateScratchDataSizeInBytes,
    ]
}

fn words_info(w: [u64; 3]) -> D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO {
        ResultDataMaxSizeInBytes: w[0],
        ScratchDataSizeInBytes: w[1],
        UpdateScratchDataSizeInBytes: w[2],
    }
}

pub(super) fn prebuild_known(
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    details: &mut D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
) -> bool {
    if !switches().memo {
        return false;
    }
    let (known, waiting) = KEY.with(|k| {
        let mut k = k.borrow_mut();
        if !key_into(&mut k, inputs, geometries) {
            return (None, Pending::Nothing);
        }
        match MEMO
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
            .and_then(|this_memo| this_memo.get(&k))
        {
            Some(known) => (Some(known), Pending::Nothing),
            None => (None, Pending::Keep),
        }
    });
    PENDING.with(|p| p.set(waiting));
    let Some(known) = known else {
        return false;
    };
    MEMO_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    *details = words_info(known);
    true
}

pub(super) fn prebuild_asked(details: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO) {
    if !switches().memo {
        return;
    }
    if !matches!(PENDING.with(|p| p.replace(Pending::Nothing)), Pending::Keep) {
        return;
    }
    let misses = MEMO_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
    let evicted = KEY.with(|k| {
        MEMO.lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(|| Memo::new(MEMO_MOST))
            .put(&k.borrow(), info_words(details))
    });
    if evicted && MEMO_COUNTS[2].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::info!(
            shapes = MEMO_MOST,
            answered = MEMO_COUNTS[0].load(Ordering::Relaxed),
            asked = misses,
            "RT prebuild memo full; evicting shapes not asked for since the CLOCK hand last passed"
        );
    }
}

// ---- KEPT_PLACE ----

pub(super) fn kept_place(
    destination: u64,
    need: u64,
) -> Option<(ID3D12Resource, Option<Arc<Span>>)> {
    if !switches().kept {
        return None;
    }
    // Read the current MAP under its lock. Slab leases, including compacted
    // ones, are validated by record_jobs against the current generation.
    map_read()
        .as_ref()
        .and_then(|value| value.get(&destination))
        .filter(|item| item.lease.is_none() && item.size == need)
        .map(|item| (item.resource.clone(), item.span.clone()))
}

// ---- LIVE_LEAN ----

pub(super) fn live_lean() -> Option<Arc<Live>> {
    if !switches().lean {
        return None;
    }
    let mut retained = LIVE.write().unwrap_or_else(|error| error.into_inner());
    let map_read_result = map_read();
    // Check the generation under the MAP read lock so a compacted address
    // and its generation are always sampled from the same publication.
    let location = BOTTOMS.load(Ordering::Acquire);
    if let Some((made_at, alive)) = retained.as_ref()
        && *made_at == location
    {
        return Some(alive.clone());
    }
    let map_or_result = retained
        .as_ref()
        .map_or(0, |this_retained| this_retained.1.entries as usize + 64);
    let mut table = Vec::with_capacity(2 * map_or_result);
    let mut offsets = Vec::with_capacity(map_or_result);
    let mut ranges = Vec::with_capacity(map_or_result);
    let mut leases = Vec::new();
    let mut spans = Vec::with_capacity(map_or_result);
    let mut buffers: Vec<ID3D12Resource> = Vec::new();
    let mut visited = HashSet::new();
    let mut latest = 0usize;
    for (&name, r) in map_read_result
        .iter()
        .flat_map(|item| item.iter())
        .filter(|(_, r)| !r.top)
    {
        table.push(name);
        table.push(r.gpu);
        offsets.push(r.range.as_ref().map_or(NONE, |x| x.at as u32));
        if let Some(x) = &r.range {
            ranges.push(x.arc());
        }
        if let Some(x) = &r.lease {
            leases.push(x.clone());
        }
        if let Some(x) = &r.span {
            spans.push(x.clone());
        }
        let raw_value = r.resource.as_raw() as usize;
        if raw_value != latest && visited.insert(raw_value) {
            buffers.push(r.resource.clone());
        }
        latest = raw_value;
    }
    drop(map_read_result);
    buffers.sort_unstable_by_key(|buffer| buffer.as_raw() as usize);
    let entries = (table.len() / 2) as u32;
    let upload = upload_live(&table, &offsets);
    let alive = Arc::new(Live {
        table,
        offsets,
        entries,
        upload,
        holds: Arc::new(Holds {
            buffers,
            leases,
            spans,
            chunk_holds: Vec::new(),
        }),
        ranges: Arc::new(LiveRanges::Flat(ranges)),
    });
    TABLES.fetch_add(1, Ordering::Relaxed);
    let previous = retained.replace((location, alive.clone()));
    drop(retained);
    drop(previous);
    Some(alive)
}

// ---- NO_POSITIONS ----

static POOL_WANTED: AtomicBool = AtomicBool::new(false);

pub(super) fn copied_triangles(triangles: u64) -> u64 {
    let switches_result = switches();
    if switches_result.no_positions
        && switches_result.replace_off
        && !POOL_WANTED.load(Ordering::Relaxed)
    {
        0
    } else {
        triangles
    }
}

pub(super) fn pool_asked() {
    let switches_result = switches();
    if !(switches_result.no_positions && switches_result.replace_off)
        || POOL_WANTED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    tracing::warn!(
        "RT positions pool requested while VELO_SHADER_REPLACE=0; re-enabling BLAS position copies"
    );
}

// ---- ONE_READ ----

const WINDOW_MOST: usize = 64;

#[derive(Clone, Copy)]
struct Window {
    at: u64,
    len: usize,
    bytes: [u8; WINDOW_MOST],
}

thread_local! {
    static WINDOW: std::cell::Cell<Option<Window>> = const { std::cell::Cell::new(None) };
}

pub(super) struct Opened {
    restore: Option<Option<Window>>,
}

impl Drop for Opened {
    fn drop(&mut self) {
        if let Some(earlier) = self.restore {
            WINDOW.with(|w| w.set(earlier));
        }
    }
}

pub(super) fn window(location: u64, length: usize) -> Opened {
    if !switches().one_read || location < 0x1_0000 || length > WINDOW_MOST {
        return Opened { restore: None };
    }
    let earlier = WINDOW.with(|w| w.get());
    let mut raw_bytes = [0u8; WINDOW_MOST];
    let succeeded = safecopy::copy_known(location as *const u8, raw_bytes.as_mut_ptr(), length)
        || host::read_into(location as *const u8, &mut raw_bytes[..length]);
    let current_time = succeeded.then_some(Window {
        at: location,
        len: length,
        bytes: raw_bytes,
    });
    WINDOW.with(|w| w.set(current_time));
    Opened {
        restore: Some(earlier),
    }
}

#[inline]
pub(super) fn windowed<T: Copy + Default>(location: u64) -> Option<T> {
    if !switches().one_read {
        return None;
    }
    let w = WINDOW.with(|w| w.get())?;
    from_window(&w, location)
}

fn from_window<T: Copy + Default>(window: &Window, location: u64) -> Option<T> {
    let off = usize::try_from(location.checked_sub(window.at)?).ok()?;
    let size_of_result = size_of::<T>();
    if off.checked_add(size_of_result)? > window.len {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is `Copy` plain data of `n` bytes, and `off + n <= w.len <= WINDOW_MOST`.
    unsafe {
        ptr::copy_nonoverlapping(
            window.bytes.as_ptr().add(off),
            (&raw mut v).cast::<u8>(),
            size_of_result,
        )
    };
    Some(v)
}

// ---- SAID_LOCAL ----

pub(super) const SAID_BOUND: usize = 0;
pub(super) const SAID_UNBUILT: usize = 1;

thread_local! {
    static SAID_HERE: std::cell::RefCell<[HashSet<String>; 2]> =
        std::cell::RefCell::new([HashSet::new(), HashSet::new()]);
}

pub(super) fn said_here(which: usize, digest: &str) -> bool {
    if !switches().said_local {
        return false;
    }
    SAID_HERE.with(|s| {
        let mut sets = s.borrow_mut();
        let visited = &mut sets[which];
        if visited.contains(digest) {
            return true;
        }
        visited.insert(digest.to_owned());
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32;

    fn triangles(
        vb: u64,
        ib: u64,
        tf: u64,
        vertices: u32,
        indices: u32,
    ) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        D3D12_RAYTRACING_GEOMETRY_DESC {
            Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
            Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
            Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                    Transform3x4: tf,
                    IndexFormat: Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT,
                    VertexFormat: Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT,
                    IndexCount: indices,
                    VertexCount: vertices,
                    IndexBuffer: ib,
                    VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: vb,
                        StrideInBytes: 12,
                    },
                },
            },
        }
    }

    fn bottom(
        descriptors: &[D3D12_RAYTRACING_GEOMETRY_DESC],
        flag_bits: i32,
    ) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flag_bits),
            NumDescs: descriptors.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: descriptors.as_ptr(),
            },
        }
    }

    #[test]
    fn prebuild_memo_key_ignores_nonzero_addresses_and_respects_shape() {
        let mut ka = Vec::new();
        let mut kb = Vec::new();
        let mut kc = Vec::new();
        let first = [triangles(0x1000, 0x2000, 0, 30, 90)];
        let second = [triangles(0x9000_0000, 0x7000, 0, 30, 90)];
        let c = [triangles(0x1000, 0, 0, 30, 90)];
        assert!(key_into(&mut ka, &bottom(&first, 2), &first));
        assert!(key_into(&mut kb, &bottom(&second, 2), &second));
        assert!(key_into(&mut kc, &bottom(&c, 2), &c));
        assert_eq!(ka, kb);
        assert_ne!(ka, kc);
    }

    #[test]
    fn prebuild_memo_evicts_unasked_shapes_first_and_keeps_its_index_whole() {
        let mut memo = Memo::new(3);
        assert!(!memo.put(&[1], [10, 11, 12]));
        assert!(!memo.put(&[2], [20, 21, 22]));
        assert!(!memo.put(&[3], [30, 31, 32]));
        assert!(!memo.put(&[2], [25, 26, 27]));
        assert_eq!(memo.get(&[2]), Some([25, 26, 27]));
        assert_eq!(memo.get(&[1]), Some([10, 11, 12]));
        assert!(memo.put(&[4], [40, 41, 42]));
        assert_eq!(memo.get(&[3]), None);
        assert_eq!(memo.get(&[1]), Some([10, 11, 12]));
        assert_eq!(memo.get(&[2]), Some([25, 26, 27]));
        assert_eq!(memo.get(&[4]), Some([40, 41, 42]));
        for this_index in 5..200u64 {
            memo.put(&[this_index, this_index], [this_index; 3]);
            assert_eq!(memo.get(&[this_index, this_index]), Some([this_index; 3]));
            assert_eq!(memo.slots.len(), 3);
            assert_eq!(memo.index.len(), 3);
            for (i, slot) in memo.slots.iter().enumerate() {
                assert_eq!(memo.index.get(&slot.key[..]), Some(&i));
            }
        }
        assert_eq!(MEMO_MOST, 131_072);
    }

    #[test]
    fn window_reads_exact_slices_and_rejects_out_of_bounds() {
        let mut raw_bytes = [0u8; WINDOW_MOST];
        raw_bytes[0..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        raw_bytes[16..24].copy_from_slice(&0xdead_beef_cafe_babeu64.to_le_bytes());
        let window = Window {
            at: 0x10_0000,
            len: 24,
            bytes: raw_bytes,
        };
        assert_eq!(from_window::<u32>(&window, 0x10_0000), Some(0x1234_5678));
        assert_eq!(
            from_window::<u64>(&window, 0x10_0010),
            Some(0xdead_beef_cafe_babe)
        );
        assert_eq!(from_window::<u32>(&window, 0x10_0016), None);
        assert_eq!(from_window::<u32>(&window, 0x0f_fffc), None);
    }
}
