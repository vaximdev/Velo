//! Where the card's time goes: as zones in the profiler (builds that are
//! its client, `velo_tracy::ON`), and in any build with
//! `VELO_CARD_TIMES` set as sums by what ran, printed with the frame
//! line ([`report`]). Nothing otherwise.
//!
//! A host list recorded while a profiler is connected, or with the sums
//! on, takes a timestamp
//! of the card's clock at its start ([`START`]) and wherever the work
//! recorded into it becomes another kind ([`mark`]): draws into another set of targets, dispatches of
//! another program, work of the layer's own, the title's next render
//! phase ([`title_records`]). Each of these places ends the host's render
//! pass anyway, or follows a call that did. The list's close takes the last
//! one and copies them all into a buffer of the list's that stays mapped.
//!
//! Nothing waits for them. When the list's flight lands
//! ([`landed`], the thread that lands flights) the values are there, and
//! each stretch between two of them goes to the profiler as a zone on the
//! row of the host queue that ran the list, inside a zone for the title's
//! phase where one was named.
//!
//! What a zone's length is: the time between two timestamps on one queue.
//! The card runs both queues at once, so a zone holds whatever the other
//! queue's work took from it.
//! A list holds at most [`limit`] marks; what it records past them is in
//! the last zone.
//!
//! The layer's own lists, those no title list is recorded into, take
//! timestamps the same way ([`layer`]): each is one kind of work under a
//! name of its own, its first timestamp at its start, the last at its
//! close ([`layer_close`]). They are the sends ahead of a submission's
//! lists on the graphics queue (uploads into texture objects, the texture
//! events' uploads, readback objects' bytes,
//! card copies brought up to date, copies between card copies), and among
//! its lists on its queue the title's waits recorded again, the state
//! preludes, the copies back behind the lists, the compare of card copies,
//! and the present's copy. Their marks are kept on the thread that
//! prepares the submission ([`LAYERS`]) and go with its flight
//! ([`layers_sent`]), whose landing lands them in the order the queues ran
//! them ([`layers_landed`]). The time between two lists' zones on a queue
//! is the card idle, or lists that take no timestamps: the copy queue's
//! (below), those of the layer's that are no flight's (the relay's fetch of card
//! copies' pieces, frame generation's), and every list of a submission
//! that was waited for at once, which lands nothing.
//!
//! The copy queue's lists take none. Its timestamps are a query heap of
//! their own kind, and under vkd3d-proton the copy queue is the card's
//! transfer-only queue family where it has one (`device.c`,
//! `VKD3D_QUEUE_FAMILY_TRANSFER`), while the runtime resets and reads a
//! timestamp heap with `vkCmdResetQueryPool` and
//! `vkCmdCopyQueryPoolResults` in the list's own command buffer
//! (`command.c`, `d3d12_command_list_EndQuery`, `_ResolveQueryData`),
//! commands Vulkan allows on graphics and compute queues only. With them
//! on the copy queue's lists the card stopped at the third frame on the
//! NVIDIA driver. What the copy queue costs the host queues is in the time
//! their submissions stand behind a wait for it ([`behind`]).
//!
//! The sums (`VELO_CARD_TIMES`, [`times`]): each stretch between two
//! timestamps is added to its mark's name when the list lands, by queue, and
//! the frame line is followed by the heaviest forty. Dispatches go under
//! their program, and with the sums on so do draws, under their pipeline's
//! programs (not their set of targets, the profiler's coarser zones): a
//! timestamp wherever the draws change pipeline. Under vkd3d-proton that
//! does not end its render pass: a timestamp whose index the list has not
//! used yet is written inside the open pass, its reset moved to the list's
//! start (`d3d12_command_list_EndQuery`). A stretch runs to the
//! next mark, so it holds what the title recorded after the work it is
//! named for (clears, copies, barriers) and the layer's own work there.
//! The layer's upscaler is the exception: a mark behind it
//! ([`AFTER_UPSCALER`]) ends its stretch where its work ends.
//! Marks a full list could not take are counted ([`FULL`]): their work is
//! in the stretch of the list's last mark. With the sums on, the time
//! between the end of one list and the start of the next on a queue goes
//! there too ([`BETWEEN`], [`between`]): what no timestamp accounts for.
//! It is told apart by how the next list came to the queue ([`sending`]):
//! between two lists of one submission, which the queue had together;
//! before a submission's first list, the part before the submission was
//! sent, where the queue had nothing to run, and the part after, where it
//! had the list and did not begin it, by the waits the queue was told to
//! make ahead of the submission ([`behind`]: for the copy queue's fence,
//! the other queue's, the relay's fetch), with how long the submission
//! had been sent when the list ahead of it ended: one sent long before
//! did not stand for work that was sent just ahead of it. What else stands where the queue
//! had the list: lists that take no timestamps, the host's own step from
//! one list to the next, and the read-back of the list before, which is
//! behind its last timestamp. That last is measured: one
//! close in [`PROBE_EVERY`] reads its timestamps back twice with a
//! timestamp between, and the report scales what the first took.

use crate::descriptor::stage::ways;
use crate::framewaits;
use crate::host;
use crate::host::Host;
use crate::host::HostList;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::pipeline::host::HostPipeline;
use crate::queues::GRAPHICS;
use crate::tablefill;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use velo_tracy::CardRow;
use velo_tracy::ON;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_QUERY_HEAP_DESC,
    D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12GraphicsCommandList, ID3D12QueryHeap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// The mark at the start of a list ([`own`]): what the title records before
/// its first draw or dispatch there (clears, copies, barriers).
pub(crate) const START: &str = "list start, before a draw or dispatch";

