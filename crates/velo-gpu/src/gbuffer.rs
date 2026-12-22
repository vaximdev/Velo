//! The title's G-buffer, watched while DLSS Ray Reconstruction is the
//! upscaler (`crate::dlss`): its guides (diffuse and specular albedo,
//! normals, roughness) come from the targets of the title's opaque deferred
//! pass. Ray reconstruction guide extraction.
//!
//! The set (`known-pipelines.bin`: 5,427 opaque deferred pipelines declare
//! it) is `[29, 28, 28, 28, 34, 28]` with depth: RGBA8 sRGB, RGBA8 x3,
//! RG16F, RGBA8. Read from its pixel shaders' translations:
//!
//! - 0 (sRGB): `base * (1 - metalness)`, the diffuse albedo.
//! - 1: red smoothness (`1 - roughness`); green, blue, alpha a 24-bit
//!   octahedral world normal, 12 bits a side, low byte in green.
//! - 2: `sqrt(1 - sqrt(1 - F0))` per channel: the specular albedo, encoded.
//! - 4 (RG16F): motion vectors; 3 and 5: no guide.
//!
//! Slots 0 to 2 go through [`crate::rrdecode`] before they are handed to
//! ray reconstruction.

use crate::frame;
use crate::resource;
use std::cmp::Reverse;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

use crate::object::This;

// DXGI formats of the title's deferred pass.
const RGBA8_UNORM: u32 = 28;
const RGBA8_UNORM_SRGB: u32 = 29;
const RG16_FLOAT: u32 = 34;
/// The G-buffer's colour targets.
const COLOUR_TARGETS: usize = 6;
/// The slot of the motion vectors.
const MOTION_SLOT: usize = 4;
/// The slots the guides are read from: albedo, normals with smoothness,
/// specular.
const GUIDE_SLOTS: [usize; 3] = [0, 1, 2];

/// Frames a G-buffer seen stays good for the upscaling (its targets are the
/// same textures from frame to frame; this drops a set the title stopped
/// binding: a menu, a load).
pub(crate) const FRESH_FRAMES: u64 = 1;

/// Whether a render target set (eight colour formats, then depth's) is the
/// title's G-buffer: RGBA8 (sRGB or not) in slots 0 to 3 and 5, RG16F in
/// slot 4, nothing in 6 and 7, with depth. Its blended decal pipelines draw
/// into six RGBA8 targets instead.
pub(crate) fn is_gbuffer(formats: &[u32; 9]) -> bool {
    let rgba8 = |number: u32| number == RGBA8_UNORM || number == RGBA8_UNORM_SRGB;
    (0..COLOUR_TARGETS).all(|index| {
        if index == MOTION_SLOT {
            formats[index] == RG16_FLOAT
        } else {
            rgba8(formats[index])
        }
    }) && formats[COLOUR_TARGETS..8].iter().all(|&format| format == 0)
        && formats[8] != 0
}

/// Whether a G-buffer seen at frame `seen` of `size` can guide an upscaling
/// at frame `now` of a `render`-sized scene.
pub(crate) fn usable(
    visited: u64,
    current_time: u64,
    size: [u32; 2],
    render: [u32; 2],
) -> Result<(), &'static str> {
    if current_time.saturating_sub(visited) > FRESH_FRAMES {
        return Err("no G-buffer bound in the last frames");
    }
    if size[0] < render[0] || size[1] < render[1] {
        return Err("the G-buffer is smaller than the scene");
    }
    Ok(())
}

/// Each guide is read over the active render rectangle.
pub(crate) fn guides_cover(sizes: [Option<[u64; 2]>; 3], render: [u32; 2]) -> bool {
    sizes.into_iter().all(|size| {
        size.is_some_and(|[width, height]| {
            width >= u64::from(render[0]) && height >= u64::from(render[1])
        })
    })
}

/// Binds are watched (ray reconstruction was asked for and can run).
static WATCHING: AtomicBool = AtomicBool::new(false);

pub(crate) fn watch(enabled: bool) {
    WATCHING.store(enabled, Relaxed);
}

/// Whether render target binds are to be shown to [`targets_bound`].
pub(crate) fn watching() -> bool {
    WATCHING.load(Relaxed)
}

