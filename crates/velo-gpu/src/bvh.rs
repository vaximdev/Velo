//! The console's ray-tracing structure builder (`XboxBvhBuilder.dll`) at its API boundary:
//! the title's calls into it, hooked at the title's imports (`apps/velo` places them), and
//! the two title functions every block of structure memory comes from and goes back through
//! (`xmem_alloc_wc_256_or_break`, `xmem_free_bvh`), detoured beside them. The DLL's prebuild,
//! build, rehydrate and copy are not called while the host has ray tracing: the prebuild is
//! answered with the host device's sizes, so every size the title holds for a structure and
//! its scratch is the host's, and the other three with host structures alone (`crate::rt`).
//! The title's structure memory is then the layer's buffers on the card: each block the title
//! asks for is a host buffer and its card address ([`structure_block`]), and a free of one
//! releases it ([`structure_freed`]); the title's own allocator over its arena's block runs
//! unchanged, over a card address. Of the DLL only its constructor, its destructor and
//! `Set64BitMortonCodes` run. Without host ray tracing the prebuild is the DLL's own and the two
//! memory functions run as they were: the title then sizes, allocates and calls as on the
//! console, and the calls make nothing. The imports and the two detours are placed together
//! or not at all (`apps/velo` `bvh_builder`); without them nothing builds the title's
//! structures, and the builder's own programs never run (`crate::pipeline`, `of_builder`).

use crate::descriptor::View;
use crate::host;
use crate::host::Host;
use crate::perf_flags;
use crate::pieces;
use crate::pieces::Reader;
use crate::rt;
use crate::safecopy;
use std::env;
use std::mem;
use std::slice;
#[cfg(feature = "diagnostics")]
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use velo_core::switch;

/// Set once the four are in place (see [`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn set_hooked_for_test(flag: bool) {
    HOOKED.store(flag, Ordering::Release);
}

/// The DLL's `GetRaytracingAccelerationStructurePrebuildInfo`, as the title's import was bound.
static CONSOLE_PREBUILD: AtomicUsize = AtomicUsize::new(0);

/// Whether the calls are hooked: only then are host structures built.
pub(crate) fn hooked() -> bool {
    HOOKED.load(Ordering::Relaxed)
}

pub(crate) const PRIMARY_GATHER_WITH_FAR: &str = "3592426e3e9142d8";
pub(crate) const IRRADIANCE_GATHER_WITH_FAR: &str = "b58eb3ca6ee46427";
const NVIDIA_VENDOR: u32 = 0x10de;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GatherBarriers {
    pub(crate) before: bool,
    pub(crate) after: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GatherBarrierMode {
    Auto,
    On,
    Off,
}

fn gather_barrier_mode(value: Option<&std::ffi::OsStr>) -> GatherBarrierMode {
    const WORDS: [&str; 9] = ["auto", "1", "on", "true", "yes", "0", "off", "false", "no"];
    match switch::word_in("VELO_GATHER_BARRIERS", value, &WORDS) {
        Some("1" | "on" | "true" | "yes") => GatherBarrierMode::On,
        Some("0" | "off" | "false" | "no") => GatherBarrierMode::Off,
        _ => GatherBarrierMode::Auto,
    }
}

fn gather_barriers_wanted(chosen_mode: GatherBarrierMode, vendor: Option<u32>) -> bool {
    match chosen_mode {
        GatherBarrierMode::On => true,
        GatherBarrierMode::Off => false,
        GatherBarrierMode::Auto => vendor != Some(NVIDIA_VENDOR),
    }
}

fn is_far_gather(hash: &str) -> bool {
    matches!(hash, PRIMARY_GATHER_WITH_FAR | IRRADIANCE_GATHER_WITH_FAR)
}

fn gather_barriers_with(
    digest: &str,
    traces_host_structures: bool,
    desired: bool,
) -> GatherBarriers {
    let around = desired && traces_host_structures && is_far_gather(digest);
    GatherBarriers {
        before: around,
        after: around,
    }
}

fn gather_barriers_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&enabled) = ON.get() {
        return enabled;
    }
    let mode = gather_barrier_mode(env::var_os("VELO_GATHER_BARRIERS").as_deref());
    let host = host::host_if_initialized();
    if mode == GatherBarrierMode::Auto && host.is_none() {
        return true;
    }
    let vendor = host.and_then(Host::adapter_vendor);
    *ON.get_or_init(|| {
        let on = gather_barriers_wanted(mode, vendor);
        tracing::info!(
            on,
            ?mode,
            vendor = format_args!("{:#06x}", vendor.unwrap_or(0)),
            "host ray tracing: full barriers around the far-structure V-buffer gathers \
             (VELO_GATHER_BARRIERS=auto|on|off; auto is on for every card that is not NVIDIA)"
        );
        on
    })
}