/// The mark behind the layer's answer to the title's upscaler dispatch
/// ([`own`]; `crate::dlss`, `crate::fsr`): what the title records from
/// there to its next draw or dispatch (copies, clears, barriers), which
/// the stretches of the upscaler and of the layer's work with it would
/// hold otherwise.
pub(crate) const AFTER_UPSCALER: &str = "the title's work behind its upscaler dispatch";

/// Cached `VELO_CARD_TIMES` state: `0` = uninitialized, `1` = off, `2` = on.
static TIMES_STATE: AtomicU8 = AtomicU8::new(0);

#[cold]
#[inline(never)]
fn init_times() -> bool {
    let enabled = env::var("VELO_CARD_TIMES").is_ok_and(|value| !value.is_empty() && value != "0");
    TIMES_STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
    enabled
}

/// Whether the card's time is summed by what ran (`VELO_CARD_TIMES`
/// set and not 0). Inlined as a single `Relaxed` byte load so disabled-stats
/// callers (`tablefill::add`, `descriptor::stage::ways::add`) avoid 700M+
/// out-of-line `OnceLock` calls per minute.
#[inline(always)]
pub(crate) fn times() -> bool {
    match TIMES_STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => init_times(),
    }
}

/// Whether lists take timestamps at all in this run.
#[inline(always)]
fn on() -> bool {
    ON || times()
}

/// Whether a draw is marked by its pipeline and not by its targets.
#[inline(always)]
pub(crate) fn draws_by_pipeline() -> bool {
    times()
}

/// Marks a list keeps: one timestamp each and one at the close. By
/// pipeline a list marks far more often than for the profiler's zones.
fn limit() -> usize {
    if times() { 4095 } else { 255 }
}

/// Marks not taken since the last report because their list was full.
static FULL: AtomicU64 = AtomicU64::new(0);

/// Frames presented since the last report: what the sums are divided by.
/// (The frame line's own count is of its last second only, and the line
/// and the report come every five.)
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// At each frame presented.
#[inline(always)]
pub(crate) fn frame() {
    if times() {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }
}

thread_local! {
    /// What the title is recording on this thread ([`title_records`]).
    static SCOPE: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// Says what the title records on this thread from here on (`None`:
/// nothing named), and what was said before: the name of a zone around
/// the work recorded meanwhile. For a hook around a stretch of the
/// title's recording, which puts back what it got.
pub fn title_records(contents: Option<&'static str>) -> Option<&'static str> {
    SCOPE.replace(contents)
}

/// The timestamps of a list and where they are read.
struct Stamps {
    heap: ID3D12QueryHeap,
    /// Room for the heap's timestamps twice: a close reads them back into
    /// the first half, and a close that measures the read-back
    /// ([`PROBE_EVERY`]) into the second half first.
    back: ID3D12Resource,
    /// `back`, mapped for as long as it lives.
    at: *const u64,
    /// The heap's timestamps: the bytes of half of `back`, over 8.
    count: u32,
}

/// A place in a list where its work became another kind.
struct Mark {
    scope: Option<&'static str>,
    name: Cow<'static, str>,
}

#[derive(Default)]
struct Marks {
    stamps: Option<Stamps>,
    /// Mark `i` is at timestamp `i`.
    marks: Vec<Mark>,
    /// Whether this recording takes timestamps: a profiler was connected
    /// at its first mark.
    on: bool,
    /// Timestamps the close copied out (0: none): one for each mark and
    /// the close's.
    closed: usize,
    /// The close measured its read-back ([`PROBE_EVERY`]): one more
    /// timestamp is behind those, taken after a read-back.
    probed: bool,
}

// SAFETY: the pointer is into a mapped buffer the struct owns.
unsafe impl Send for Marks {}

/// A host list's marks.
#[derive(Default)]
pub(crate) struct OnList {
    /// What the last mark was for (0: none since the reset).
    key: AtomicU64,
    marks: Mutex<Marks>,
}

impl OnList {
    fn marks(&self) -> MutexGuard<'_, Marks> {
        self.marks.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// For a list taken into use again.
    pub(crate) fn reset(&self) {
        if !on() {
            return;
        }
        self.key.store(0, Ordering::Relaxed);
        let mut marks_result = self.marks();
        marks_result.marks.clear();
        (marks_result.on, marks_result.closed, marks_result.probed) = (false, 0, false);
    }
}

/// A heap of `count` timestamps for a list and its read-back buffer: one
/// for each mark the list may take, the close's, and the one a close that
/// measures its read-back takes.
fn stamps(total: u32) -> Option<Stamps> {
    let device = &host::host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(total) * 8 * 2,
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
    let mut location = ptr::null_mut();
    // SAFETY: plain object creation; a read-back buffer may stay mapped.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: total,
                    NodeMask: 0,
                },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(
                &readback,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )
            .ok()?;
        back.as_ref()?.Map(0, None, Some(&mut location)).ok()?;
    }
    hostmem::committed(Pool::Diagnostics, &readback, back.as_ref()?);
    Some(Stamps {
        heap: heap?,
        back: back?,
        at: location.cast(),
        count: total,
    })
}

/// Before work of kind `what` (not 0) is recorded into `list`: a mark
/// named by `name` if the last one was for another kind or under another
/// phase of the title's.
#[inline(always)]
pub(crate) fn mark(host_list: &HostList, subject: u64, name: impl FnOnce() -> Cow<'static, str>) {
    if !on() {
        return;
    }
    let scope = SCOPE.get();
    let lookup_key =
        (subject ^ scope.map_or(0, |this_scope| (this_scope.as_ptr() as u64).rotate_left(32))) | 1;
    if host_list.zones.key.load(Ordering::Relaxed) != lookup_key {
        marked(&host_list.list, &host_list.zones, lookup_key, scope, name());
    }
}