/// The last G-buffer bound: the title resources in the guide slots, whether
/// the albedo target was bound sRGB, its size and the frame.
struct Seen {
    slots: [usize; 3],
    albedo_srgb: bool,
    size: [u32; 2],
    frame: u64,
    vectors: usize,
    depth: usize,
}

const KEPT: usize = 8;

static SEEN: Mutex<Vec<Seen>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) static WATCH_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Render targets were bound (`crate::draw`): `formats` as [`is_gbuffer`]
/// takes them, `slots` the title's resources in the colour slots (0 where
/// none). Kept if they are the G-buffer.
pub(crate) fn targets_bound(formats: &[u32; 9], slots: &[usize; 8], depth: usize) {
    if !watching() || !is_gbuffer(formats) {
        return;
    }
    let Some(first) = resource::host_resource(slots[0] as This) else {
        return;
    };
    // SAFETY: a live texture.
    let descriptor = unsafe { first.GetDesc() };
    let seen = Seen {
        slots: GUIDE_SLOTS.map(|guide_slot| slots[guide_slot]),
        albedo_srgb: formats[0] == RGBA8_UNORM_SRGB,
        size: [descriptor.Width as u32, descriptor.Height],
        frame: frame::current(),
        vectors: slots[MOTION_SLOT],
        depth,
    };
    let mut everything = SEEN.lock().unwrap_or_else(|error| error.into_inner());
    if everything.is_empty() {
        tracing::info!(size = ?seen.size, ?formats, "DLSS Ray Reconstruction: the title's G-buffer found (its guides come from it)");
    }
    let larger_current = everything.iter().any(|retained| {
        (seen.size[0] < retained.size[0] || seen.size[1] < retained.size[1])
            && seen.frame.saturating_sub(retained.frame) < REPLACED_AFTER
    });
    if larger_current {
        SMALLER_PASSED.fetch_add(1, Relaxed);
    } else {
        for (target, &resource) in GUIDE_TARGETS.iter().zip(&seen.slots) {
            target.store(resource, Relaxed);
        }
    }
    keep(&mut everything, seen);
}

fn area(size: [u32; 2]) -> u64 {
    u64::from(size[0]) * u64::from(size[1])
}

fn keep(seens: &mut Vec<Seen>, visited: Seen) {
    if let Some(location) = seens.iter().position(|seen| {
        seen.size == visited.size && seen.vectors == visited.vectors && seen.depth == visited.depth
    }) {
        seens[location] = visited;
        return;
    }
    if seens.len() >= KEPT
        && let Some((location, evicted)) = seens
            .iter()
            .enumerate()
            .min_by_key(|(_, seen)| (seen.frame, area(seen.size)))
    {
        if evicted.frame == visited.frame && area(evicted.size) > area(visited.size) {
            return;
        }
        seens.swap_remove(location);
    }
    seens.push(visited);
}

/// Forgets the G-buffer seen: at the title's frame reset and when its upscaler context goes, the
/// targets are made again (a stale one kept ray reconstruction off).
pub(crate) fn clear() {
    let mut visited = SEEN.lock().unwrap_or_else(|error| error.into_inner());
    for target in &GUIDE_TARGETS {
        target.store(0, Relaxed);
    }
    visited.clear();
}

fn pairs(visited: (usize, usize), dispatch: (usize, usize)) -> bool {
    let single = |visited: usize, named: usize| {
        visited != 0 && (visited == named || resource::same_backing(visited as This, named as This))
    };
    single(visited.0, dispatch.0) && single(visited.1, dispatch.1)
}

#[derive(Clone, Copy)]
struct Sighting {
    frame: u64,
    size: [u32; 2],
    own: bool,
}

fn pick(visited: &[Sighting], current_time: u64, render: [u32; 2]) -> Result<usize, &'static str> {
    let renewed =
        |sighting: &Sighting| usable(sighting.frame, current_time, sighting.size, render).is_ok();
    let best = visited
        .iter()
        .enumerate()
        .filter(|(_, s)| s.own && renewed(s))
        .min_by_key(|(_, s)| {
            (
                current_time.saturating_sub(s.frame),
                u64::from(s.size[0]) * u64::from(s.size[1]),
            )
        });
    if let Some((location, _)) = best {
        return Ok(location);
    }
    if visited.is_empty() {
        return Err("no G-buffer bound yet");
    }
    if let Some(s) = visited
        .iter()
        .filter(|this_visited| this_visited.own)
        .max_by_key(|this_visited| this_visited.frame)
    {
        return usable(s.frame, current_time, s.size, render)
            .and(Err("no G-buffer bound in the last frames"));
    }
    visited
        .iter()
        .enumerate()
        .filter(|(_, s)| renewed(s))
        .min_by_key(|(_, s)| (current_time.saturating_sub(s.frame), Reverse(area(s.size))))
        .map(|(location, _)| location)
        .ok_or("no G-buffer pass wrote the dispatch's motion vectors and depth")
}