pub(crate) fn gather_barriers(digest: &str, traces_host_structures: bool) -> GatherBarriers {
    if !traces_host_structures || !is_far_gather(digest) {
        return GatherBarriers::default();
    }
    gather_barriers_with(digest, traces_host_structures, gather_barriers_enabled())
}

/// Reads a `T` of title memory at `at` (any title address); None if it is
/// not readable.
#[inline]
fn read<T: Copy + Default>(location: u64) -> Option<T> {
    if location < 0x1_0000 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let raw_bytes = unsafe { slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    if safecopy::copy_known(
        location as *const u8,
        raw_bytes.as_mut_ptr(),
        raw_bytes.len(),
    ) {
        return Some(v);
    }
    host::read_into(location as *const u8, raw_bytes).then_some(v)
}

/// The bytes of an index buffer in the console's packed format (DXGI
/// format 53 in a geometry description), at `ib`, as the builder's
/// triangle loaders read it (`ReloadTriangles.ll`, `LoadTriangles.ll`): a
/// 12-byte header whose first dword's low 17 bits count 16-byte block
/// records after it, then a dword per triangle (the second header dword
/// counts them), then 16-bit indices, which a block record places at up
/// to 2 × 0x1FFFF bytes and a triangle's dword up to 254 bytes further.
/// The end is taken from the block records (all of them read); 0 if the
/// header cannot be read. The bytes are read from the system copy of a
/// piece's address.
pub(crate) fn packed_indices(ib: u64) -> u64 {
    // A piece's address is not memory: its system copy is read
    // (`crate::pieces`).
    let ib = pieces::readable(ib, 12, Reader::PackedIndices);
    let (Some(d0), Some(d1)) = (read::<u32>(ib), read::<u32>(ib + 4)) else {
        return 0;
    };
    let blocks = u64::from(d0 & 0x1FFFF);
    let mut records = vec![0u8; (blocks * 16) as usize];
    let succeeded = records.is_empty()
        || (perf_flags::rt_fast_read()
            && ib + 12 >= 0x1_0000
            && safecopy::copy_known((ib + 12) as *const u8, records.as_mut_ptr(), records.len()))
        || host::read_into((ib + 12) as *const u8, &mut records);
    if succeeded {
        packed_indices_len(d0, d1, &records)
    } else {
        // The records could not be read: the furthest placement falls back
        // to the format's maximum.
        packed_indices_len(d0, d1, &[])
    }
}

/// Reads the first two header dwords `(d0, d1)` of a packed index buffer.
pub(crate) fn packed_indices_header(ib: u64) -> Option<[u32; 2]> {
    let ib = pieces::readable(ib, 8, Reader::PackedIndices);
    Some([read::<u32>(ib)?, read::<u32>(ib + 4)?])
}

/// The header and block-record arithmetic of [`packed_indices`], pure: the
/// length of a packed index buffer with header dwords `d0`, `d1` and its
/// block records read (empty where there are none or they could not be
/// read, in which case the furthest placement is the format's maximum).
fn packed_indices_len(d0: u32, d1: u32, records: &[u8]) -> u64 {
    let blocks = u64::from(d0 & 0x1FFFF);
    let triangles = 12 + 16 * blocks;
    let indices = triangles + 4 * u64::from(d1);
    let mut furthest = 0u64;
    for chunk in records.chunks_exact(16) {
        let x = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let y = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        furthest = furthest.max(u64::from(((x << 2) & 0x1_0000) | (y & 0xFFFF)));
    }
    if records.is_empty() {
        furthest = 0x1FFFF;
    }
    indices + 2 * furthest + 256 + 4
}

/// The address a view of a ray-tracing structure names, for a shader that takes it as
/// numbers (`draw.rs` `host_word`) or for the host structure mapped there (`crate::rt`): a
/// shader resource view of dimension
/// `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE` (11), no resource, its `Location`
/// in the description's dwords 4 and 5. Only with the builder's calls hooked: without them no
/// structure is built, and a program is given 0.
pub(crate) fn structure_view(resource_view: &View) -> Option<u64> {
    if !hooked() {
        return None;
    }
    let View::Shader(_, Some(d)) = resource_view else {
        return None;
    };
    if d[1] != 11 {
        return None;
    }
    let location = u64::from(d[4]) | u64::from(d[5]) << 32;
    (location != 0).then_some(location)
}

/// In place of `XboxBvhBuilder::GetRaytracingAccelerationStructurePrebuildInfo(inputs,
/// stream, info)`: `info` (result, scratch and update scratch sizes, 24 bytes) is the host's
/// answer for the D3D12 inputs at `inputs` (`crate::rt`), or without host ray tracing the
/// DLL's own.
pub extern "system" fn prebuild(
    current: usize,
    inputs: *const u8,
    stream: *const u8,
    details: *mut u8,
) {
    let _zone = velo_tracy::zone!("ray tracing: the title asks a structure's sizes");
    match rt::prebuild(inputs as u64, stream as u64) {
        Some(sizes) if !details.is_null() => {
            // SAFETY: the title's out-parameter, 24 bytes it gave for the answer.
            unsafe { details.cast::<[u64; 3]>().write_unaligned(sizes) };
        }
        Some(_) => {}
        None => {
            // SAFETY: the DLL's function as the title's import was bound (set before any call
            // reaches this hook), called as the title calls it.
            let console: extern "system" fn(usize, *const u8, *const u8, *mut u8) =
                unsafe { mem::transmute(CONSOLE_PREBUILD.load(Ordering::Acquire)) };
            console(current, inputs, stream, details);
        }
    }
}

/// In place of `XboxBvhBuilder::BuildRaytracingAccelerationStructureBatched2X(
/// list, count, descs)`: the host structures alone.
pub extern "system" fn build(_this: usize, list: usize, total: u32, descriptors: *const u8) {
    let _zone = velo_tracy::zone!("ray tracing: the title builds structures");
    rt::built(list, total, descriptors);
}

/// In place of `XboxBvhBuilder::RehydrateRaytracingAccelerationStructureBatched2X(
/// list, count, descs, cpu addresses of the sources)`: the host structures alone. The DLL's
/// call is an HRESULT (E_INVALIDARG for a source that is not dehydrated); the host
/// build does not read the source, and answers S_OK.
pub extern "system" fn rehydrate(
    _this: usize,
    list: usize,
    total: u32,
    descriptors: *const u8,
    cpu: *const u64,
) -> i32 {
    let _zone = velo_tracy::zone!("ray tracing: the title rehydrates structures");
    rt::rehydrated(list, total, descriptors, cpu);
    0
}

/// In place of `XboxBvhBuilder::CopyRaytracingAccelerationStructure(list, destination,
/// source, mode)` (the title compacts with it): the host structures alone (a compaction
/// compacts the host's).
pub extern "system" fn copy(
    _this: usize,
    list: usize,
    destination: u64,
    source: u64,
    chosen_mode: u32,
) {
    let _zone = velo_tracy::zone!("ray tracing: the title copies a structure");
    rt::copied(list, destination, source, chosen_mode);
}

/// In place of `xmem_alloc_wc_256_or_break(size)`: a block of structure memory of `size`
/// bytes, a host buffer's card address (`crate::rt::block`); the title's own function (`title`)
/// makes it without host ray tracing, or where no buffer could be made.
pub fn structure_block(size: u64, title: impl FnOnce(u64) -> u64) -> u64 {
    rt::block(size, title)
}

/// In place of `xmem_free_bvh(memory)`: the title gives back the structure memory at `at`
/// (`crate::rt::freed`). True: the title's own function is to run as well (a range its arena
/// handed out goes back to the arena; memory the layer did not make goes where the title sends
/// it).
pub fn structure_freed(location: u64) -> bool {
    rt::freed(location)
}

/// The hooks are in place (`apps/velo` detoured the two memory functions, then wrote the
/// title's imports); `console_prebuild` is what the prebuild's import was bound to, called when
/// the host has no ray tracing. Before this, the detoured memory functions run as they were.
pub fn now_hooked(console_prebuild: usize) {
    CONSOLE_PREBUILD.store(console_prebuild, Ordering::Release);
    HOOKED.store(true, Ordering::Release);
    tracing::info!(
        "ray-tracing structure builder: the title's calls into it are hooked (prebuild, build, rehydrate, copy), \
         and its structure memory's two functions (a block, a free); the host answers them while it has ray tracing"
    );
}

/// The title's global that holds its ray-tracing structure arena (`g_mem_bvh_arena_q`, an
/// allocator object or null), in the image (0: not known for this build).
static ARENA: AtomicUsize = AtomicUsize::new(0);

/// The title's allocation-failure counts of structure memory (`g_mem_bvh_alloc_fail_count_q`,
/// two qwords), in the image (0: not known for this build).
static FAILURES: AtomicUsize = AtomicUsize::new(0);

/// The addresses of the title's `g_mem_bvh_arena_q` and `g_mem_bvh_alloc_fail_count_q`.
pub fn arena_at(global: usize, failures: Option<usize>) {
    ARENA.store(global, Ordering::Release);
    FAILURES.store(failures.unwrap_or(0), Ordering::Release);
}

/// The title's arena object and its vtable entry at `slot`; `None` without one (not known for
/// this build, none made yet, or after the device's end).
fn arena_entry(slot: u64) -> Option<(u64, u64)> {
    let global = ARENA.load(Ordering::Acquire) as u64;
    let arena = read::<u64>(global).filter(|&item| item != 0)?;
    let record = read::<u64>(read::<u64>(arena)? + slot).filter(|&item| item != 0)?;
    Some((arena, record))
}

/// The size of the range the title's structure arena handed out at `at` (on its 256 bytes), 0
/// for an address it did not hand out or without an arena. By the allocator's own size entry
/// (its vtable's +0x48, (this, address)), which takes a lock of the title's: call it with no
/// lock of the layer held.
pub(crate) fn handed_out(location: u64) -> u64 {
    let Some((arena, record)) = arena_entry(0x48) else {
        return 0;
    };
    // SAFETY: the title's allocator's size entry, called as the title calls it.
    let size: extern "system" fn(u64, u64) -> u64 = unsafe { mem::transmute(record as usize) };
    size(arena, location)
}

/// Whether `at` lies in the title's structure arena's block (its vtable's +0xC0, (this,
/// address), what `xmem_free_bvh` asks); false without an arena. A title lock, as
/// [`handed_out`].
pub(crate) fn in_arena(location: u64) -> bool {
    let Some((arena, record)) = arena_entry(0xC0) else {
        return false;
    };
    // SAFETY: the title's allocator's owns entry, called as `xmem_free_bvh` calls it.
    let owns: extern "system" fn(u64, u64) -> u8 = unsafe { mem::transmute(record as usize) };
    owns(arena, location) != 0
}

/// The title's count of failed allocations of structure memory since its start (the larger of
/// its two qwords: `rt_scene_render_update` copies the one into the other at each update and
/// the allocators add to one); `None` where not known for this build.
#[cfg(feature = "diagnostics")]
pub(crate) fn alloc_failures() -> Option<u64> {
    let location = FAILURES.load(Ordering::Acquire) as u64;
    if location == 0 {
        return None;
    }
    Some(read::<u64>(location)?.max(read::<u64>(location + 8)?))
}

/// Binds since the last report of each program that walks structures ([`walker_bound`]).
#[cfg(feature = "diagnostics")]
static WALKS: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// A compute program that reads title memory by address, or traces a host structure, is bound for a dispatch (diagnostics): one of the title's programs with a node
/// test, the only ones that do either (64 of them; [`WALKERS`] names the 13 read so far).
/// Counted by program for the report.
#[cfg(feature = "diagnostics")]
pub(crate) fn walker_bound(digest: &str) {
    let mut walks = WALKS.lock().unwrap_or_else(|error| error.into_inner());
    match walks.iter_mut().find(|walk| walk.0 == digest) {
        Some(this_walks) => this_walks.1 += 1,
        None => walks.push((digest.to_owned(), 1)),
    }
}

/// The frame line (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let mut walks = mem::take(&mut *WALKS.lock().unwrap_or_else(|error| error.into_inner()));
    if !walks.is_empty() {
        walks.sort_by(|first, second| second.1.cmp(&first.1).then_with(|| first.0.cmp(&second.0)));
        let text: Vec<String> = walks
            .iter()
            .map(|(digest, n)| {
                let name = WALKERS
                    .iter()
                    .find(|walker| walker.0 == digest)
                    .map_or("", |walkers| walkers.1);
                format!("{digest} {name} {:.2}", *n as f64 / frames)
            })
            .collect();
        tracing::debug!(
            "  programs that walk structures, binds for a dispatch per frame ({} programs): {}",
            walks.len(),
            text.join(", ")
        );
    }
    crate::memory::report(frames);
}