/// [`mark`] for work of the layer's own, by its name.
#[inline(always)]
pub(crate) fn own(host_list: &HostList, name: &'static str) {
    mark(host_list, name.as_ptr() as u64, || Cow::Borrowed(name));
}

/// A mark of `zones`, the marks of `list`, open.
fn marked(
    list: &ID3D12GraphicsCommandList,
    zones: &OnList,
    lookup_key: u64,
    scope: Option<&'static str>,
    name: Cow<'static, str>,
) {
    zones.key.store(lookup_key, Ordering::Relaxed);
    let mut marks_result = zones.marks();
    if marks_result.marks.is_empty() {
        marks_result.on = times() || velo_tracy::connected();
        if marks_result.on && marks_result.stamps.is_none() {
            marks_result.stamps = stamps(limit() as u32 + 2);
            marks_result.on = marks_result.stamps.is_some();
        }
    }
    if !marks_result.on {
        return;
    }
    if marks_result.marks.len() == limit() {
        FULL.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let location = marks_result.marks.len() as u32;
    if let Some(stamps) = &marks_result.stamps {
        // SAFETY: an open list and its own heap.
        unsafe { list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, location) };
    }
    marks_result.marks.push(Mark { scope, name });
}

/// At the close of `list`, behind everything recorded into it: the last
/// timestamp, and all of them into the list's buffer.
pub(crate) fn close(host_list: &HostList) {
    if !on() {
        return;
    }
    close_on(&host_list.list, &host_list.zones);
}

/// [`close`] of `list`, whose marks are `zones`.
fn close_on(list: &ID3D12GraphicsCommandList, zones: &OnList) {
    let mut marks_result = zones.marks();
    let total = marks_result.marks.len() as u32;
    if !marks_result.on || total == 0 {
        return;
    }
    let Some(stamps) = &marks_result.stamps else {
        return;
    };
    // One close in so many measures what the read-back takes: the same
    // read-back first, into the buffer's second half, and a timestamp
    // behind it. The read-back that counts then takes that timestamp too.
    let probed = times() && PROBES.fetch_add(1, Ordering::Relaxed) % PROBE_EVERY == 0;
    // SAFETY: an open list, its own heap and read-back buffer.
    unsafe {
        list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, total);
        if probed {
            let half = u64::from(stamps.count) * 8;
            list.ResolveQueryData(
                &stamps.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                total + 1,
                &stamps.back,
                half,
            );
            list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, total + 1);
        }
        list.ResolveQueryData(
            &stamps.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            0,
            total + 1 + u32::from(probed),
            &stamps.back,
            0,
        );
    }
    (marks_result.closed, marks_result.probed) = (total as usize + 1, probed);
}

/// A list's read-back of its timestamps is on the card behind its last
/// timestamp, in the time before the next list ([`between`]). One close in
/// this many measures it, on lists as they come.
const PROBE_EVERY: u64 = 8;

/// The closes since the start, for [`PROBE_EVERY`].
static PROBES: AtomicU64 = AtomicU64::new(0);

/// What the measured read-backs took since the last report, per host queue.
static READ_BACKS: [Mutex<Sum>; 2] = [const {
    Mutex::new(Sum {
        stretches: 0,
        ticks: 0,
        longest: 0,
    })
}; 2];

/// A list of the layer's own ([`layer`]), one recording of it: its one
/// mark, the host queue that runs it, and where among its submission's
/// lists it runs.
pub(crate) struct Layer {
    /// The list, for [`layer_close`] to find it by.
    list: usize,
    zones: OnList,
    queue: usize,
    /// Sent to the graphics queue at once, ahead of its submission's
    /// lists; else among them, on the submission's queue.
    ahead: bool,
    /// Among them: before the submission's title list of this place in
    /// the order they run (their number: behind all of them). Set by
    /// [`layers_before`].
    at: Option<usize>,
    /// Sent ahead: how it was sent, a submission of its own. Among the
    /// submission's lists, it is sent as they are.
    sent: Sending,
}

thread_local! {
    /// The layer's own lists recorded on this thread for the submission
    /// it prepares, in the order they were closed ([`layers_sent`] takes
    /// them).
    static LAYERS: RefCell<Vec<Layer>> = const { RefCell::new(Vec::new()) };
}

/// Layers whose runs were read, or will not be: their timestamps are
/// used again by the next [`layer`].
static SPARE: Mutex<Vec<Layer>> = Mutex::new(Vec::new());
const MAX_SPARE_LAYERS: usize = 64;

fn extend_capped<T>(pool: &mut Vec<T>, mut items: Vec<T>, limit: usize) -> Vec<T> {
    let space_left = limit.saturating_sub(pool.len());
    let take = space_left.min(items.len());
    pool.extend(items.drain(..take));
    items
}

fn return_spare_layer(layer: Layer) {
    let overflow = {
        let mut spare = SPARE.lock().unwrap_or_else(|error| error.into_inner());
        if spare.len() < MAX_SPARE_LAYERS {
            spare.push(layer);
            None
        } else {
            Some(layer)
        }
    };
    drop(overflow);
}

fn return_spare_layers(layers: Vec<Layer>) {
    if layers.is_empty() {
        return;
    }
    let overflow = {
        let mut spare = SPARE.lock().unwrap_or_else(|error| error.into_inner());
        extend_capped(&mut spare, layers, MAX_SPARE_LAYERS)
    };
    drop(overflow);
}