static NOT_OWN_TAKEN: AtomicU64 = AtomicU64::new(0);

fn not_own_taken(seen: (usize, usize), dispatch: (usize, usize), size: [u32; 2]) {
    let taken = NOT_OWN_TAKEN.fetch_add(1, Relaxed);
    if taken < 8 || taken % 4096 == 0 {
        tracing::warn!(
            seen_vectors = format_args!("{:#x}", seen.0),
            seen_depth = format_args!("{:#x}", seen.1),
            dispatch_vectors = format_args!("{:#x}", dispatch.0),
            dispatch_depth = format_args!("{:#x}", dispatch.1),
            ?size,
            taken = taken + 1,
            "DLSS Ray Reconstruction: no G-buffer pass wrote the dispatch's motion vectors and depth; the freshest \
             largest pass is taken"
        );
    }
}

static GUIDE_TARGETS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// The guide slot title resource `resource` is bound to in the G-buffer kept, while binds are watched.
pub(crate) fn guide_slot(resource: usize) -> Option<usize> {
    if resource == 0 || !watching() {
        return None;
    }
    GUIDE_TARGETS
        .iter()
        .position(|target| target.load(Relaxed) == resource)
}

/// Whether a title entry taking a guide target to the undefined layout keeps the host layout: no discard flag
/// and host memory of its own, so ray reconstruction still samples the guide written this frame.
pub(crate) fn keeps_guide_layout(
    layout: [u32; 2],
    flag_bits: u32,
    guide: bool,
    pooled: bool,
    aliased: bool,
) -> bool {
    const UNDEFINED: u32 = u32::MAX;
    const DISCARD: u32 = 1;
    guide
        && !pooled
        && !aliased
        && flag_bits & DISCARD == 0
        && layout[0] != UNDEFINED
        && layout[1] == UNDEFINED
}

static GUIDES_PLANNED: AtomicU64 = AtomicU64::new(u64::MAX);

pub(crate) fn guides_planned() {
    GUIDES_PLANNED.store(frame::current(), Relaxed);
}

static GUIDE_DISCARDS: AtomicU64 = AtomicU64::new(0);

/// Logs, rate limited, a title entry taking the target of guide `slot` to the undefined layout.
pub(crate) fn guide_discarded(slot: usize, layout: [u32; 2], kept: bool, list: u64) {
    let seen = GUIDE_DISCARDS.fetch_add(1, Relaxed);
    if seen < 8 || seen % 4096 == 0 {
        let frame = frame::current();
        tracing::info!(
            slot,
            ?layout,
            kept,
            list,
            frame,
            planned_this_frame = GUIDES_PLANNED.load(Relaxed) == frame,
            seen = seen + 1,
            "DLSS Ray Reconstruction: the title took a guide target to the undefined layout"
        );
    }
}

static GUIDE_DISCARD_FLAGS: AtomicU64 = AtomicU64::new(0);

/// Logs, rate limited, if the title ever sets `DISCARD` (`flags & 1 != 0`) on a guide slot (`0..=2`).
pub(crate) fn guide_discard_flagged(slot: usize, layout: [u32; 2], flags: u32, list: u64) {
    let seen = GUIDE_DISCARD_FLAGS.fetch_add(1, Relaxed) + 1;
    if seen <= 8 || seen.is_power_of_two() {
        let frame = frame::current();
        tracing::info!(
            slot,
            ?layout,
            flags = format_args!("{flags:#x}"),
            list,
            frame,
            seen,
            "DLSS Ray Reconstruction: title barrier carried DISCARD flag on guide slot"
        );
    }
}

/// Frames the largest G-buffer seen is kept over smaller ones ([`targets_bound`]).
const REPLACED_AFTER: u64 = 2;

/// Smaller G-buffer binds passed over for the scene's own ([`targets_bound`]).
static SMALLER_PASSED: AtomicU64 = AtomicU64::new(0);