/// The title's programs that walk structures (`image_bvh*`): velo hash,
/// name.
#[cfg(feature = "diagnostics")]
const WALKERS: [(&str, &str); 13] = [
    ("0873f80dd84a3c5c", "RaytraceShadows_Mixed"),
    (
        "17829ac71aab4e8d",
        "RTDistantShadowTraceTemporalUpsample4X32_Tiled",
    ),
    ("32ed072b9f845048", "LaserLightShadowRaytracing"),
    ("3592426e3e9142d8", "Primary_GatherVBuffer_WithFar"),
    ("36f04a4ed0ad1d9b", "GatherAlphaVBuffer_WithFar"),
    ("559d9f0184e15fe3", "TraceShadowRays_Checkerboard"),
    (
        "6d7fe7745ab9c6d8",
        "RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar",
    ),
    ("a1b20bc47e3c9597", "RTDistantShadowTrace32_Tiled"),
    (
        "afeea48bbb9913ad",
        "RTDistantShadowTraceLeakPlugTemporalUpsample4X32_Tiled",
    ),
    ("b58eb3ca6ee46427", "IrradianceCache_GatherVBuffer_WithFar"),
    ("e8c962358d862e3f", "RTDistantShadowTraceLeakPlug32_Tiled"),
    (
        "f22a76fcb967ee59",
        "ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar",
    ),
    ("f607780aa8e502d0", "IrradianceCache_ShadowTrace_WithFar"),
];