/// At the start of `list`, a list of the layer's own, open and recorded
/// while a submission is prepared on this thread (or, the present's copy,
/// right before it): its first timestamp, under `name`. `ahead`: the list
/// goes to the graphics queue at once, ahead of the submission's lists;
/// else it runs among them. [`layer_close`] takes its last.
pub(crate) fn layer(list: &ID3D12GraphicsCommandList, ahead: bool, name: &'static str) {
    if !on() || !(times() || velo_tracy::connected()) {
        return;
    }
    let spare = SPARE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .pop();
    let mut layer = match spare {
        Some(layer) => layer,
        None => {
            // One mark, the close's, and a measured read-back's.
            let Some(stamps) = stamps(3) else {
                return;
            };
            let zones = OnList::default();
            zones.marks().stamps = Some(stamps);
            Layer {
                list: 0,
                zones,
                queue: 0,
                ahead: false,
                at: None,
                sent: Sending::default(),
            }
        }
    };
    layer.zones.reset();
    (layer.list, layer.queue, layer.ahead, layer.at) =
        (list.as_raw() as usize, GRAPHICS, ahead, None);
    layer.sent = Sending::default();
    marked(
        list,
        &layer.zones,
        name.as_ptr() as u64 | 1,
        None,
        Cow::Borrowed(name),
    );
    LAYERS.with(|l| l.borrow_mut().push(layer));
}

/// Before `list`, a list of the layer's own that [`layer`] began, is
/// closed: [`close`] for it.
pub(crate) fn layer_close(list: &ID3D12GraphicsCommandList) {
    if !on() {
        return;
    }
    let location = list.as_raw() as usize;
    LAYERS.with(|layers| {
        if let Some(layer) =
            layers.borrow_mut().iter_mut().rev().find(|this_layer| {
                this_layer.list == location && this_layer.zones.marks().closed == 0
            })
        {
            close_on(list, &layer.zones);
            // (A send ahead goes to its queue right after its close.)
            if layer.ahead
                && times()
                && let Some(host) = host::host()
            {
                layer.sent = Sending::now(host, GRAPHICS);
            }
        }
    });
}

pub(crate) fn layer_unsent(list: &ID3D12GraphicsCommandList) {
    if !on() {
        return;
    }
    let location = list.as_raw() as usize;
    let unsent = LAYERS.with(|layers| {
        let mut layers = layers.borrow_mut();
        let located = layers
            .iter()
            .rposition(|this_layer| this_layer.list == location);
        located.map(|this_located| layers.remove(this_located))
    });
    if let Some(layer) = unsent {
        return_spare_layer(layer);
    }
}

/// A wait a host queue was told to make before it runs what is sent to it
/// from then on ([`behind`]): for the copy queue's fence.
pub(crate) const WAIT_COPY: u8 = 1;
/// For the other host queue's fence.
pub(crate) const WAIT_OTHER: u8 = 2;
/// The compute queue's, for the relay's fetch of card copies.
pub(crate) const WAIT_FETCH: u8 = 4;

/// The waits (`WAIT_`) put on each host queue since a submission's first
/// lists were last sent to it.
static WAITS: [AtomicU8; 2] = [const { AtomicU8::new(0) }; 2];

/// Host queue `queue` was told to make the wait `what` (a `WAIT_`): the
/// next submission sent to it stands behind it. With the sums on only.
pub(crate) fn behind(queue: usize, subject: u8) {
    if times() {
        WAITS[queue].fetch_or(subject, Ordering::Relaxed);
    }
}

/// What a submission stood behind, for the report: the waits `behind`
/// (`WAIT_` bits) put on its queue ahead of it.
fn behind_name(behind: u8) -> &'static str {
    match behind {
        0 => "no wait put on the queue",
        WAIT_COPY => "behind a wait for the copy queue",
        WAIT_OTHER => "behind a wait for the other queue",
        WAIT_FETCH => "behind a wait for the relay's fetch",
        _ => "behind waits of several kinds",
    }
}

/// How lists came to their queue: the submission they were sent as, by a
/// number of its own (0: none taken); what the queue's clock read before
/// the call that sent its first lists (0: not read); and the waits put on
/// the queue ahead of them (`WAIT_` bits).
#[derive(Clone, Copy, Default)]
pub(crate) struct Sending {
    submission: u64,
    clock: u64,
    behind: u8,
}

impl Sending {
    /// A submission about to go to host queue `queue`.
    fn now(host: &Host, queue: usize) -> Self {
        static SUBMISSIONS: AtomicU64 = AtomicU64::new(0);
        Sending {
            submission: SUBMISSIONS.fetch_add(1, Ordering::Relaxed) + 1,
            clock: host
                .queue_clock(queue)
                .map_or(0, |(current_time, _)| current_time),
            behind: WAITS[queue].swap(0, Ordering::Relaxed),
        }
    }
}

thread_local! {
    /// How the submission this thread prepares was sent, from its first
    /// lists' send on.
    static SENT: Cell<Sending> = const { Cell::new(Sending { submission: 0, clock: 0, behind: 0 }) };
}

/// Before lists of the submission this thread prepares go to host queue
/// `queue`: noted at the first of them, for the time between lists
/// ([`between`]). With the sums on only.
pub(crate) fn sending(host: &Host, queue: usize) {
    if !times() {
        return;
    }
    if SENT.get().submission == 0 {
        SENT.set(Sending::now(host, queue));
    } else {
        // A wait put between a submission's sends holds lists inside it,
        // not the next submission.
        WAITS[queue].store(0, Ordering::Relaxed);
    }
}

/// What [`sending`] noted for the submission this thread prepared, for its
/// flight, which lands its lists with it ([`landed`]).
pub(crate) fn sent_at() -> Sending {
    SENT.take()
}

