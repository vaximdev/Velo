//! Host objects made, counted by who asked: one line beside the frame line,
//! in every build.
//!
//! On Microsoft's runtime a committed buffer, a heap, a command allocator
//! or a command list made on its own is an allocation of the graphics
//! kernel's: mapped into the card's address space when made and taken out
//! when freed, each with paging work on the card, and NVIDIA's driver then
//! has every queue of the device wait on one fence at a later submission
//! (kernel traces of two runs: 230 allocations a second, 580
//! paging operations, each queue told to wait eight times a frame). Under
//! vkd3d-proton they are pieces of larger Vulkan allocations and cost
//! nothing there. So what a frame makes is said by its maker, to be kept
//! and used again instead.

use crate::descriptor::host::PAGING_BLOCKED_COLD_NULL;
use crate::descriptor::host::PAGING_BLOCKED_KEPT_PRESERVED;
use crate::heaps;
use crate::residency;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::panic::Location;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

type Site = (&'static str, &'static Location<'static>);

static MADE: Mutex<Option<HashMap<Site, (u64, u64)>>> = Mutex::new(None);

/// One host object of kind `what`, `bytes` long, was made for the caller of
/// the function this is called in (which is `#[track_caller]`).
#[track_caller]
pub(crate) fn at(contents: &'static str, raw_bytes: u64) {
    let site = (contents, Location::caller());
    let mut created = MADE.lock().unwrap_or_else(|error| error.into_inner());
    let record = created
        .get_or_insert_with(HashMap::new)
        .entry(site)
        .or_default();
    record.0 += 1;
    record.1 += raw_bytes;
}

/// Says what was made since the last line, per frame, most made first.
pub(crate) fn log(frames: f64) {
    let made = MADE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .unwrap_or_default();
    let mut sites: Vec<(Site, (u64, u64))> = made.into_iter().collect();
    sites.sort_by_key(|&(_, (item, _))| Reverse(item));
    let all: u64 = sites.iter().map(|site| site.1.0).sum();
    let bytes: u64 = sites.iter().map(|site| site.1.1).sum();
    let short = |location: &Location| {
        let file = location
            .file()
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("?")
            .to_owned();
        format!("{file}:{}", location.line())
    };
    let said: Vec<String> = sites
        .iter()
        .take(16)
        .map(|((subject, location), (n, second))| {
            format!(
                "{subject} at {} {:.2} ({:.0} KiB each)",
                short(location),
                *n as f64 / frames,
                *second as f64 / (*n).max(1) as f64 / 1024.0
            )
        })
        .collect();
    let [placed, given, lost, heaps, released] = heaps::counts();
    let [paged, refused, views_waited, queue_waits] = residency::async_counts();
    let kept_while_paging = PAGING_BLOCKED_KEPT_PRESERVED.load(Ordering::Relaxed);
    let null_while_paging = PAGING_BLOCKED_COLD_NULL.load(Ordering::Relaxed);
    tracing::debug!(
        "host objects made a frame: {:.1} ({:.2} MB) at {} places: {}; buffers placed in heaps of ours since the start: \
         {placed} ({given} given back, {lost} whose piece is lost), in {heaps} heaps ({released} released since the start); \
         textures made resident by the paging queue: {paged} ({refused} refused, {views_waited} views waited, \
         {queue_waits} queue waits; {kept_while_paging} slots kept their resident view while paging, \
         {null_while_paging} read null while paging)",
        all as f64 / frames,
        bytes as f64 / frames / 1e6,
        sites.len(),
        said.join(", ")
    );
}