/// The G-buffer targets the guides come from.
pub(crate) struct Guides {
    /// Title resources: albedo, normals with smoothness, specular.
    pub targets: [This; 3],
    /// The albedo target was bound sRGB (read through an sRGB view).
    pub albedo_srgb: bool,
}

/// The guides for a `render`-sized scene; why not if there are none.
pub(crate) fn guides(
    render: [u32; 2],
    vectors: usize,
    depth: usize,
) -> Result<Guides, &'static str> {
    let everything = SEEN.lock().unwrap_or_else(|error| error.into_inner());
    let sightings: Vec<Sighting> = everything
        .iter()
        .map(|this_everything| Sighting {
            frame: this_everything.frame,
            size: this_everything.size,
            own: pairs(
                (this_everything.vectors, this_everything.depth),
                (vectors, depth),
            ),
        })
        .collect();
    let location = pick(&sightings, frame::current(), render)?;
    let visited = &everything[location];
    if !sightings[location].own {
        not_own_taken(
            (visited.vectors, visited.depth),
            (vectors, depth),
            visited.size,
        );
    }
    let targets = visited.slots.map(|slot| slot as This);
    if targets
        .iter()
        .any(|&this_target| !resource::is_resource(this_target))
    {
        return Err("a G-buffer target of a guide is gone");
    }
    for (target, &resource) in GUIDE_TARGETS.iter().zip(&visited.slots) {
        target.store(resource, Relaxed);
    }
    Ok(Guides {
        targets,
        albedo_srgb: visited.albedo_srgb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_guide_must_cover_both_render_dimensions() {
        let render = [2560, 1440];
        let full = Some([2560, 1440]);
        assert!(guides_cover([full; 3], render));
        assert!(!guides_cover([full, Some([2559, 1440]), full], render));
        assert!(!guides_cover([full, full, Some([2560, 1439])], render));
        assert!(!guides_cover([full, full, None], render));
    }

    #[test]
    fn the_gbuffer_is_recognised() {
        let mut f = [29, 28, 28, 28, 34, 28, 0, 0, 45];
        assert!(is_gbuffer(&f));
        f[0] = 28;
        assert!(is_gbuffer(&f));
        // Without depth, a seventh target, RG16F last, the decals' six
        // RGBA8, the lit scene's targets: not it.
        assert!(!is_gbuffer(&[29, 28, 28, 28, 34, 28, 0, 0, 0]));
        assert!(!is_gbuffer(&[29, 28, 28, 28, 34, 28, 28, 0, 45]));
        assert!(!is_gbuffer(&[28, 28, 28, 28, 28, 34, 0, 0, 45]));
        assert!(!is_gbuffer(&[29, 28, 28, 28, 28, 28, 0, 0, 45]));
        assert!(!is_gbuffer(&[10, 42, 0, 0, 0, 0, 0, 0, 45]));
    }

    #[test]
    fn only_a_guide_with_memory_of_its_own_keeps_its_layout_over_a_title_undefined_entry() {
        let undefined = u32::MAX;
        assert!(keeps_guide_layout([1, undefined], 0, true, false, false));
        assert!(keeps_guide_layout([2, undefined], 0, true, false, false));
        assert!(!keeps_guide_layout([1, undefined], 1, true, false, false));
        assert!(!keeps_guide_layout([1, undefined], 0, false, false, false));
        assert!(!keeps_guide_layout([1, undefined], 0, true, true, false));
        assert!(!keeps_guide_layout([1, undefined], 0, true, false, true));
        assert!(!keeps_guide_layout(
            [undefined, undefined],
            0,
            true,
            false,
            false
        ));
        assert!(!keeps_guide_layout([undefined, 2], 0, true, false, false));
        assert!(!keeps_guide_layout([1, 2], 0, true, false, false));
    }

    #[test]
    fn a_gbuffer_guides_while_fresh_and_large_enough() {
        assert!(usable(100, 100, [1707, 960], [1707, 960]).is_ok());
        assert!(usable(100, 100 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_ok());
        assert!(usable(100, 101 + FRESH_FRAMES, [2560, 1440], [1707, 960]).is_err());
        assert!(usable(100, 100, [1280, 720], [1707, 960]).is_err());
    }

    #[test]
    fn a_pass_pairs_only_by_the_dispatchs_vectors_and_depth() {
        assert!(pairs((0x40, 0x80), (0x40, 0x80)));
        assert!(!pairs((0x40, 0x81), (0x40, 0x80)));
        assert!(!pairs((0x41, 0x80), (0x40, 0x80)));
        assert!(!pairs((0x41, 0x81), (0x40, 0x80)));
        assert!(!pairs((0, 0x80), (0, 0x80)));
    }

    #[test]
    fn a_placed_view_of_the_depth_target_pairs_as_own_either_way() {
        const D32_FLOAT: u32 = 40;
        const R32_FLOAT: u32 = 41;
        const TARGET: u32 = 0x1;
        const DEPTH: u32 = 0x2;
        let size = [64, 48];
        let memory = [(); 3]
            .map(|()| crate::resource::Memory::zeroed(1 << 16, 1 << 16).expect("title memory"));
        let [vectors_at, depth_at, other_at] =
            memory.each_ref().map(crate::resource::Memory::address);
        let vectors =
            crate::resource::texture_at_address_for_test(vectors_at, RG16_FLOAT, TARGET, size);
        let depth = crate::resource::texture_at_address_for_test(depth_at, D32_FLOAT, DEPTH, size);
        let another =
            crate::resource::texture_at_address_for_test(other_at, D32_FLOAT, DEPTH, size);
        let vectors_view =
            crate::resource::placed_view_for_test(vectors_at, RG16_FLOAT, size) as usize;
        let depth_view = crate::resource::placed_view_for_test(depth_at, R32_FLOAT, size) as usize;
        let smaller_view =
            crate::resource::placed_view_for_test(depth_at, R32_FLOAT, [32, 48]) as usize;
        let (vectors, depth, another) = (vectors as usize, depth as usize, another as usize);

        assert!(crate::resource::alias_of(depth_view as This).is_none());
        assert!(pairs((vectors, depth), (vectors, depth_view)));
        assert!(pairs((vectors, depth_view), (vectors, depth)));
        assert!(pairs((vectors, depth), (vectors_view, depth_view)));
        assert!(pairs((vectors_view, depth_view), (vectors, depth)));
        assert!(!pairs((vectors, another), (vectors, depth_view)));
        assert!(!pairs((vectors, depth), (vectors, smaller_view)));
        assert!(!pairs((depth, depth), (vectors, depth_view)));

        let render = [64, 48];
        let sighting = |frame, visited: (usize, usize)| Sighting {
            frame,
            size,
            own: pairs(visited, (vectors, depth_view)),
        };
        let scene = sighting(100, (vectors, depth));
        let mirror = sighting(100, (vectors, another));
        assert!(scene.own && !mirror.own);
        assert_eq!(pick(&[mirror, scene], 100, render), Ok(1));

        for title in [vectors, depth, another] {
            crate::resource::release_paging_test_texture(title as This);
        }
        memory.into_iter().for_each(std::mem::forget);
    }

    #[test]
    fn an_own_pass_beats_a_newer_or_larger_pass_that_is_not_own() {
        let render = [1707, 960];
        let location = |frame, size, owned| Sighting {
            frame,
            size,
            own: owned,
        };
        assert_eq!(
            pick(
                &[
                    location(100, [2560, 1440], false),
                    location(100, [1707, 960], true)
                ],
                100,
                render
            ),
            Ok(1)
        );
        assert_eq!(
            pick(
                &[
                    location(100, [3840, 2160], false),
                    location(100, [2560, 1440], true)
                ],
                100,
                render
            ),
            Ok(1)
        );
        assert_eq!(
            pick(
                &[
                    location(99, [2560, 1440], true),
                    location(100, [2560, 1440], false)
                ],
                100,
                render
            ),
            Ok(0)
        );
        assert_eq!(
            pick(
                &[
                    location(100, [2560, 1440], false),
                    location(99, [1707, 960], true),
                    location(100, [512, 512], false)
                ],
                100,
                render
            ),
            Ok(1)
        );
    }

    #[test]
    fn without_any_own_pass_the_freshest_largest_fitting_pass_is_taken() {
        let render = [1707, 960];
        let location = |frame, size, owned| Sighting {
            frame,
            size,
            own: owned,
        };
        let probe = location(100, [512, 512], false);
        let mirror = location(100, [1707, 960], false);
        let resolve = location(100, [2560, 1440], false);
        let latest = location(99, [3840, 2160], false);
        assert_eq!(pick(&[probe, mirror, resolve, latest], 100, render), Ok(2));
        assert_eq!(pick(&[probe, latest], 100, render), Ok(1));
        assert!(pick(&[probe], 100, render).is_err());
        assert!(pick(&[location(98, [2560, 1440], false)], 100, render).is_err());
        assert!(pick(&[resolve, location(98, [2560, 1440], true)], 100, render).is_err());
        assert!(pick(&[resolve, location(100, [1280, 720], true)], 100, render).is_err());
    }

    #[test]
    fn a_dispatch_takes_only_a_fresh_pass_of_its_own_vectors_and_depth() {
        let render = [1707, 960];
        let location = |frame, size, owned| Sighting {
            frame,
            size,
            own: owned,
        };
        let mirror = location(100, [2560, 1440], false);
        let scene = location(100, [2560, 1440], true);
        let probe = location(100, [512, 512], false);
        assert_eq!(pick(&[mirror, scene, probe], 100, render), Ok(1));
        assert!(pick(&[], 100, render).is_err());
        assert_eq!(
            pick(
                &[
                    location(99, [2560, 1440], true),
                    location(100, [1707, 960], true)
                ],
                100,
                render
            ),
            Ok(1)
        );
        assert_eq!(
            pick(
                &[
                    location(100, [2560, 1440], true),
                    location(100, [1707, 960], true)
                ],
                100,
                render
            ),
            Ok(1)
        );
        assert_eq!(
            pick(
                &[location(100 - FRESH_FRAMES, [1707, 960], true)],
                100,
                render
            ),
            Ok(0)
        );
        assert!(
            pick(
                &[location(99 - FRESH_FRAMES, [1707, 960], true)],
                100,
                render
            )
            .is_err()
        );
        assert!(pick(&[location(100, [1280, 720], true)], 100, render).is_err());
    }

    fn pass(frame: u64, size: [u32; 2], vectors: usize) -> Seen {
        Seen {
            slots: [vectors + 1, vectors + 2, vectors + 3],
            albedo_srgb: true,
            size,
            frame,
            vectors,
            depth: vectors + 4,
        }
    }

    #[test]
    fn smaller_passes_of_the_same_frame_never_evict_the_scenes_gbuffer() {
        let mut everything = Vec::new();
        keep(&mut everything, pass(100, [2560, 1440], 0x1000));
        for probe in 0..2 * KEPT {
            keep(
                &mut everything,
                pass(100, [512 + 64 * probe as u32, 512], 0x2000 + 0x10 * probe),
            );
        }
        assert_eq!(everything.len(), KEPT);
        assert!(
            everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x1000
                    && this_everything.size == [2560, 1440])
        );
        assert!(
            !everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x2000)
        );

        keep(&mut everything, pass(100, [64, 64], 0x4000));
        assert!(
            !everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x4000)
        );
        assert!(
            everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x1000)
        );

        keep(&mut everything, pass(100, [2560, 1440], 0x1000));
        assert_eq!(everything.len(), KEPT);
        assert_eq!(
            everything
                .iter()
                .filter(|this_everything| this_everything.vectors == 0x1000)
                .count(),
            1
        );
    }

    #[test]
    fn a_newer_frame_evicts_the_oldest_then_the_smallest_pass() {
        let mut everything = Vec::new();
        keep(&mut everything, pass(99, [2560, 1440], 0x1000));
        for probe in 1..KEPT {
            keep(
                &mut everything,
                pass(100, [512, 512], 0x2000 + 0x10 * probe),
            );
        }
        keep(&mut everything, pass(101, [256, 256], 0x3000));
        assert!(
            !everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x1000)
        );
        assert!(
            everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x3000)
        );

        let mut everything = Vec::new();
        for probe in 0..KEPT {
            keep(
                &mut everything,
                pass(100, [256 + 64 * probe as u32, 256], 0x2000 + 0x10 * probe),
            );
        }
        keep(&mut everything, pass(100, [2560, 1440], 0x1000));
        assert!(
            everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x1000)
        );
        assert!(
            !everything
                .iter()
                .any(|this_everything| this_everything.vectors == 0x2000)
        );
        assert_eq!(everything.len(), KEPT);
    }
}