/// In a submission's preparing on host queue `queue`, once the lists of
/// the layer's own that run before its title list of place `run` (in the
/// order they run) are recorded: those not placed yet are placed there.
pub(crate) fn layers_before(run: usize, queue: usize) {
    if !on() {
        return;
    }
    LAYERS.with(|layers| {
        for layer in layers
            .borrow_mut()
            .iter_mut()
            .filter(|this_layer| !this_layer.ahead && this_layer.at.is_none())
        {
            (layer.at, layer.queue) = (Some(run), queue);
        }
    });
}

/// At the end of a submission's preparing on host queue `queue`, with
/// `runs` title lists: the lists of the layer's own it recorded, those not
/// placed yet behind every title list, in the order the queues run them
/// (the sends ahead first). For its flight, which lands them
/// ([`layers_landed`]).
#[inline(never)]
pub(crate) fn layers_sent(runs: usize, queue: usize) -> Vec<Layer> {
    if !on() {
        return Vec::new();
    }
    layers_before(runs, queue);
    let mut layers = LAYERS.with(|l| mem::take(&mut *l.borrow_mut()));
    layers.sort_by_key(|layer| (layer.at.unwrap_or(0), !layer.ahead));
    layers
}

/// At the end of a submission waited for at once, once it has run: the
/// lists of the layer's own it recorded are not read, as its title lists
/// are not.
pub(crate) fn layers_unread() {
    if !on() {
        return;
    }
    SENT.take();
    let layers = LAYERS.with(|l| mem::take(&mut *l.borrow_mut()));
    return_spare_layers(layers);
}

/// As a flight lands, before its title list of place `run` in the order
/// they ran (`usize::MAX`: behind the last): its lists of the layer's own
/// that ran before it ([`layers_sent`]), each as [`landed`] lands a list.
/// `sent`: the flight's [`sent_at`].
pub(crate) fn layers_landed(layers: &mut Vec<Layer>, run: usize, dispatched: Sending) {
    if layers.is_empty() {
        return;
    }
    let count_result = layers
        .iter()
        .take_while(|this_layer| this_layer.at.unwrap_or(0) <= run)
        .count();
    let finished: Vec<Layer> = layers.drain(..count_result).collect();
    for layer in &finished {
        landed_on(
            layer.queue,
            &layer.zones,
            if layer.ahead { layer.sent } else { dispatched },
        );
    }
    return_spare_layers(finished);
}

/// A host queue's row in the profiler, and when the profiler was last told
/// what the queue's clock reads.
struct Row {
    row: CardRow,
    synced: Mutex<Instant>,
}

/// Host queue `queue`'s row, made at its first use; the profiler is told
/// the clock's reading again every second.
fn row(queue: usize) -> Option<&'static CardRow> {
    static ROWS: [OnceLock<Option<Row>>; 2] = [const { OnceLock::new() }; 2];
    let host = host::host()?;
    let table_row = ROWS[queue]
        .get_or_init(|| {
            let created = host.queue_clock(queue).and_then(|(current_time, hz)| {
                let name = ["card: graphics queue", "card: compute queue"][queue];
                CardRow::new(name, current_time as i64, (1e9 / hz.max(1) as f64) as f32)
            });
            if created.is_none() {
                tracing::warn!(
                    queue,
                    "card time zones: none for this queue; its clock could not be read against ours"
                );
            }
            created.map(|table_row| Row {
                row: table_row,
                synced: Mutex::new(Instant::now()),
            })
        })
        .as_ref()?;
    let mut synced = table_row
        .synced
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if synced.elapsed().as_secs() >= 1
        && let Some((current_time, _)) = host.queue_clock(queue)
    {
        table_row.row.sync(current_time as i64);
        *synced = Instant::now();
    }
    Some(&table_row.row)
}

/// After the card ran `list` on host queue `queue`, lists in the order it
/// ran them: the list's zones, to the profiler. `sent`: how the list's
/// submission was sent ([`sent_at`]).
pub(crate) fn landed(queue: usize, host_list: &HostList, dispatched: Sending) {
    if !on() {
        return;
    }
    landed_on(queue, &host_list.zones, dispatched);
}

/// [`landed`] for a list whose marks are `zones`.
fn landed_on(queue: usize, zones: &OnList, dispatched: Sending) {
    let marks_result = zones.marks();
    let Some(stamps) = marks_result
        .stamps
        .as_ref()
        .filter(|_| marks_result.closed == marks_result.marks.len() + 1)
    else {
        return;
    };
    // SAFETY: the mapped buffer the list's run copied `closed` timestamps
    // into; the run is over.
    let from_raw_parts_result = unsafe {
        slice::from_raw_parts(
            stamps.at,
            marks_result.closed + usize::from(marks_result.probed),
        )
    };
    if times() {
        sum(queue, &marks_result.marks, from_raw_parts_result);
        // The list's end: its close, or behind the read-back a close that
        // measured it took first, so that the time to the next list holds
        // one read-back as any list's does.
        let mut finish = from_raw_parts_result[marks_result.closed - 1];
        if marks_result.probed {
            READ_BACKS[queue]
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .add(from_raw_parts_result[marks_result.closed].saturating_sub(finish));
            finish = finish.max(from_raw_parts_result[marks_result.closed]);
        }
        SPANS[queue]
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .spans
            .push(Span {
                start: from_raw_parts_result[0],
                end: finish,
                sent: dispatched,
                last: marks_result.marks[marks_result.marks.len() - 1]
                    .name
                    .clone(),
            });
    }
    if !ON || !velo_tracy::connected() {
        return;
    }
    let Some(table_row) = row(queue) else {
        return;
    };
    let same = |contents: Option<&str>, this_text: Option<&str>| {
        contents.map(str::as_ptr) == this_text.map(str::as_ptr)
    };
    let mut i = 0;
    while i < marks_result.marks.len() {
        let scope = marks_result.marks[i].scope;
        let finish = (i + 1..marks_result.marks.len())
            .find(|&index| !same(marks_result.marks[index].scope, scope))
            .unwrap_or(marks_result.marks.len());
        if let Some(scope) = scope {
            table_row.begin(scope, from_raw_parts_result[i] as i64);
        }
        for index in i..finish {
            table_row.begin(
                &marks_result.marks[index].name,
                from_raw_parts_result[index] as i64,
            );
            table_row.end(from_raw_parts_result[index + 1] as i64);
        }
        if scope.is_some() {
            table_row.end(from_raw_parts_result[finish] as i64);
        }
        i = finish;
    }
}