/// In the timing run (`VELO_GPU_TIMING`): the card's time of each program that walks
/// structures (diagnostics). `by`: the commands' time by what they ran (`copystat.rs`): count,
/// microseconds, the longest.
#[cfg(feature = "diagnostics")]
pub(crate) fn timing_line(by: &[(String, (u64, u64, u64))], frames: f64) {
    let hash_of = |contents: &str| -> Option<String> {
        let location = contents.find("[compute ")? + "[compute ".len();
        Some(contents[location..].chars().take(16).collect())
    };
    let ms = |micros: u64| micros as f64 / 1e3 / frames;
    let mut walks: Vec<(&'static str, u64, u64, u64)> = Vec::new();
    for (subject, (n, micros, longest)) in by {
        let Some(digest) = hash_of(subject) else {
            continue;
        };
        if let Some((_, name)) = WALKERS.iter().find(|(h, _)| *h == digest) {
            match walks.iter_mut().find(|this_walk| this_walk.0 == *name) {
                Some(w) => (w.1, w.2, w.3) = (w.1 + n, w.2 + micros, w.3.max(*longest)),
                None => walks.push((name, *n, *micros, *longest)),
            }
        }
    }
    walks.sort_by_key(|this_walk| std::cmp::Reverse(this_walk.2));
    let walk_text: Vec<String> = walks
        .iter()
        .map(|(name, n, micros, longest)| {
            format!(
                "{name} {:.2} ms in {:.1} (longest {:.2} ms)",
                ms(*micros),
                *n as f64 / frames,
                *longest as f64 / 1e3
            )
        })
        .collect();
    tracing::debug!(
        "  the card's time (timing run), ray tracing: the programs that walk structures {:.1} ms a frame: {}",
        ms(walks.iter().map(|w| w.2).sum()),
        if walk_text.is_empty() {
            "none".to_owned()
        } else {
            walk_text.join(", ")
        },
    );
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{
        GatherBarrierMode, GatherBarriers, IRRADIANCE_GATHER_WITH_FAR, PRIMARY_GATHER_WITH_FAR,
        gather_barrier_mode, gather_barriers_wanted, gather_barriers_with, packed_indices_len,
    };

    const AROUND: GatherBarriers = GatherBarriers {
        before: true,
        after: true,
    };
    const NONE: GatherBarriers = GatherBarriers {
        before: false,
        after: false,
    };

    #[test]
    fn gather_barrier_switch_reads_auto_on_and_off_words() {
        for auto in [None, Some(""), Some("auto"), Some(" AUTO "), Some("maybe")] {
            assert_eq!(
                gather_barrier_mode(auto.map(OsStr::new)),
                GatherBarrierMode::Auto,
                "{auto:?}"
            );
        }
        for enabled in ["1", "on", "ON", "true", "yes", " on\r\n"] {
            assert_eq!(
                gather_barrier_mode(Some(OsStr::new(enabled))),
                GatherBarrierMode::On,
                "{enabled:?}"
            );
        }
        for off in ["0", "off", "OFF", "false", "no", "\toff "] {
            assert_eq!(
                gather_barrier_mode(Some(OsStr::new(off))),
                GatherBarrierMode::Off,
                "{off:?}"
            );
        }
    }

    #[test]
    fn auto_gather_barriers_are_on_for_every_card_but_nvidia() {
        let auto = GatherBarrierMode::Auto;
        assert!(!gather_barriers_wanted(auto, Some(0x10de)));
        assert!(gather_barriers_wanted(auto, Some(0x1002)));
        assert!(gather_barriers_wanted(auto, Some(0x8086)));
        assert!(gather_barriers_wanted(auto, Some(0x1414)));
        assert!(gather_barriers_wanted(auto, None));
    }

    #[test]
    fn a_forced_gather_barrier_switch_wins_over_the_card() {
        for vendor in [Some(0x10de), Some(0x1002), Some(0x8086), None] {
            assert!(
                gather_barriers_wanted(GatherBarrierMode::On, vendor),
                "{vendor:?}"
            );
            assert!(
                !gather_barriers_wanted(GatherBarrierMode::Off, vendor),
                "{vendor:?}"
            );
        }
    }

    #[test]
    fn both_far_gathers_that_trace_get_a_barrier_before_and_after() {
        assert_eq!(
            gather_barriers_with(PRIMARY_GATHER_WITH_FAR, true, true),
            AROUND
        );
        assert_eq!(
            gather_barriers_with(IRRADIANCE_GATHER_WITH_FAR, true, true),
            AROUND
        );
    }

    #[test]
    fn no_gather_barrier_when_switched_off_not_tracing_or_another_program() {
        for digest in [PRIMARY_GATHER_WITH_FAR, IRRADIANCE_GATHER_WITH_FAR] {
            assert_eq!(gather_barriers_with(digest, true, false), NONE);
            assert_eq!(gather_barriers_with(digest, false, true), NONE);
        }
        for another in [
            "36f04a4ed0ad1d9b",
            "6d7fe7745ab9c6d8",
            "f607780aa8e502d0",
            "214cae4f6e1ef745",
            "",
        ] {
            assert_eq!(gather_barriers_with(another, true, true), NONE, "{another}");
        }
    }

    /// A 16-byte block record: `x` and `y` as the loaders read them.
    fn record(x: u32, y: u32) -> [u8; 16] {
        let mut r = [0u8; 16];
        r[0..4].copy_from_slice(&x.to_le_bytes());
        r[4..8].copy_from_slice(&y.to_le_bytes());
        r
    }

    /// A packed index buffer the old 4096-record cap handled correctly: every
    /// record is inside the scanned window, so the length is unchanged by the
    /// full scan.
    #[test]
    fn packed_indices_len_preserved_within_old_cap() {
        let blocks = 100u32;
        let d1 = 50u32;
        let mut records = Vec::new();
        for index in 0..blocks {
            // Record 30 places its indices furthest, inside the old window.
            records.extend_from_slice(&record(0, if index == 30 { 0x1234 } else { 0 }));
        }
        // 12 header + 16*blocks triangles + 4*d1 indices + 2*furthest + 256 + 4.
        let expected = 12 + 16 * u64::from(blocks) + 4 * u64::from(d1) + 2 * 0x1234 + 256 + 4;
        assert_eq!(packed_indices_len(blocks, d1, &records), expected);
    }

    /// A packed index buffer larger than the old cap: the furthest placement
    /// sits in record 4500, past the first 4096 records the old scan read.
    /// Pre-fix the capped scan missed it and returned 120272, under-sizing the
    /// host copy; post-fix the full scan returns 251342.
    #[test]
    fn packed_indices_len_scans_past_4096_records() {
        let blocks = 5000u32;
        let d1 = 10000u32;
        let mut records = Vec::new();
        for index in 0..blocks {
            records.extend_from_slice(&record(0, if index == 4500 { 0xFFFF } else { 0 }));
        }
        let expected = 12 + 16 * u64::from(blocks) + 4 * u64::from(d1) + 2 * 0xFFFF + 256 + 4;
        assert_eq!(expected, 251342);
        assert_eq!(packed_indices_len(blocks, d1, &records), expected);
    }
}