/// What the card's time by what ran holds of one kind of work on one queue
/// since the last report: its stretches, their ticks, the longest one's.
#[derive(Default, Clone, Copy)]
struct Sum {
    stretches: u64,
    ticks: u64,
    longest: u64,
}

/// [`Sum`]s by mark name, per host queue.
static SUMS: [Mutex<Option<HashMap<String, Sum>>>; 2] = [const { Mutex::new(None) }; 2];

/// Adds a landed list's stretches to the sums of `queue`.
fn sum(queue: usize, marks: &[Mark], t: &[u64]) {
    let mut sums = SUMS[queue]
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let sums = sums.get_or_insert_with(Default::default);
    for (index, mark) in marks.iter().enumerate() {
        let ticks = t[index + 1].saturating_sub(t[index]);
        let s = match sums.get_mut(mark.name.as_ref()) {
            Some(this_sum) => this_sum,
            None => sums.entry(mark.name.as_ref().to_owned()).or_default(),
        };
        s.stretches += 1;
        s.ticks += ticks;
        s.longest = s.longest.max(ticks);
    }
}

/// The name of the time on a queue between its lists ([`between`]).
const BETWEEN: &str = "between lists";

/// A list landed on a host queue: its first and last timestamp, how it was
/// sent, and the name of its last mark.
struct Span {
    start: u64,
    end: u64,
    sent: Sending,
    last: Cow<'static, str>,
}

/// A host queue's lists landed since the last report, and of those before
/// the one that reached furthest: its last timestamp, its last mark and
/// its submission.
struct Spans {
    spans: Vec<Span>,
    reach: u64,
    last: Cow<'static, str>,
    submission: u64,
}

/// [`Spans`] per host queue.
static SPANS: [Mutex<Spans>; 2] = [const {
    Mutex::new(Spans {
        spans: Vec::new(),
        reach: 0,
        last: Cow::Borrowed(""),
        submission: 0,
    })
}; 2];

/// The time on a host queue that no landed list's timestamps cover
/// ([`between`]).
#[derive(Default)]
struct Gaps {
    all: Sum,
    /// Between two lists of one submission.
    inside: Sum,
    /// Before a submission's first list, until the submission was sent:
    /// the queue had nothing to run.
    unsent: Sum,
    /// Before a submission's first list, from when it was sent; and by the
    /// waits put on the queue ahead of the submission (`WAIT_` bits).
    sent: Sum,
    sent_behind: [Sum; 8],
    /// Of `sent_behind`, the stretches before a submission sent less than
    /// [`SENT_LATE_MS`] before the list ahead of it ended, or after: what
    /// the queue was told to wait for may still have been running.
    sent_late: [Sum; 8],
    /// By the same waits: how long a submission had been sent when the
    /// list ahead of it ended, of those sent before that.
    sent_lead: [Sum; 8],
    /// Before a submission's first list, when it was sent not read.
    unknown: Sum,
    /// `inside` and `sent`, by the last kind of work before the stretch.
    after: HashMap<String, Sum>,
}

impl Sum {
    fn add(&mut self, ticks: u64) {
        if ticks > 0 {
            self.stretches += 1;
            self.ticks += ticks;
            self.longest = self.longest.max(ticks);
        }
    }
}

/// A submission sent less than this before the list ahead of it ended is
/// counted apart ([`Gaps`]): the copies and the other queue's work it was
/// put behind are sent just ahead of it, and take about this long or less.
const SENT_LATE_MS: u64 = 1;

/// The time on host queue `queue` since the last report that no landed
/// list's timestamps cover: each stretch from the end of one list to the
/// start of the next, in the order of their timestamps, by how the next
/// came to the queue ([`Gaps`]). The clock at a send is read on the
/// sending thread before the call that sends, so what the host's own
/// queueing of the call takes counts as time the queue had the list.
/// `late`: [`SENT_LATE_MS`] in the queue's ticks.
fn between(queue: usize, late: u64) -> Gaps {
    let mut spans = SPANS[queue]
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let mut landed = mem::take(&mut spans.spans);
    landed.sort_unstable_by_key(|this_landed| this_landed.start);
    let mut gaps = Gaps::default();
    for item in landed {
        if spans.reach != 0 && item.start > spans.reach {
            let gap = item.start - spans.reach;
            gaps.all.add(gap);
            let had = if item.sent.submission != 0 && item.sent.submission == spans.submission {
                gaps.inside.add(gap);
                gap
            } else if item.sent.clock == 0 {
                gaps.unknown.add(gap);
                0
            } else {
                let cut = item.sent.clock.clamp(spans.reach, item.start);
                gaps.unsent.add(cut - spans.reach);
                gaps.sent.add(item.start - cut);
                let behind = usize::from(item.sent.behind & 7);
                gaps.sent_behind[behind].add(item.start - cut);
                let lead = spans.reach.saturating_sub(item.sent.clock);
                gaps.sent_lead[behind].add(lead);
                if lead < late {
                    gaps.sent_late[behind].add(item.start - cut);
                }
                item.start - cut
            };
            if had > 0 {
                match gaps.after.get_mut(spans.last.as_ref()) {
                    Some(running_sum) => running_sum.add(had),
                    None => gaps
                        .after
                        .entry(spans.last.as_ref().to_owned())
                        .or_default()
                        .add(had),
                }
            }
        }
        if item.end >= spans.reach {
            (spans.reach, spans.last, spans.submission) =
                (item.end, item.last, item.sent.submission);
        }
    }
    gaps
}

/// With `VELO_CARD_TIMES`, behind the frame line: the card's time since
/// the last report by what ran, over the frames presented since. Per queue the sum of all
/// stretches a frame and the marks full lists did not take; then the
/// heaviest forty kinds of both queues with their milliseconds a frame,
/// stretches a frame and longest stretch, the time between lists
/// ([`between`]) among them but not in the queue's sum (all of it, its
/// parts, what the lists' read-backs took by those measured, and on the
/// graphics queue the three heaviest kinds of work that the time a list
/// was the queue's and not begun followed); then the draws
/// summed over all pipelines by the program of their last stage, the
/// heaviest thirty.
#[cold]
#[inline(never)]
pub(crate) fn report() {
    if !times() {
        return;
    }
    let frames = FRAMES.swap(0, Ordering::Relaxed).max(1) as f64;
    let mut all: Vec<(f64, f64, f64, String)> = Vec::new();
    let mut queues = [(0.0, 0); 2];
    // The draws again by the program of their last stage: one pixel
    // program is in many pipelines, each too light for the forty.
    let mut last_stage: HashMap<String, f64> = Default::default();
    // Per queue, by the waits put on it: how its submissions stood.
    let mut stood: Vec<String> = Vec::new();
    for queue in 0..2 {
        let hz = host::host()
            .and_then(|value| value.queue_clock(queue))
            .map(|(_, hz)| hz)
            .filter(|&hz| hz != 0);
        let gaps = between(queue, hz.map_or(0, |hz| hz * SENT_LATE_MS / 1000));
        let Some(sums) = SUMS[queue]
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        else {
            continue;
        };
        let Some(hz) = hz else {
            continue;
        };
        let millis = |ticks: u64| ticks as f64 * 1e3 / hz as f64;
        queues[queue] = (
            sums.values()
                .map(|this_sum| millis(this_sum.ticks))
                .sum::<f64>()
                / frames,
            sums.len(),
        );
        let marker = ["", " (compute queue)"][queue];
        for (name, s) in &sums {
            if let Some(programs) = name.strip_prefix(DRAWS) {
                let latest = programs.rsplit(" + ").next().unwrap_or(programs);
                *last_stage.entry(latest.to_owned()).or_default() += millis(s.ticks) / frames;
            }
        }
        all.extend(sums.into_iter().map(|(name, s)| {
            (
                millis(s.ticks) / frames,
                s.stretches as f64 / frames,
                millis(s.longest),
                format!("{name}{marker}"),
            )
        }));
        let mut gap = |this_sum: Sum, name: String| {
            if this_sum.stretches > 0 {
                all.push((
                    millis(this_sum.ticks) / frames,
                    this_sum.stretches as f64 / frames,
                    millis(this_sum.longest),
                    name,
                ));
            }
        };
        gap(gaps.all, format!("{BETWEEN}{marker}"));
        gap(
            gaps.inside,
            format!("{BETWEEN}: lists of one submission{marker}"),
        );
        gap(
            gaps.unsent,
            format!("{BETWEEN}: a submission not yet sent{marker}"),
        );
        gap(
            gaps.sent,
            format!("{BETWEEN}: a submission sent and not begun{marker}"),
        );
        for (behind, s) in gaps.sent_behind.into_iter().enumerate() {
            if s.stretches > 0 {
                let (late, lead) = (gaps.sent_late[behind], gaps.sent_lead[behind]);
                stood.push(format!(
                    "{}{marker} {:.3} ms in {:.1} stretches, of them {:.3} ms in {:.1} before a submission sent under \
                     {SENT_LATE_MS} ms before the list ahead of it ended or after; {:.1} were sent before that, by {:.2} \
                     ms on average and {:.2} at most",
                    behind_name(behind as u8),
                    millis(s.ticks) / frames,
                    s.stretches as f64 / frames,
                    millis(late.ticks) / frames,
                    late.stretches as f64 / frames,
                    lead.stretches as f64 / frames,
                    millis(lead.ticks) / lead.stretches.max(1) as f64,
                    millis(lead.longest),
                ));
            }
            gap(
                s,
                format!(
                    "{BETWEEN}: a submission sent and not begun, {}{marker}",
                    behind_name(behind as u8)
                ),
            );
        }
        gap(
            gaps.unknown,
            format!("{BETWEEN}: when a submission was sent not read{marker}"),
        );
        // What the read-backs of all the lists took, by those measured.
        let mut read = mem::take(
            &mut *READ_BACKS[queue]
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        (read.ticks, read.stretches) = (read.ticks * PROBE_EVERY, read.stretches * PROBE_EVERY);
        gap(
            read,
            format!(
                "{BETWEEN}: the lists' read-backs of their timestamps, by one in {PROBE_EVERY} measured{marker}"
            ),
        );
        if queue == GRAPHICS {
            let mut later: Vec<(String, Sum)> = gaps.after.into_iter().collect();
            later.sort_by_key(|(_, s)| Reverse(s.ticks));
            for (name, s) in later.into_iter().take(3) {
                gap(
                    s,
                    format!("{BETWEEN}: a list the queue had and not begun, after {name}"),
                );
            }
        }
    }
    all.sort_by(|first, second| second.0.total_cmp(&first.0));
    let heaviest: Vec<String> = all
        .iter()
        .take(40)
        .map(|(millis, n, longest, name)| format!("{name} {millis:.3} ({n:.1}, {longest:.3})"))
        .collect();
    let mut last_stage: Vec<(String, f64)> = last_stage.into_iter().collect();
    last_stage.sort_by(|first, second| second.1.total_cmp(&first.1));
    let draws: Vec<String> = last_stage
        .iter()
        .take(30)
        .map(|(name, millis)| format!("{name} {millis:.3}"))
        .collect();
    tracing::info!(
        "the card's time by what ran (VELO_CARD_TIMES), per frame over {frames:.0} frames: graphics queue {:.2} ms in {} kinds, compute \
         queue {:.2} ms in {} kinds, {:.1} marks not taken (list full); the heaviest as ms a frame (stretches a \
         frame, the longest stretch in ms): {}; the draws of all pipelines by their last stage's program (the pixel \
         program where there is one), the heaviest thirty of {} as ms a frame: {}",
        queues[0].0,
        queues[0].1,
        queues[1].0,
        queues[1].1,
        FULL.swap(0, Ordering::Relaxed) as f64 / frames,
        heaviest.join("; "),
        last_stage.len(),
        draws.join("; ")
    );
    framewaits::report(frames);
    tablefill::report(frames);
    ways::report(frames);
    if !stood.is_empty() {
        tracing::info!(
            "the time submissions stood sent and not begun (VELO_CARD_TIMES), per frame over {frames:.0} frames, by the \
             waits put on their queue ahead of them: {}",
            stood.join("; ")
        );
    }
}

/// What the name of a graphics pipeline's work starts with ([`pipeline`];
/// [`report`] finds the draws by it).
const DRAWS: &str = "draws: ";

/// What a pipeline's work goes under: its programs, each by [`program`]
/// and joined by " + ". Made once per pipeline and kept.
pub(crate) fn pipeline(host_pipeline: &HostPipeline) -> Cow<'static, str> {
    Cow::Borrowed(host_pipeline.card_name.get_or_init(|| {
        let programs: Vec<Cow<'static, str>> = host_pipeline
            .stages
            .iter()
            .map(|this_stage| program(this_stage.shader.stage, &this_stage.shader.hash))
            .collect();
        let contents = match (host_pipeline.compute, programs.is_empty()) {
            (true, true) => "dispatches".to_owned(),
            (true, false) => programs.join(" + "),
            (false, true) => "draws".to_owned(),
            (false, false) => format!("{DRAWS}{}", programs.join(" + ")),
        };
        Box::leak(contents.into_boxed_str())
    }))
}

/// A program's name in a mark: the name the names file gives its hash
/// (`VELO_SHADER_NAMES`: a file of lines `hash<TAB>name`, read once),
/// else its stage and hash. With the sums on, the stage and hash follow a
/// name: the sums are read to find a program by.
pub(crate) fn program(stage: &str, digest: &str) -> Cow<'static, str> {
    static NAMES: OnceLock<HashMap<String, String>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        let contents = env::var_os("VELO_SHADER_NAMES")
            .and_then(|file_path| fs::read_to_string(file_path).ok());
        contents
            .iter()
            .flat_map(|content| content.lines())
            .filter_map(|text_line| {
                let mut columns = text_line.split('\t');
                let (digest, name) = (columns.next()?, columns.next()?);
                (!name.is_empty()).then(|| (digest.to_owned(), name.to_owned()))
            })
            .collect()
    });
    match names.get(digest) {
        Some(name) if times() => Cow::Owned(format!("{name} [{stage} {digest}]")),
        Some(name) => Cow::Owned(name.clone()),
        None => Cow::Owned(format!("{stage} {digest}")),
    }
}

#[cfg(test)]
mod spare_cap_tests {
    use super::{MAX_SPARE_LAYERS, extend_capped};

    #[test]
    fn spare_layers_pool_caps_and_returns_overflow_for_unlocked_drop() {
        let mut pool: Vec<usize> = (0..MAX_SPARE_LAYERS - 2).collect();
        let overflow = extend_capped(&mut pool, vec![100, 101, 102, 103], MAX_SPARE_LAYERS);
        assert_eq!(pool.len(), MAX_SPARE_LAYERS);
        assert_eq!(pool[MAX_SPARE_LAYERS - 2..], [100, 101]);
        assert_eq!(overflow, vec![102, 103]);
    }
}

#[cfg(test)]
mod name_tests {
    use super::{AFTER_UPSCALER, START};
    use crate::ffx::Library;

    /// The card's time is summed by a mark's name: two kinds of work under
    /// one name are one row, and a name changed changes the rows a report
    /// is read by.
    #[test]
    fn the_upscalers_and_the_work_around_them_have_card_names_of_their_own() {
        let names = [
            START,
            crate::dlss::CARD_UPSCALING,
            crate::fsr::card_name(Library::Amd),
            crate::fsr::card_name(Library::Ditto),
            crate::dlssfg::CARD_INPUTS,
            AFTER_UPSCALER,
            crate::hudless::CARD_COPY,
        ];
        let desired = [
            "list start, before a draw or dispatch",
            "layer: DLSS upscaling",
            "layer: FSR upscaling",
            "layer: DittoSR upscaling",
            "layer: frame generation's copies of depth and motion vectors",
            "the title's work behind its upscaler dispatch",
            "layer: frame generation's copy of the colour without the interface",
        ];
        assert_eq!(names, desired);
    }
}
