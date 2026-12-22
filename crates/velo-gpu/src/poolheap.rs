//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `velo_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so the heap of a layout
//! the title has replaced goes with the last resource in it. The title
//! releases its members before it places the pool again, but a view slot
//! keeps what it shows until something looks at the slot, and the title need
//! not write it again: so a replaced layout is kept here ([`Replaced`]) while
//! a submission has the slots that still show a resource in its heaps made
//! again from their records (`crate::host` `let_replaced_pools_go`), and
//! until nothing is placed in them.
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`); with room, nothing here is used.
//!
//! The memory of a texture taken into use holds what the member before it
//! left: `crate::barriers` gives it zeros where the title's shaders may read
//! it unwritten.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) is taken, and `velo_hle`'s table of pages is
//! asked without waiting for it. A place is fixed per member and nothing
//! is reserved by asking: a copy made and let go unused (another thread's
//! was stored first) leaves nothing behind.
//! A submission takes it for its look at the replaced layouts with only its
//! own lock held, and never while it looks at or makes slots.

use crate::cardmem;
use crate::cardmem::commit;
use crate::dlss;
use crate::gbuffer;
use crate::host;
use crate::host::Host;
use crate::hostmem;
use crate::perf_flags;
use crate::regions;
use crate::residency;
use crate::residency::Priority;
use crate::resource;
use std::cmp::Reverse;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::ffi;
use std::mem;
use std::ptr;
use std::sync::MutexGuard;
use std::sync::Once;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use windows::Win32;

use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_HEAP_DESC,
    D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
    D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_FLAGS,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE1D,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS, D3D12_RESOURCE_HEAP_TIER_2,
    D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    D3D12_TILE_MAPPING_FLAG_NONE, D3D12_TILE_REGION_SIZE, D3D12_TILED_RESOURCE_COORDINATE,
    D3D12_TILED_RESOURCES_TIER_2, D3D12_TILED_RESOURCES_TIER_3, ID3D12Heap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
};

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The title object that owns this registration until its final release.
    object: usize,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    object: usize,
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
    flags: D3D12_RESOURCE_FLAGS,
    tiles: Option<TileMap>,
}

#[derive(Clone)]
pub(crate) struct TileMap {
    tiles: Arc<[u32]>,
    exact: bool,
}

impl TileMap {
    fn takes(&self, total: u32) -> bool {
        let laid = self.tiles.len();
        total != 0
            && if self.exact {
                total as usize == laid
            } else {
                total as usize <= laid
            }
    }
}

pub(crate) enum Where {
    Placed(ID3D12Heap, u64),
    Tiled(ID3D12Heap, TileMap),
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
    heap_bytes: u64,
    own_bytes: u64,
    lifetimes: Vec<HeapLifetime>,
}

/// A layout the title replaced: it placed the pool again, or freed the
/// reservation. Nothing is placed in its heaps any more.
struct Replaced {
    placement: u64,
    /// Held here so that a resource placed in one is known by it
    /// ([`heap_of`]): no other heap has its address meanwhile.
    heaps: Vec<ID3D12Heap>,
    /// The view slots that let go of a resource in them, the looks made
    /// for such slots, and when the next is due (`crate::host::now_ms`).
    slots: usize,
    looks: u64,
    due: u64,
    heap_bytes: u64,
    lifetimes: Vec<HeapLifetime>,
}

/// A replaced layout's end here ([`State::ended`], [`State::looked`]).
struct Ended {
    layout: Replaced,
    /// How many resources are still placed in its heaps.
    left: usize,
}

/// Backoff delays (ms) between looks for view slots still holding a replaced
/// alias pool layout. Starts aggressively (100 ms -> 2 s across the first five
/// retries) so resolution/upscaler mode switches reclaim old 600+ MB pools
/// quickly instead of overlapping in VRAM for 15+ s, while preserving the same
/// 45 s total span before giving up.
const LOOK_DELAYS_MS: &[u64] = &[
    100, 150, 250, 500, 1_000, 2_000, 3_000, 5_000, 8_000, 10_000, 15_000,
];
const LOOKS: u64 = LOOK_DELAYS_MS.len() as u64 + 1;

fn look_delay_ms(looks: u64) -> u64 {
    let index = looks.saturating_sub(1) as usize;
    LOOK_DELAYS_MS.get(index).copied().unwrap_or(15_000)
}
const CHECK_LINGERING_MS: u64 = 10_000;

#[derive(Default)]
struct State {
    /// Registrations remain live until their respective object reaches gone.
    members: BTreeMap<usize, Vec<Member>>,
    layouts: Vec<Layout>,
    replaced: Vec<Replaced>,
    lingering: Vec<Lingering>,
    lingering_due: u64,
    /// Reservations not tried again during this placement, either by policy
    /// or because heap creation failed.
    refused: Vec<RefusedRange>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

struct RefusedRange {
    range: (usize, usize),
    placement: u64,
    heap_failed: bool,
}

impl State {
    fn register(&mut self, address: usize, member: Member) {
        self.members.entry(address).or_default().push(member);
    }

    fn unregister(&mut self, address: usize, object: usize) {
        if let Entry::Occupied(mut record) = self.members.entry(address) {
            record.get_mut().retain(|item| item.object != object);
            if record.get().is_empty() {
                record.remove();
            }
        }
        // A new title object can also reuse the previous object's pointer.
        // Invalidate that slot before the original object's storage is freed.
        for layout in &mut self.layouts {
            if layout
                .places
                .get(&address)
                .is_some_and(|place| place.object == object)
            {
                layout.places.remove(&address);
            }
        }
    }

    fn member_at(&self, address: usize, object: Option<usize>) -> Option<&Member> {
        let location = self.members.get(&address)?.as_slice();
        match object {
            Some(object) => location
                .iter()
                .find(|this_location| this_location.object == object),
            None => match location {
                [member] => Some(member),
                _ => None,
            },
        }
    }

    fn shared_bytes(&self) -> u64 {
        self.layouts
            .iter()
            .map(|layout| layout.heap_bytes)
            .sum::<u64>()
            + self
                .replaced
                .iter()
                .map(|this_replaced| this_replaced.heap_bytes)
                .sum::<u64>()
            + self
                .lingering
                .iter()
                .flat_map(|this_lingering| &this_lingering.heaps)
                .filter(|item| item.alive())
                .map(|item| item.bytes)
                .sum::<u64>()
    }

    /// The layouts of placements before `placement`, and of reservations
    /// not in `live`, are replaced.
    fn replace(&mut self, placement: u64, alive: &[(usize, usize)]) {
        for item in self
            .layouts
            .extract_if(.., |l| l.placement < placement || !alive.contains(&l.range))
        {
            self.replaced.push(Replaced {
                placement: item.placement,
                heaps: item.heaps,
                slots: 0,
                looks: 0,
                due: 0,
                heap_bytes: item.heap_bytes,
                lifetimes: item.lifetimes,
            });
        }
    }

    /// Takes the replaced layouts with nothing placed in their heaps
    /// (`left`: how many resources are).
    fn ended(&mut self, left: impl Fn(&Replaced) -> usize) -> Vec<Ended> {
        self.replaced
            .extract_if(.., |r| left(r) == 0)
            .map(|layout| Ended { layout, left: 0 })
            .collect()
    }

    /// The slots of replaced layouts were looked for at time `now`, and
    /// `slots` of them let go of resources in a layout's heaps (`None`: that
    /// layout was not looked for). Takes the ones with nothing placed in
    /// their heaps now, and those looked for [`LOOKS`] times.
    fn looked(
        &mut self,
        current_time: u64,
        slots: impl Fn(&Replaced) -> Option<usize>,
        left: impl Fn(&Replaced) -> usize,
    ) -> Vec<Ended> {
        for item in &mut self.replaced {
            if let Some(slots) = slots(item) {
                item.slots += slots;
                item.looks += 1;
                item.due = current_time + look_delay_ms(item.looks);
            }
        }
        let mut ended = self.ended(&left);
        for mut layout in self.replaced.extract_if(.., |r| r.looks >= LOOKS) {
            let left = left(&layout);
            if left != 0 && !layout.lifetimes.is_empty() {
                self.lingering.push(Lingering {
                    placement: layout.placement,
                    heaps: mem::take(&mut layout.lifetimes),
                });
                if self.lingering_due == 0 {
                    self.lingering_due = current_time + CHECK_LINGERING_MS;
                }
            }
            ended.push(Ended { left, layout });
        }
        ended
    }

    fn check_lingering(&mut self, current_time: u64) {
        if self.lingering_due == 0 || current_time < self.lingering_due {
            return;
        }
        self.lingering.retain(|l| {
            let alive = l.heaps.iter().any(HeapLifetime::alive);
            if !alive {
                tracing::info!(
                    placement = l.placement,
                    "alias pool: retired generation released after slot rescans"
                );
            }
            alive
        });
        self.lingering_due = if self.lingering.is_empty() {
            0
        } else {
            current_time + CHECK_LINGERING_MS
        };
    }

    fn due_times(&self) -> (u64, u64) {
        let scan = self
            .replaced
            .iter()
            .map(|this_replaced| this_replaced.due)
            .min()
            .unwrap_or(u64::MAX);
        let linger = if self.lingering_due == 0 {
            u64::MAX
        } else {
            self.lingering_due
        };
        (scan, scan.min(linger))
    }

    /// Tells [`replaced_due`] and [`has_replaced`] what there is to look at.
    fn publish(&self) {
        OLDEST.store(
            self.layouts
                .iter()
                .map(|layout| layout.placement)
                .min()
                .unwrap_or(u64::MAX),
            Relaxed,
        );
        let (scan, due) = self.due_times();
        SCAN_DUE.store(scan, Relaxed);
        DUE.store(due, Relaxed);
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The earliest placement a layout stands for, and when the next look for
/// the slots of a replaced one is due (`u64::MAX`: none): what
/// [`replaced_due`] goes by without the lock. `SCAN_DUE` excludes lingering
/// generations so long-lived lingering heaps do not suppress VRAM pressure
/// handling after active slot rescans finish.
static OLDEST: AtomicU64 = AtomicU64::new(u64::MAX);
static DUE: AtomicU64 = AtomicU64::new(u64::MAX);
static SCAN_DUE: AtomicU64 = AtomicU64::new(u64::MAX);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|error| error.into_inner())
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
const MORE_TILES: usize = 8;
/// Later requests for a range whose heap creation failed.
const REFUSED_RANGE: usize = 9;
const COUNTS: usize = 10;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(
    object: usize,
    address: usize,
    finish: usize,
    descriptor: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
) {
    if regions::pool_range_of(address).is_none() {
        return;
    }
    state().get_or_insert_with(State::default).register(
        address,
        Member {
            object,
            end: finish,
            desc: descriptor,
            casts,
        },
    );
}

/// `object` at `address` ended.
pub(crate) fn gone(object: usize, address: usize) {
    let mut state_result = state();
    let Some(this_state_result) = state_result.as_mut() else {
        return;
    };
    this_state_result.unregister(address, object);
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap and the offset. `None`: it is made with
/// memory of its own.
pub(crate) fn texture(
    object: usize,
    address: usize,
    descriptor: &D3D12_RESOURCE_DESC,
) -> Option<(Where, D3D12_RESOURCE_FLAGS)> {
    let located = place(address, Some(object), descriptor);
    if located.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    located
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64)> {
    let located = match place(address, None, &buffer_desc(size))?.0 {
        Where::Placed(heap, displacement) => Some((heap, displacement)),
        Where::Tiled(..) => None,
    };
    if located.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    located
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// The private data under which a placed resource holds its heap ([`hold`]).
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID =
    windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

/// Whether host resource `resource` was placed in a pool's heap ([`hold`]):
/// its memory is other members' too, so what it held before the title took
/// it into use again is not what it was left with.
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    let mut size = 0u32;
    // SAFETY: a plain query on a live object; no data is asked for, only its size.
    let requested = unsafe { resource.GetPrivateData(&KEY, &mut size, None) };
    held(&requested, size)
}

/// The address of the heap `resource` was made to hold ([`hold`]), if any:
/// to compare with heaps held meanwhile ([`replaced_due`]).
pub(crate) fn heap_of(resource: &ID3D12Resource) -> Option<usize> {
    let mut raw_value: *mut ffi::c_void = ptr::null_mut();
    let mut size = size_of_val(&raw_value) as u32;
    // SAFETY: a plain query on a live object, into a place of the size given
    // for the one pointer `hold` keeps there.
    unsafe { resource.GetPrivateData(&KEY, &mut size, Some((&raw mut raw_value).cast())) }.ok()?;
    if raw_value.is_null() {
        return None;
    }
    // SAFETY: the host took a reference for the caller with the pointer it
    // gave; it ends here.
    drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw_value) });
    Some(raw_value as usize)
}

/// The heaps, by address, of the layouts the title has replaced whose slots
/// are to be looked for at time `now` ([`Replaced`]); `None`, at the cost of
/// three loads, while there are none. They stay until [`replaced_looked`]:
/// both are called under the submission lock alone.
pub(crate) fn replaced_due(current_time: u64) -> Option<Vec<usize>> {
    // A placement of the pool is seen here before anything is placed in it:
    // the old heaps can go before the new ones are made.
    let placement = regions::pool_placements();
    if OLDEST.load(Relaxed) >= placement && DUE.load(Relaxed) > current_time {
        return None;
    }
    let (ended, heaps) = {
        let mut state_result = state();
        let this_state_result = state_result.as_mut()?;
        this_state_result.replace(placement, &regions::pool_ranges());
        let ended = this_state_result.ended(left);
        this_state_result.check_lingering(current_time);
        this_state_result.publish();
        (
            ended,
            this_state_result
                .replaced
                .iter()
                .filter(|this_replaced| this_replaced.due <= current_time)
                .flat_map(|this_replaced| this_replaced.heaps.iter().map(raw))
                .collect::<Vec<_>>(),
        )
    };
    ended.into_iter().for_each(Ended::say);
    (!heaps.is_empty()).then_some(heaps)
}

/// Whether at least one replaced alias pool layout is actively rescanning for
/// reclaim (or a newer pool placement has not yet been swept by [`replaced_due`]).
/// Lingering generations whose bounded rescan window has ended are excluded.
pub(crate) fn has_replaced() -> bool {
    SCAN_DUE.load(Relaxed) != u64::MAX || OLDEST.load(Relaxed) < regions::pool_placements()
}

/// The slots that showed resources in `heaps` ([`replaced_due`]'s at `now`)
/// were looked for, and as many as `slots` has for each let go of them. A
/// layout's heaps are let go here with the last resource in them, or after
/// [`LOOKS`] looks: what is placed in them then holds them, as before.
pub(crate) fn replaced_looked(current_time: u64, heaps: &[usize], slots: &[usize]) {
    let of = |replaced: &Replaced| {
        let theirs = |heap: usize| replaced.heaps.iter().any(|owned| raw(owned) == heap);
        heaps
            .iter()
            .zip(slots)
            .filter(|&(&heap, _)| theirs(heap))
            .map(|(_, &slot)| slot)
            .reduce(|first, second| first + second)
    };
    let ended = {
        let mut state_result = state();
        let Some(this_state_result) = state_result.as_mut() else {
            return;
        };
        let ended = this_state_result.looked(current_time, of, left);
        this_state_result.publish();
        ended
    };
    ended.into_iter().for_each(Ended::say);
}

fn raw(heap: &ID3D12Heap) -> usize {
    windows::core::Interface::as_raw(heap) as usize
}

/// How many resources are placed in the heaps of `layout`: each holds its
/// heap once ([`hold`]), beside the reference the layout has. (A heap
/// [`place`] gave for a resource not made yet counts as one too.)
fn left(layout: &Replaced) -> usize {
    layout
        .heaps
        .iter()
        .map(|heap| host::references(heap).saturating_sub(1) as usize)
        .sum()
}

impl Ended {
    /// Lets the layout's heaps go and says so: the line that tells whether
    /// view slots were what kept them.
    fn say(self) {
        let Replaced {
            placement,
            heaps,
            slots,
            looks,
            ..
        } = self.layout;
        let bytes = self.layout.heap_bytes;
        drop(heaps);
        tracing::info!(
            "alias pool: the title replaced its placement {placement}, {} MB shared: {slots} view slots let go of what they \
             showed there in {looks} look(s), {} resources are still placed in it: {}",
            bytes >> 20,
            self.left,
            if self.left == 0 {
                "freed"
            } else {
                "slot rescans ended with live holders"
            },
        );
    }
}

/// Whether a size query of private data ([`pooled`]) found some: the runtime
/// answers it with S_OK and the size; an answer of DXGI_ERROR_MORE_DATA (the
/// contract of a buffer too small) with a size is taken as found too, so the
/// answer does not hang on which of the two a runtime gives.
fn held(requested: &windows::core::Result<()>, size: u32) -> bool {
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    size != 0
        && requested.as_ref().map_or_else(
            |this_requested| this_requested.code() == DXGI_ERROR_MORE_DATA,
            |()| true,
        )
}

#[cfg(test)]
mod held_tests {
    use super::held;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    /// A size query that found data says so by either answer, with a size; none
    /// found (DXGI_ERROR_NOT_FOUND, or no size) is not held.
    #[test]
    fn found_by_either_answer_with_a_size() {
        assert!(held(&Ok(()), 8));
        assert!(held(&Err(DXGI_ERROR_MORE_DATA.into()), 8));
        assert!(!held(&Ok(()), 0));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 8));
    }
}

#[cfg(test)]
mod replaced_tests {
    use super::*;

    const POOL: (usize, usize) = (0x1000_0000, 0x2000_0000);
    const ELSEWHERE: (usize, usize) = (0x5000_0000, 0x6000_0000);

    /// A state with a layout per (range, placement); no heaps.
    fn laid_out(layouts: &[((usize, usize), u64)]) -> State {
        let layout = |&(span, placement): &_| Layout {
            range: span,
            placement,
            heaps: Vec::new(),
            places: HashMap::new(),
            heap_bytes: 0,
            own_bytes: 0,
            lifetimes: Vec::new(),
        };
        State {
            layouts: layouts.iter().map(layout).collect(),
            ..Default::default()
        }
    }

    fn placements(current_state: &State) -> (Vec<u64>, Vec<u64>) {
        (
            current_state
                .layouts
                .iter()
                .map(|layout| layout.placement)
                .collect(),
            current_state
                .replaced
                .iter()
                .map(|this_replaced| this_replaced.placement)
                .collect(),
        )
    }

    /// The same range placed again replaces the layout it had; a thread
    /// that comes late with the placement before does not replace the new one.
    #[test]
    fn a_placement_of_the_same_range_replaces_the_layout_before_it() {
        let mut laid_out_result = laid_out(&[(POOL, 1)]);
        laid_out_result.replace(1, &[POOL]);
        assert_eq!(placements(&laid_out_result), (vec![1], vec![]));
        laid_out_result.replace(2, &[POOL]);
        assert_eq!(placements(&laid_out_result), (vec![], vec![1]));

        let mut laid_out_result = laid_out(&[(POOL, 2)]);
        laid_out_result.replace(1, &[POOL]);
        assert_eq!(placements(&laid_out_result), (vec![2], vec![]));
        // A reservation the title freed.
        laid_out_result.replace(2, &[ELSEWHERE]);
        assert_eq!(placements(&laid_out_result), (vec![], vec![2]));
    }

    #[test]
    fn recycled_address_keeps_its_live_registration_and_invalidates_stale_places() {
        let mut laid_out_result = laid_out(&[(POOL, 1)]);
        let location = POOL.0;
        let descriptor = buffer_desc(PAGE as u64);
        let member = |object| Member {
            object,
            end: location + PAGE,
            desc: descriptor,
            casts: Box::default(),
        };
        laid_out_result.register(location, member(1));
        laid_out_result.layouts[0].places.insert(
            location,
            Place {
                object: 1,
                heap: 0,
                offset: 0,
                desc: descriptor,
                flags: descriptor.Flags,
                tiles: None,
            },
        );
        assert_eq!(
            laid_out_result.member_at(location, Some(1)).unwrap().object,
            1
        );

        laid_out_result.register(location, member(2));
        assert_eq!(laid_out_result.layouts[0].places[&location].object, 1);
        assert_eq!(
            laid_out_result.member_at(location, Some(1)).unwrap().object,
            1
        );
        assert_eq!(
            laid_out_result.member_at(location, Some(2)).unwrap().object,
            2
        );
        assert!(
            laid_out_result.member_at(location, None).is_none(),
            "buffer lookup cannot choose between two live registrations"
        );

        // The next placement selects the newest object while the old object
        // keeps its own earlier placement. Losing the old object must not
        // invalidate a place reserved for the new one.
        laid_out_result.replace(2, &[POOL]);
        let mut layout = laid_out(&[(POOL, 2)]).layouts.pop().unwrap();
        let object = laid_out_result.members[&location].last().unwrap().object;
        assert_eq!(object, 2);
        layout.places.insert(
            location,
            Place {
                object,
                heap: 0,
                offset: 0,
                desc: descriptor,
                flags: descriptor.Flags,
                tiles: None,
            },
        );
        laid_out_result.layouts.push(layout);
        laid_out_result.unregister(location, 1);
        assert_eq!(
            laid_out_result.member_at(location, Some(2)).unwrap().object,
            2
        );
        assert_eq!(laid_out_result.layouts[0].places[&location].object, 2);
        laid_out_result.unregister(location, 2);
        assert!(!laid_out_result.layouts[0].places.contains_key(&location));
        assert!(laid_out_result.member_at(location, None).is_none());
    }

    #[test]
    fn generations_are_counted_weakly_after_the_last_slot_scan() {
        let mut laid_out_result = laid_out(&[(POOL, 1)]);
        let token = Arc::new(());
        laid_out_result.layouts[0].lifetimes.push(HeapLifetime {
            token: Arc::downgrade(&token),
            bytes: 64 << 20,
        });
        laid_out_result.replace(2, &[POOL]);
        let mut current_time = 0;
        for look in 1..=LOOKS {
            laid_out_result.looked(current_time, |_| Some(0), |_| 1);
            current_time += look_delay_ms(look);
        }
        assert!(laid_out_result.replaced.is_empty());
        assert_eq!(laid_out_result.lingering.len(), 1);
        assert_eq!(
            laid_out_result.due_times(),
            (u64::MAX, laid_out_result.lingering_due)
        );
        assert_eq!(laid_out_result.shared_bytes(), 64 << 20);
        assert_eq!(Arc::strong_count(&token), 1);
        let due = laid_out_result.lingering_due;
        laid_out_result.check_lingering(due);
        assert_eq!(laid_out_result.lingering.len(), 1);
        drop(token);
        assert_eq!(laid_out_result.shared_bytes(), 0);
        laid_out_result.check_lingering(due + CHECK_LINGERING_MS);
        assert!(laid_out_result.lingering.is_empty());
        assert_eq!(laid_out_result.lingering_due, 0);
        assert_eq!(laid_out_result.due_times(), (u64::MAX, u64::MAX));
    }

    /// A replaced layout stays until nothing is placed in its heaps,
    /// whatever becomes of another.
    #[test]
    fn a_replaced_layout_stays_until_nothing_is_placed_in_it() {
        let mut laid_out_result = laid_out(&[(POOL, 1), (POOL, 2)]);
        laid_out_result.replace(3, &[POOL]);
        let retained = |this_replaced: &Replaced| if this_replaced.placement == 1 { 3 } else { 0 };
        let ended = laid_out_result.ended(retained);
        assert_eq!(
            ended
                .iter()
                .map(|this_ended| (this_ended.layout.placement, this_ended.left))
                .collect::<Vec<_>>(),
            [(2, 0)]
        );
        assert_eq!(placements(&laid_out_result).1, [1]);

        // Its slots let go of two resources; the third is still there.
        assert!(laid_out_result.looked(500, |_| Some(2), |_| 1).is_empty());
        assert_eq!(
            (
                laid_out_result.replaced[0].slots,
                laid_out_result.replaced[0].looks,
                laid_out_result.replaced[0].due
            ),
            (2, 1, 500 + look_delay_ms(1))
        );
        let ended = laid_out_result.looked(500 + look_delay_ms(1), |_| Some(1), |_| 0);
        assert_eq!(
            ended
                .iter()
                .map(|this_ended| (
                    this_ended.left,
                    this_ended.layout.slots,
                    this_ended.layout.looks
                ))
                .collect::<Vec<_>>(),
            [(0, 3, 2)]
        );
        assert_eq!(placements(&laid_out_result).1, []);
    }

    /// What goes on holding a heap is looked for a number of times, ever
    /// further apart, and the layout is then let go with it; a look for
    /// another layout's slots does not count.
    #[test]
    fn looks_for_a_layout_still_in_use_end() {
        let mut laid_out_result = laid_out(&[(POOL, 1), (POOL, 2)]);
        laid_out_result.replace(3, &[POOL]);
        let of_first = |this_replaced: &Replaced| (this_replaced.placement == 1).then_some(0);
        let mut current_time = 0;
        for look in 1..LOOKS {
            assert!(
                laid_out_result
                    .looked(current_time, of_first, |_| 1)
                    .is_empty(),
                "look {look}"
            );
            assert_eq!(
                laid_out_result.replaced[0].due,
                current_time + look_delay_ms(look)
            );
            current_time = laid_out_result.replaced[0].due;
        }
        assert_eq!(current_time, 45_000);
        let ended = laid_out_result.looked(current_time, of_first, |_| 1);
        assert_eq!(
            ended
                .iter()
                .map(|this_ended| (
                    this_ended.layout.placement,
                    this_ended.layout.looks,
                    this_ended.left
                ))
                .collect::<Vec<_>>(),
            [(1, LOOKS, 1)]
        );
        assert_eq!(placements(&laid_out_result).1, [2]);
        assert_eq!(
            (
                laid_out_result.replaced[0].looks,
                laid_out_result.replaced[0].due
            ),
            (0, 0)
        );
    }

    #[test]
    fn first_looks_retry_quickly_within_two_seconds() {
        let mut laid_out_result = laid_out(&[(POOL, 1)]);
        laid_out_result.replace(2, &[POOL]);
        let mut current_time = 0;
        for _ in 0..5 {
            assert!(
                laid_out_result
                    .looked(current_time, |_| Some(0), |_| 1)
                    .is_empty()
            );
            current_time = laid_out_result.replaced[0].due;
        }
        assert_eq!(current_time, 2_000);
    }
}

/// The heap owns the only strong lifetime token through COM private data.
struct HeapLifetime {
    token: Weak<()>,
    bytes: u64,
}

impl HeapLifetime {
    fn alive(&self) -> bool {
        self.token.strong_count() != 0
    }
}

struct Lingering {
    placement: u64,
    heaps: Vec<HeapLifetime>,
}

#[repr(C)]
struct HeapTag {
    vtable: &'static IUnknown_Vtbl,
    refs: AtomicU32,
    _token: Arc<()>,
}

impl HeapTag {
    const KEY: GUID = GUID::from_u128(0x3c66db0c_6215_43cf_b94a_2585517fb3c7);
    const VTABLE: IUnknown_Vtbl = IUnknown_Vtbl {
        QueryInterface: Self::query,
        AddRef: Self::add_ref,
        Release: Self::release,
    };

    fn attach(heap: &ID3D12Heap, raw_bytes: u64) -> Option<HeapLifetime> {
        let token = Arc::new(());
        let lifetime = HeapLifetime {
            token: Arc::downgrade(&token),
            bytes: raw_bytes,
        };
        let marker = Box::new(Self {
            vtable: &Self::VTABLE,
            refs: AtomicU32::new(1),
            _token: token,
        });
        // SAFETY: first field is the IUnknown vtable; the wrapper takes our reference.
        let unknown = unsafe { IUnknown::from_raw(Box::into_raw(marker).cast()) };
        // SAFETY: a live heap takes its own reference on success.
        match unsafe { heap.SetPrivateDataInterface(&Self::KEY, &unknown) } {
            Ok(()) => Some(lifetime),
            Err(error) => {
                static SAID: Once = Once::new();
                SAID.call_once(
                    || tracing::warn!(%error, "alias pool: heap would not accept a lifetime tag"),
                );
                None
            }
        }
    }

    unsafe extern "system" fn query(
        current: *mut ffi::c_void,
        interface_id: *const GUID,
        output: *mut *mut ffi::c_void,
    ) -> HRESULT {
        use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
        if output.is_null() {
            return E_POINTER;
        }
        // SAFETY: COM passes an initialized interface ID and a writable out parameter.
        unsafe {
            if !interface_id.is_null() && *interface_id == IUnknown::IID {
                Self::add_ref(current);
                output.write(current);
                S_OK
            } else {
                output.write(ptr::null_mut());
                E_NOINTERFACE
            }
        }
    }

    unsafe extern "system" fn add_ref(current: *mut ffi::c_void) -> u32 {
        // SAFETY: a caller holds a reference while invoking IUnknown.
        unsafe { &*current.cast::<Self>() }
            .refs
            .fetch_add(1, Relaxed)
            + 1
    }

    unsafe extern "system" fn release(current: *mut ffi::c_void) -> u32 {
        // SAFETY: a caller returns a reference, with final release owning the allocation.
        let refs = unsafe { &*current.cast::<Self>() }
            .refs
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
            - 1;
        if refs == 0 {
            drop(unsafe { Box::from_raw(current.cast::<Self>()) });
        }
        refs
    }
}

/// `resource`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(descriptor: &D3D12_RESOURCE_DESC, this_descriptor: &D3D12_RESOURCE_DESC) -> bool {
    (
        descriptor.Dimension,
        descriptor.Width,
        descriptor.Height,
        descriptor.DepthOrArraySize,
        descriptor.MipLevels,
        descriptor.Format,
        descriptor.SampleDesc.Count,
        descriptor.SampleDesc.Quality,
        descriptor.Flags,
    ) == (
        this_descriptor.Dimension,
        this_descriptor.Width,
        this_descriptor.Height,
        this_descriptor.DepthOrArraySize,
        this_descriptor.MipLevels,
        this_descriptor.Format,
        this_descriptor.SampleDesc.Count,
        this_descriptor.SampleDesc.Quality,
        this_descriptor.Flags,
    )
}

/// Whether `desc` matches one of the title's opaque deferred G-buffer guide targets
/// (slots 0..=2: diffuse albedo, normals+smoothness, specular albedo — single-mip,
/// single-slice, non-MSAA full-render-size RGBA8 render targets).
fn is_rr_guide_target(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
        && !desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)
        && desc.MipLevels <= 1
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count <= 1
        && desc.Width >= 512
        && desc.Height >= 288
        && matches!(
            desc.Format,
            DXGI_FORMAT_R8G8B8A8_TYPELESS
                | DXGI_FORMAT_R8G8B8A8_UNORM
                | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        )
}

/// Exempts G-buffer guide targets from shared alias-pool heaps whenever the host is DLSS-RR
/// capable (`dlss::rr_capable()`) so their host backing remains unpooled (`HostTexture::pooled() == false`)
/// even across live SR->RR runtime toggles without restart.
fn exempt_from_pool(object: usize, descriptor: &D3D12_RESOURCE_DESC, rr_enabled: bool) -> bool {
    rr_enabled && (gbuffer::guide_slot(object).is_some() || is_rr_guide_target(descriptor))
}

fn place(
    address: usize,
    object: Option<usize>,
    descriptor: &D3D12_RESOURCE_DESC,
) -> Option<(Where, D3D12_RESOURCE_FLAGS)> {
    if let Some(obj) = object
        && exempt_from_pool(obj, descriptor, dlss::rr_capable())
    {
        return None;
    }
    let placement = regions::pool_placements();
    let span = regions::pool_range_of(address)?;
    if !cardmem::share_pool() && !cardmem::may_share_by_need() {
        return None;
    }
    let mut state_result = state();
    let this_state_result = state_result.as_mut()?;
    if placement != regions::pool_placements() {
        return None;
    }
    let object = this_state_result.member_at(address, object)?.object;
    if !this_state_result
        .layouts
        .iter()
        .any(|this_layout| this_layout.range == span && this_layout.placement == placement)
    {
        // The layouts of placements before this one, and of reservations the
        // title freed, are replaced: a submission has their heaps let go.
        let alive = regions::pool_ranges();
        this_state_result.replace(placement, &alive);
        this_state_result.publish();
        this_state_result.refused.retain(|this_refused| {
            this_refused.placement == placement && alive.contains(&this_refused.range)
        });
        if let Some(rejected) = this_state_result
            .refused
            .iter()
            .find(|this_refused| this_refused.range == span && this_refused.placement == placement)
        {
            if rejected.heap_failed {
                COUNT[REFUSED_RANGE].fetch_add(1, Relaxed);
            }
            return None;
        }
        match lay_out(
            &this_state_result.members,
            span,
            placement,
            this_state_result.shared_bytes(),
        ) {
            Ok(layout) => {
                if placement != regions::pool_placements() {
                    return None;
                }
                this_state_result.layouts.push(layout);
                this_state_result.publish();
            }
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
            Err(why @ (Why::NoHeap | Why::Room)) => {
                let heap_failed = matches!(why, Why::NoHeap);
                COUNT[NO_HEAP].fetch_add(u64::from(heap_failed), Relaxed);
                this_state_result.refused.push(RefusedRange {
                    range: span,
                    placement,
                    heap_failed,
                });
                return None;
            }
        }
    }
    let layout = this_state_result
        .layouts
        .iter()
        .find(|this_layout| this_layout.range == span && this_layout.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if place.object != object || !same(&place.desc, descriptor) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    if placement != regions::pool_placements() {
        return None;
    }
    let heap = layout.heaps[place.heap].clone();
    let backing = match &place.tiles {
        Some(tiles) => Where::Tiled(heap, tiles.clone()),
        None => Where::Placed(heap, place.offset),
    };
    Some((backing, place.flags))
}

fn tiled_size(host: &Host, descriptor: &D3D12_RESOURCE_DESC) -> Option<u64> {
    let descriptor = reserved_desc(descriptor);
    let details = unsafe { host.device.GetResourceAllocationInfo(0, &[descriptor]) };
    (details.SizeInBytes != u64::MAX && details.Alignment != 0).then_some(details.SizeInBytes)
}

pub(crate) fn reserved_desc(descriptor: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_DESC {
    let mut descriptor = *descriptor;
    if descriptor.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
        descriptor.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    }
    descriptor.Alignment = 0;
    descriptor
}

struct Mapping {
    resource: ID3D12Resource,
    heap: ID3D12Heap,
    tiles: Arc<[u32]>,
    count: u32,
}
unsafe impl Send for Mapping {}

static MAPPINGS: Mutex<Vec<Mapping>> = Mutex::new(Vec::new());
static MAPPINGS_DUE: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct TileRanges {
    starts: Vec<u32>,
    counts: Vec<u32>,
}

impl TileRanges {
    fn fill(&mut self, tiles: &[u32]) {
        self.starts.clear();
        self.counts.clear();
        for run in tiles.chunk_by(|first, second| first.checked_add(1) == Some(*second)) {
            self.starts.push(run[0]);
            self.counts.push(run.len() as u32);
        }
    }
}

#[cfg(test)]
fn ranges(tiles: &[u32]) -> TileRanges {
    let mut tile_ranges = TileRanges::default();
    tile_ranges.fill(tiles);
    tile_ranges
}

pub(crate) fn map(resource: &ID3D12Resource, heap: &ID3D12Heap, tiles: &TileMap) -> bool {
    let Some(host) = host::host() else {
        return false;
    };
    let mut total = 0u32;
    unsafe {
        host.device.GetResourceTiling(
            resource,
            Some(&mut total),
            None,
            None,
            None,
            0,
            ptr::null_mut(),
        )
    };
    if !tiles.takes(total) || !hold(resource, heap) {
        COUNT[MORE_TILES].fetch_add(1, Relaxed);
        return false;
    }
    let mapping = Mapping {
        resource: resource.clone(),
        heap: heap.clone(),
        tiles: tiles.tiles.clone(),
        count: total,
    };
    MAPPINGS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(mapping);
    MAPPINGS_DUE.store(true, Release);
    true
}

pub(crate) fn send(host: &Host) {
    if !MAPPINGS_DUE.swap(false, Acquire) {
        return;
    }
    let mappings = mem::take(&mut *MAPPINGS.lock().unwrap_or_else(|error| error.into_inner()));
    if mappings.is_empty() {
        return;
    }
    host.tiles_send(false, |queue| {
        let mut batch = TileRanges::default();
        for mapping in &mappings {
            batch.fill(&mapping.tiles[..mapping.count as usize]);
            let first = [D3D12_TILED_RESOURCE_COORDINATE::default()];
            let size = [D3D12_TILE_REGION_SIZE {
                NumTiles: mapping.count,
                UseBox: false.into(),
                ..Default::default()
            }];
            unsafe {
                queue.UpdateTileMappings(
                    &mapping.resource,
                    1,
                    Some(first.as_ptr()),
                    Some(size.as_ptr()),
                    &mapping.heap,
                    batch.starts.len() as u32,
                    None,
                    Some(batch.starts.as_ptr()),
                    Some(batch.counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
        }
    });
    host.geometry_tiles_sent();
    host::retire(mappings);
}

// This runs only after the first layout has decided to share (including by need).
fn shared_backing(
    reason: Option<&'static str>,
    tiled: impl FnOnce() -> bool,
) -> Option<(&'static str, bool)> {
    Some((reason?, tiled()))
}

fn tiled_gate(one_heap: bool, tier: i32, nvidia: bool, wine: bool) -> bool {
    one_heap && tier >= D3D12_TILED_RESOURCES_TIER_2.0 && nvidia && !wine
}

pub(crate) fn clearable_uav_rtv(descriptor: &D3D12_RESOURCE_DESC) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = perf_flags::env_bool_default_on(
        &ENABLED,
        "VELO_POOL_CLEARABLE_UAV_RTV",
        "promote clearable alias UAVs to render targets",
    );
    clearable_uav_format(descriptor, enabled)
        && resource::s3_rtv_clear_format(descriptor.Dimension.0 as u32, descriptor.Format.0 as u32)
            .is_some()
}

fn clearable_uav_format(desc: &D3D12_RESOURCE_DESC, enabled: bool) -> bool {
    let forbidden =
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    // Concrete single-plane color formats. Also query the adapter for RTV
    // support in the resource dimension before promoting.
    enabled
        && matches!(
            desc.Dimension,
            D3D12_RESOURCE_DIMENSION_TEXTURE1D | D3D12_RESOURCE_DIMENSION_TEXTURE2D
        )
        && desc.Layout != D3D12_TEXTURE_LAYOUT_ROW_MAJOR
        && desc.SampleDesc.Count == 1
        && (desc.Flags & forbidden).0 == 0
        && desc
            .Flags
            .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        && matches!(desc.Format.0, 2..=4 | 10..=14 | 16..=18 | 24..=26 | 28 | 30..=32 | 34..=38 | 41..=43
            | 49..=52 | 54 | 56..=59 | 61..=64)
}

fn whole_in_tiles(descriptor: &D3D12_RESOURCE_DESC, tier: i32) -> bool {
    descriptor.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
        || (descriptor.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0
        || (descriptor.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D
            && tier < D3D12_TILED_RESOURCES_TIER_3.0)
}

fn isolate(
    descriptors: &[D3D12_RESOURCE_DESC],
    sizes: &[u64],
    pages_of: &[Vec<[usize; 2]>],
    covered: &[Vec<bool>],
    shares: &mut [Vec<bool>],
) -> usize {
    let cover = |number: usize| Cover {
        pages: &pages_of[number],
        covered: &covered[number],
        host: sizes[number],
    };
    keep_apart(descriptors, sizes, shares, |i, j| {
        !fully_overlapping(&cover(i), &cover(j))
    })
}

fn keep_apart(
    descriptors: &[D3D12_RESOURCE_DESC],
    sizes: &[u64],
    shares: &mut [Vec<bool>],
    partial: impl Fn(usize, usize) -> bool,
) -> usize {
    let descriptor_count = descriptors.len();
    let mut apart = vec![false; descriptor_count];
    for index in 0..descriptor_count {
        for this_index in (index + 1)..descriptor_count {
            if shares[index][this_index]
                && cross_format_hdr(&descriptors[index], &descriptors[this_index])
                && partial(index, this_index)
            {
                apart[if sizes[index] <= sizes[this_index] {
                    index
                } else {
                    this_index
                }] = true;
            }
        }
    }
    for index in (0..descriptor_count).filter(|&index| apart[index]) {
        for this_index in 0..descriptor_count {
            shares[index][this_index] = false;
            shares[this_index][index] = false;
        }
    }
    apart.iter().filter(|&&this_apart| this_apart).count()
}

fn cross_format_hdr(
    descriptor: &D3D12_RESOURCE_DESC,
    this_descriptor: &D3D12_RESOURCE_DESC,
) -> bool {
    let rw = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    let header_rw = |d: &D3D12_RESOURCE_DESC| {
        d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && (d.Flags & rw).0 != 0
            && matches!(
                d.Format,
                DXGI_FORMAT_R11G11B10_FLOAT
                    | DXGI_FORMAT_R16G16B16A16_FLOAT
                    | DXGI_FORMAT_R32G32B32A32_FLOAT
            )
    };
    descriptor.Format != this_descriptor.Format
        && header_rw(descriptor)
        && header_rw(this_descriptor)
}

struct Cover<'a> {
    pages: &'a [[usize; 2]],
    covered: &'a [bool],
    host: u64,
}

fn fully_overlapping(cover: &Cover, this_cover: &Cover) -> bool {
    let entire = |c: &Cover| {
        c.covered.len() == c.pages.len()
            && c.covered.iter().all(|&enabled| enabled)
            && c.host == c.pages.len() as u64 * PAGE as u64
    };
    cover.pages == this_cover.pages && entire(cover) && entire(this_cover)
}

fn partly_shared(first: &[u32], second: &[u32]) -> bool {
    first != second && first.iter().any(|item| second.contains(item))
}

fn partly_placed(
    (heap_a, at_a, size_a): (usize, u64, u64),
    (heap_b, at_b, size_b): (usize, u64, u64),
) -> bool {
    heap_a == heap_b
        && (at_a, size_a) != (at_b, size_b)
        && at_a < at_b + size_b
        && at_b < at_a + size_a
}

type Span = ([usize; 2], usize, usize);

fn covered_pages(pages: &[[usize; 2]], spans: &[Span]) -> Vec<bool> {
    pages
        .iter()
        .map(|&page| {
            spans
                .iter()
                .any(|&(item, low, high)| item == page && low == 0 && high == PAGE)
        })
        .collect()
}

fn common_bytes(spans: &[&[Span]]) -> Vec<Vec<u64>> {
    let span_count = spans.len();
    let mut on_page: HashMap<[usize; 2], Vec<(usize, usize, usize)>> = HashMap::new();
    for (index, its) in spans.iter().enumerate() {
        for &(page, low, high) in its.iter() {
            on_page.entry(page).or_default().push((index, low, high));
        }
    }
    let mut common = vec![vec![0u64; span_count]; span_count];
    for there in on_page.values() {
        for &(item, a0, a1) in there {
            for &(this_item, b0, b1) in there {
                if item != this_item && a1.min(b1) > a0.max(b0) {
                    common[item][this_item] += (a1.min(b1) - a0.max(b0)) as u64;
                }
            }
        }
    }
    common
}

struct Tiles<'a> {
    whole: &'a [bool],
    pages_of: &'a [Vec<[usize; 2]>],
    covered: &'a [Vec<bool>],
    shares: &'a [Vec<bool>],
    budget: &'a [Vec<u32>],
}

struct TileHeap {
    on: Vec<Vec<usize>>,
    keyed: HashMap<[usize; 2], Vec<usize>>,
    used: Vec<Vec<u32>>,
}

impl TileHeap {
    fn joins(
        &self,
        number: usize,
        this_number: usize,
        rules: &Tiles,
        more: &HashMap<usize, u32>,
    ) -> bool {
        self.on[number].iter().all(|&item| {
            item != this_number
                && rules.shares[this_number][item]
                && self.used[this_number][item] + more.get(&item).copied().unwrap_or(0)
                    < rules.budget[this_number][item]
        })
    }

    fn join(&mut self, number: usize, this_number: usize) {
        for index in 0..self.on[number].len() {
            let j = self.on[number][index];
            self.used[this_number][j] += 1;
            self.used[j][this_number] += 1;
        }
        self.on[number].push(this_number);
    }

    fn fresh(&mut self, number: usize, page: Option<[usize; 2]>) -> usize {
        self.on.push(vec![number]);
        let t = self.on.len() - 1;
        if let Some(page) = page {
            self.keyed.entry(page).or_default().push(t);
        }
        t
    }
}

fn tile_layout(sizes: &[(u64, u64)], rules: &Tiles) -> (Vec<u64>, Vec<Option<Vec<u32>>>, u64) {
    let tile = PAGE as u64;
    let size_count = sizes.len();
    let tiles_of = |number: usize| sizes[number].0.div_ceil(tile) as usize;
    let shared_page = |number: usize, this_number: usize| {
        rules.pages_of[number]
            .get(this_number)
            .copied()
            .filter(|_| rules.covered[number].get(this_number) == Some(&true))
    };
    let mut heap = TileHeap {
        on: Vec::new(),
        keyed: HashMap::new(),
        used: vec![vec![0; size_count]; size_count],
    };
    let mut offsets = vec![0u64; size_count];
    let mut wholes: Vec<usize> = (0..size_count)
        .filter(|&index| rules.whole[index])
        .collect();
    wholes.sort_by_key(|&this_whole| (Reverse(sizes[this_whole].0), this_whole));
    for this_whole in wholes {
        let (total, step) = (
            tiles_of(this_whole),
            (sizes[this_whole].1 / tile).max(1) as usize,
        );
        let takes = |heap: &TileHeap, location: usize| {
            let mut more: HashMap<usize, u32> = HashMap::new();
            (0..total).all(|index| {
                let t = location + index;
                if heap.on.get(t).is_none_or(Vec::is_empty) {
                    return true;
                }
                let joins = shared_page(this_whole, index)
                    .is_some_and(|value| heap.keyed.get(&value).is_some_and(|ts| ts.contains(&t)))
                    && heap.joins(t, this_whole, rules, &more);
                if joins {
                    for &item in &heap.on[t] {
                        *more.entry(item).or_default() += 1;
                    }
                }
                joins
            })
        };
        let mut location = 0;
        while !takes(&heap, location) {
            location += step;
        }
        if heap.on.len() < location + total {
            heap.on.resize(location + total, Vec::new());
        }
        for index in 0..total {
            let t = location + index;
            if heap.on[t].is_empty() {
                heap.on[t].push(this_whole);
                if let Some(page) = shared_page(this_whole, index) {
                    heap.keyed.entry(page).or_default().push(t);
                }
            } else {
                heap.join(t, this_whole);
            }
        }
        offsets[this_whole] = location as u64 * tile;
    }
    let mut maps: Vec<Option<Vec<u32>>> = vec![None; size_count];
    let none = HashMap::new();
    for index in (0..size_count).filter(|&index| !rules.whole[index]) {
        let mut mapping = Vec::with_capacity(tiles_of(index));
        for this_index in 0..tiles_of(index) {
            let page = shared_page(index, this_index);
            let located = page.and_then(|this_page| {
                heap.keyed
                    .get(&this_page)?
                    .iter()
                    .copied()
                    .find(|&item| heap.joins(item, index, rules, &none))
            });
            let t = match located {
                Some(this_located) => {
                    heap.join(this_located, index);
                    this_located
                }
                None => heap.fresh(index, page),
            };
            mapping.push(t as u32);
        }
        maps[index] = Some(mapping);
    }
    (offsets, maps, heap.on.len() as u64)
}

enum Why {
    Busy,
    NoHeap,
    /// The card has room for a host copy each.
    Room,
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(descriptor: &D3D12_RESOURCE_DESC) -> usize {
    if descriptor.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (descriptor.Flags
        & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL))
        .0
        != 0
    {
        0
    } else {
        1
    }
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(
    members: &BTreeMap<usize, Vec<Member>>,
    span: (usize, usize),
    placement: u64,
    already_shared: u64,
) -> Result<Layout, Why> {
    let host = host::host().ok_or(Why::NoHeap)?;
    let pages = regions::pool_pages(span.0, span.1).ok_or(Why::Busy)?;
    // (The pages come in address order.)
    let under = |origin: usize, destination: usize| {
        let first = pages.partition_point(|p| p.0 < origin & !(PAGE - 1));
        pages[first..]
            .iter()
            .take_while(move |this_page| this_page.0 < destination)
            .map(|this_page| this_page.1)
    };
    struct One<'a> {
        address: usize,
        member: &'a Member,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
        /// Console byte span and per-page sub-ranges.
        bytes: u64,
        spans: Vec<Span>,
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a structure of the size given.
    let one_heap = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let tier = options.TiledResourcesTier.0;
    let rr_enabled = dlss::rr_capable();
    let mut ones = Vec::new();
    let mut by_page: HashMap<[usize; 2], Vec<usize>> = HashMap::new();
    let mut pages_of: Vec<Vec<[usize; 2]>> = Vec::new();
    for (&address, location) in members.range(span.0..span.1) {
        // Use the newest registration. Earlier layouts are still tied to
        // their original objects by Place::object.
        let Some(m) = location.last() else { continue };
        if exempt_from_pool(m.object, &m.desc, rr_enabled) {
            continue;
        }
        // One the title gave no pages has no memory of the pool's.
        let mut its: Vec<[usize; 2]> = Vec::new();
        for page in under(address, m.end) {
            if !its.contains(&page) {
                its.push(page);
            }
        }
        if its.is_empty() {
            continue;
        }
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            // SAFETY: a plain query on a live device.
            let details = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if details.SizeInBytes == u64::MAX || details.Alignment == 0 {
                continue;
            }
            // What it takes made castable, where the host says: no less
            // than that.
            let castable = castable_info(host, &m.desc, &m.casts);
            (
                details
                    .SizeInBytes
                    .max(castable.map_or(0, |this_castable| this_castable.0)),
                details
                    .Alignment
                    .max(castable.map_or(0, |this_castable| this_castable.1))
                    .max(PAGE as u64),
            )
        };
        for &page in &its {
            by_page.entry(page).or_default().push(ones.len());
        }
        pages_of.push(its);
        let first = pages.partition_point(|p| p.0 < address & !(PAGE - 1));
        let spans = pages[first..]
            .iter()
            .take_while(|this_page| this_page.0 < m.end)
            .map(|this_page| {
                (
                    this_page.1,
                    address.max(this_page.0) - this_page.0,
                    m.end.min(this_page.0 + PAGE) - this_page.0,
                )
            })
            .collect();
        ones.push(One {
            address,
            member: m,
            desc: m.desc,
            size,
            alignment,
            heap: if one_heap { 0 } else { kind(&m.desc) },
            bytes: (m.end - address) as u64,
            spans,
        });
    }
    let own: u64 = ones.iter().map(|one| one.size).sum();
    let figures = cardmem::figures();
    let non_alias_local = figures.map_or(0, |this_figures| {
        this_figures.used.saturating_sub(already_shared)
    });
    let sharing = cardmem::share_pool_of(own, figures, non_alias_local);
    let Some((why, tiled)) = shared_backing(sharing, || {
        tiled_gate(one_heap, tier, host.is_discrete_nvidia(), host::on_wine())
    }) else {
        if hostmem::telemetry_enabled() {
            tracing::info!(target: "vram_telemetry", own_bytes = own, "alias_pool_layout: own backing");
        }
        return Err(Why::Room);
    };
    for single in &mut ones {
        if clearable_uav_rtv(&single.desc) {
            let mut promoted = single.desc;
            promoted.Flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
            // SAFETY: a plain query on a live device.
            let details = unsafe { host.device.GetResourceAllocationInfo(0, &[promoted]) };
            if details.SizeInBytes != u64::MAX && details.Alignment != 0 {
                let castable = castable_info(host, &promoted, &single.member.casts);
                single.desc = promoted;
                single.size = details
                    .SizeInBytes
                    .max(castable.map_or(0, |this_castable| this_castable.0));
                single.alignment = details
                    .Alignment
                    .max(castable.map_or(0, |this_castable| this_castable.1))
                    .max(PAGE as u64);
                if !one_heap {
                    single.heap = kind(&promoted);
                }
            }
        }
        if tiled
            && !whole_in_tiles(&single.desc, tier)
            && let Some(size) = tiled_size(host, &single.desc)
        {
            single.size = single.size.max(size);
        }
    }
    let mut shares: Vec<Vec<bool>> = vec![vec![false; ones.len()]; ones.len()];
    for there in by_page.values() {
        for &item in there {
            for &this_item in there {
                shares[item][this_item] = item != this_item;
            }
        }
    }
    let descriptors: Vec<D3D12_RESOURCE_DESC> = ones.iter().map(|one| one.desc).collect();
    let sizes: Vec<u64> = ones.iter().map(|one| one.size).collect();
    let covered: Vec<Vec<bool>> = ones
        .iter()
        .zip(&pages_of)
        .map(|(one, pages)| covered_pages(pages, &one.spans))
        .collect();
    let mut isolated = isolate(&descriptors, &sizes, &pages_of, &covered, &mut shares);
    // Alias-pool overlap guard: two alias-pool members
    // that share a console physical page usually overlap on only part of their bytes,
    // and the title reads retained bytes from the non-overlapping part even across an
    // UNDEFINED barrier. Allowing arbitrary host overlap overwrote those bytes and
    // produced bright red/blue/purple outlines along water edges and silhouettes over
    // water. Limit host overlap to each pair's common console bytes scaled to host size.
    let maximum_overlap: Option<Vec<Vec<u64>>> = alias_overlap_limit().then(|| {
        let spans: Vec<&[Span]> = ones.iter().map(|one| one.spans.as_slice()).collect();
        let common = common_bytes(&spans);
        let mut allowed = vec![vec![0u64; ones.len()]; ones.len()];
        for index in 0..ones.len() {
            for this_index in 0..ones.len() {
                if shares[index][this_index] {
                    allowed[index][this_index] = allowed_overlap(
                        common[index][this_index],
                        ones[index].bytes,
                        ones[index].size,
                        ones[this_index].bytes,
                        ones[this_index].size,
                    );
                }
            }
        }
        allowed
    });
    let heaps_n = if one_heap { 1 } else { 3 };
    let (offsets, positioned, baseline_held, maps) = loop {
        let laid = if tiled {
            let entire: Vec<bool> = ones
                .iter()
                .map(|one| whole_in_tiles(&one.desc, tier))
                .collect();
            let sized: Vec<(u64, u64)> = ones.iter().map(|one| (one.size, one.alignment)).collect();
            let allowance: Vec<Vec<u32>> = match &maximum_overlap {
                Some(allowed) => allowed
                    .iter()
                    .map(|table_row| {
                        table_row
                            .iter()
                            .map(|&this_table_row| {
                                u32::try_from(this_table_row / PAGE as u64).unwrap_or(u32::MAX)
                            })
                            .collect()
                    })
                    .collect(),
                None => vec![vec![u32::MAX; ones.len()]; ones.len()],
            };
            let rules = Tiles {
                whole: &entire,
                pages_of: &pages_of,
                covered: &covered,
                shares: &shares,
                budget: &allowance,
            };
            let (offsets, maps, top) = tile_layout(&sized, &rules);
            let mut positioned: Vec<(u64, u64, usize)> = (0..ones.len())
                .filter(|&index| entire[index])
                .map(|index| (offsets[index], offsets[index] + ones[index].size, index))
                .collect();
            positioned.push((0, top * PAGE as u64, usize::MAX));
            (offsets, vec![positioned], own, maps)
        } else {
            let items: Vec<(u64, u64, usize, usize)> = ones
                .iter()
                .map(|one| (one.size, one.alignment, one.heap, one.address))
                .collect();
            let (offsets, positioned, retained) =
                pack_alias_heaps(&items, &shares, maximum_overlap.as_deref(), heaps_n);
            (offsets, positioned, retained, vec![None; ones.len()])
        };
        let (offsets, maps) = (&laid.0, &laid.3);
        let more = keep_apart(&descriptors, &sizes, &mut shares, |i, j| {
            match (&maps[i], &maps[j]) {
                (Some(left), Some(right)) => partly_shared(left, right),
                (None, None) => partly_placed(
                    (ones[i].heap, offsets[i], sizes[i]),
                    (ones[j].heap, offsets[j], sizes[j]),
                ),
                _ => false,
            }
        });
        if more == 0 {
            break laid;
        }
        isolated += more;
    };
    if isolated != 0 {
        tracing::info!(
            isolated,
            tiled,
            "alias pool: kept partially overlapping cross-format HDR textures apart"
        );
    }
    let tile_maps: Vec<Option<TileMap>> = maps
        .into_iter()
        .enumerate()
        .map(|(index, mapping)| {
            let exact = (0..ones.len()).any(|this_index| {
                shares[index][this_index]
                    && cross_format_hdr(&descriptors[index], &descriptors[this_index])
            });
            mapping.map(|tiles| TileMap {
                tiles: tiles.into(),
                exact,
            })
        })
        .collect();
    let flag_bits: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [
            D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES,
            D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
            D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        ]
    };
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut lifetimes = Vec::new();
    let mut held = 0u64;
    for (index, there) in positioned.iter().enumerate() {
        let top = there
            .iter()
            .map(|this_there| this_there.1)
            .max()
            .unwrap_or(0)
            .max(PAGE as u64)
            .next_multiple_of(PAGE as u64);
        let alignment = there
            .iter()
            .map(|this_there| {
                ones.get(this_there.2)
                    .map_or(PAGE as u64, |one| one.alignment)
            })
            .max()
            .unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: alignment,
            Flags: flag_bits[index],
        };
        let made = commit::retry_d3d12_oom("alias pool heap", desc.SizeInBytes, || {
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: plain creation.
            unsafe { host.device.CreateHeap(&desc, &mut heap) }?;
            heap.ok_or_else(|| windows::core::Error::from(Win32::Foundation::E_OUTOFMEMORY))
        });
        let Ok(heap) = made else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        lifetimes.extend(HeapTag::attach(&heap, desc.SizeInBytes));
        hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        residency::set_heap(&host.device, &heap, Priority::Critical);
        host::name(&heap, || {
            format!(
                "the alias pool {:#x}+{:#x}, heap {index}",
                span.0,
                span.1 - span.0
            )
        });
        held += desc.SizeInBytes;
        heaps.push(heap);
    }
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    let saved_mb = baseline_held.saturating_sub(held) >> 20;
    if hostmem::telemetry_enabled() {
        tracing::info!(
            target: "vram_telemetry",
            own_bytes = own,
            shared_bytes = held,
            heaps = heaps.len(),
            tiled,
            saved_mib = saved_mb,
            members = ones.len(),
            baseline_bytes = baseline_held,
            reason = why,
            "alias_pool_layout: shared backing"
        );
    }
    let places = ones
        .iter()
        .zip(tile_maps)
        .enumerate()
        .map(|(index, (one, tiles))| {
            (
                one.address,
                Place {
                    object: one.member.object,
                    heap: one.heap,
                    offset: offsets[index],
                    desc: one.member.desc,
                    flags: one.desc.Flags,
                    tiles,
                },
            )
        })
        .collect();
    Ok(Layout {
        range: span,
        placement,
        heaps,
        places,
        heap_bytes: held,
        own_bytes: own,
        lifetimes,
    })
}

/// Evaluates one deterministic placement `(order, max_overlap_fit)` for
/// `items = [(size, alignment, heap, tie_key)]` under the strict overlap rule
/// (`i` and `j` may overlap iff `shares[i][j]` and the overlap does not exceed
/// `max_overlap[i][j]` when bounded), returning `(offsets, placed, total_heap_bytes)`.
fn pack_one_order(
    items: &[(u64, u64, usize, usize)],
    shares: &[Vec<bool>],
    maximum_overlap: Option<&[Vec<u64>]>,
    heaps_n: usize,
    order: &[usize],
    maximum_overlap_fit: bool,
) -> (Vec<u64>, Vec<Vec<(u64, u64, usize)>>, u64) {
    let mut positioned: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps_n];
    let mut heap_top: Vec<u64> = vec![0; heaps_n];
    let mut offsets = vec![0u64; items.len()];
    for &item in order {
        let (size, alignment, heap, _) = items[item];
        let there = &mut positioned[heap];
        let current_top = heap_top[heap];
        let location = if !maximum_overlap_fit {
            ends[heap]
                .iter()
                .map(|&finish| finish.next_multiple_of(alignment))
                .find(|&location| {
                    there.iter().all(|&(origin, destination, this_item)| {
                        if destination <= location || origin >= location + size {
                            return true;
                        }
                        if !shares[item][this_item] {
                            return false;
                        }
                        match maximum_overlap {
                            Some(lim) => {
                                destination.min(location + size) - origin.max(location)
                                    <= lim[item][this_item]
                            }
                            None => true,
                        }
                    })
                })
                .unwrap_or(0)
        } else {
            let mut best: Option<(u64, u64, u64)> = None;
            let mut last_at = u64::MAX;
            for &finish in &ends[heap] {
                let location = finish.next_multiple_of(alignment);
                if location == last_at {
                    continue;
                }
                last_at = location;
                let end_at = location + size;
                let mut valid = true;
                let mut overlap = 0u64;
                for &(origin, destination, this_item) in there.iter() {
                    if destination <= location || origin >= end_at {
                        continue;
                    }
                    if !shares[item][this_item] {
                        valid = false;
                        break;
                    }
                    let ov = destination.min(end_at) - origin.max(location);
                    if let Some(lim) = maximum_overlap
                        && ov > lim[item][this_item]
                    {
                        valid = false;
                        break;
                    }
                    overlap += ov;
                }
                if !valid {
                    continue;
                }
                let new_top = current_top.max(end_at);
                let better = match best {
                    None => true,
                    Some((b_top, b_ov, b_at)) => {
                        new_top < b_top
                            || (new_top == b_top
                                && (overlap > b_ov || (overlap == b_ov && location < b_at)))
                    }
                };
                if better {
                    best = Some((new_top, overlap, location));
                }
            }
            best.map_or(0, |(_, _, location)| location)
        };
        offsets[item] = location;
        let finish = location + size;
        there.push((location, finish, item));
        heap_top[heap] = heap_top[heap].max(finish);
        let ends = &mut ends[heap];
        if let Err(spot) = ends.binary_search(&finish) {
            ends.insert(spot, finish);
        }
    }
    let total_bytes: u64 = positioned
        .iter()
        .map(|there| {
            let top = there
                .iter()
                .map(|this_there| this_there.1)
                .max()
                .unwrap_or(0)
                .max(PAGE as u64)
                .next_multiple_of(PAGE as u64);
            let align = there
                .iter()
                .map(|this_there| items[this_there.2].1)
                .max()
                .unwrap_or(PAGE as u64);
            top.next_multiple_of(align)
        })
        .sum();
    (offsets, positioned, total_bytes)
}

/// Packs alias-pool members across several fast deterministic orderings and
/// overlap-fit heuristics, returning the smallest valid layout alongside the
/// original greedy baseline's total byte size.
fn pack_alias_heaps(
    items: &[(u64, u64, usize, usize)],
    shares: &[Vec<bool>],
    maximum_overlap: Option<&[Vec<u64>]>,
    heaps_n: usize,
) -> (Vec<u64>, Vec<Vec<(u64, u64, usize)>>, u64) {
    let item_count = items.len();
    let mut size_order: Vec<usize> = (0..item_count).collect();
    size_order.sort_by_key(|&this_size_order| {
        (Reverse(items[this_size_order].0), items[this_size_order].3)
    });

    let baseline = pack_one_order(items, shares, maximum_overlap, heaps_n, &size_order, false);
    let baseline_bytes = baseline.2;
    if item_count <= 2 {
        return (baseline.0, baseline.1, baseline_bytes);
    }

    let mut conflict_weight = vec![0u64; item_count];
    let mut conflict_degree = vec![0u64; item_count];
    let mut sharing_degree = vec![0usize; item_count];
    for index in 0..item_count {
        let mut cw = 0u64;
        let mut cd = 0u64;
        let mut sd = 0usize;
        for this_index in 0..item_count {
            if index == this_index || items[index].2 != items[this_index].2 {
                continue;
            }
            let can_overlap = shares[index][this_index]
                && maximum_overlap.is_none_or(|lim| lim[index][this_index] > 0);
            if can_overlap {
                sd += 1;
            } else {
                cw = cw.saturating_add(items[this_index].0);
                cd += 1;
            }
        }
        conflict_weight[index] = cw;
        conflict_degree[index] = cd;
        sharing_degree[index] = sd;
    }

    let mut cw_order: Vec<usize> = (0..item_count).collect();
    cw_order.sort_by_key(|&this_cw_order| {
        (
            Reverse(conflict_weight[this_cw_order]),
            Reverse(items[this_cw_order].0),
            items[this_cw_order].3,
        )
    });

    let mut pinned_order: Vec<usize> = (0..item_count).collect();
    pinned_order.sort_by_key(|&this_pinned_order| {
        (
            sharing_degree[this_pinned_order],
            Reverse(items[this_pinned_order].0),
            items[this_pinned_order].3,
        )
    });

    let mut prod_order: Vec<usize> = (0..item_count).collect();
    prod_order.sort_by_key(|&this_prod_order| {
        (
            Reverse(
                items[this_prod_order]
                    .0
                    .saturating_mul(conflict_degree[this_prod_order] + 1),
            ),
            items[this_prod_order].3,
        )
    });

    let mut best = baseline;
    for (order, maximum_ov) in [
        (&size_order, true),
        (&cw_order, false),
        (&cw_order, true),
        (&pinned_order, false),
        (&pinned_order, true),
        (&prod_order, true),
    ] {
        let cand = pack_one_order(items, shares, maximum_overlap, heaps_n, order, maximum_ov);
        if cand.2 < best.2 {
            best = cand;
        }
    }
    (best.0, best.1, baseline_bytes)
}

/// Whether alias-pool host overlaps are bounded to each pair's common console bytes
/// (`VELO_ALIAS_OVERLAP_LIMIT`: unset or anything but `0` is on).
fn alias_overlap_limit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env::var_os("VELO_ALIAS_OVERLAP_LIMIT")
            .is_none_or(|value| value.to_str().map(str::trim) != Some("0"));
        tracing::info!(
            on,
            "alias pool: common-byte overlap limit (VELO_ALIAS_OVERLAP_LIMIT)"
        );
        on
    })
}

/// Maximum host byte overlap allowed between two alias-pool members that share `common`
/// console bytes, scaled to the smaller of each member's host size fraction.
fn allowed_overlap(common: u64, bytes_a: u64, size_a: u64, bytes_b: u64, size_b: u64) -> u64 {
    let scaled = |raw_bytes: u64, size: u64| {
        (common.min(raw_bytes) as u128 * size as u128 / raw_bytes.max(1) as u128) as u64
    };
    scaled(bytes_a, size_a).min(scaled(bytes_b, size_b))
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
fn castable_info(
    host: &Host,
    descriptor: &D3D12_RESOURCE_DESC,
    casts: &[u32],
) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: descriptor.Dimension,
        Alignment: descriptor.Alignment,
        Width: descriptor.Width,
        Height: descriptor.Height,
        DepthOrArraySize: descriptor.DepthOrArraySize,
        MipLevels: descriptor.MipLevels,
        Format: descriptor.Format,
        SampleDesc: descriptor.SampleDesc,
        Layout: descriptor.Layout,
        Flags: descriptor.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts
        .iter()
        .map(|&this_cast| DXGI_FORMAT(this_cast as i32))
        .collect();
    let (total, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let details =
        unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&total), Some(&list), None) };
    (details.SizeInBytes != u64::MAX && details.Alignment != 0)
        .then_some((details.SizeInBytes, details.Alignment))
}

#[derive(Default)]
pub(crate) struct VramSnapshot {
    pub(crate) active_heaps: usize,
    pub(crate) active_bytes: u64,
    pub(crate) replaced_heaps: usize,
    pub(crate) replaced_bytes: u64,
    pub(crate) own_bytes: u64,
    pub(crate) tiled: usize,
    pub(crate) placed: usize,
    pub(crate) own_fallbacks: u64,
}

pub(crate) fn vram_snapshot() -> VramSnapshot {
    let lock_guard = state();
    let mut snapshot = VramSnapshot {
        // A tiled placement failure also reaches REFUSED at its caller.
        own_fallbacks: [LATE, UNLIKE, REFUSED, BUSY, NO_HEAP, REFUSED_RANGE]
            .iter()
            .map(|&item| COUNT[item].load(Relaxed))
            .sum(),
        ..VramSnapshot::default()
    };
    let Some(current_state) = lock_guard.as_ref() else {
        return snapshot;
    };
    for layout in &current_state.layouts {
        snapshot.active_heaps += layout.heaps.len();
        snapshot.active_bytes += layout.heap_bytes;
        snapshot.own_bytes += layout.own_bytes;
        for place in layout.places.values() {
            snapshot.tiled += usize::from(place.tiles.is_some());
            snapshot.placed += usize::from(place.tiles.is_none());
        }
    }
    for replaced in &current_state.replaced {
        snapshot.replaced_heaps += replaced.heaps.len();
        snapshot.replaced_bytes += replaced.heap_bytes;
    }
    for heap in current_state
        .lingering
        .iter()
        .flat_map(|this_lingering| &this_lingering.heaps)
        .filter(|item| item.alive())
    {
        snapshot.replaced_heaps += 1;
        snapshot.replaced_bytes += heap.bytes;
    }
    snapshot
}

#[cfg(test)]
pub(crate) fn same_tiles_for_test(first: usize, second: usize) -> bool {
    state().as_ref().is_some_and(|value| {
        value.layouts.iter().any(|layout| {
            let tiles = |location| {
                layout
                    .places
                    .get(&location)?
                    .tiles
                    .as_ref()
                    .map(|tile| tile.tiles.as_ref())
            };
            matches!((tiles(first), tiles(second)), (Some(a), Some(b)) if !a.is_empty() && a == b)
        })
    })
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |value| value.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused (each expected 0); layouts put off because the \
         pages' table was busy {}, heaps refused {}, reserved copies with more tiles than laid out {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
        c[MORE_TILES],
    );
}

#[cfg(test)]
mod tests {
    use super::{PAGE, allowed_overlap, pack_alias_heaps};

    #[test]
    fn allowed_overlap_scales_common_console_bytes_to_host_size() {
        assert_eq!(
            allowed_overlap(1 << 20, 4 << 20, 4 << 20, 2 << 20, 3 << 20),
            1 << 20
        );
        assert_eq!(allowed_overlap(0, 4 << 20, 4 << 20, 2 << 20, 2 << 20), 0);
        assert_eq!(
            allowed_overlap(2 << 20, 4 << 20, 4 << 20, 2 << 20, 2 << 20),
            2 << 20
        );
    }

    #[test]
    fn multi_order_packer_respects_sharing_alignment_and_beats_or_matches_greedy() {
        let m = PAGE as u64;
        let items = vec![
            (4 * m, m, 0, 0x1000),
            (3 * m, m, 0, 0x2000),
            (3 * m, m, 0, 0x3000),
            (3 * m, m, 0, 0x4000),
            (3 * m, m, 0, 0x5000),
        ];
        let mut shares = vec![vec![false; 5]; 5];
        for (left, right) in [(0, 1), (0, 2), (1, 3), (2, 4), (3, 4)] {
            shares[left][right] = true;
            shares[right][left] = true;
        }
        let (offsets, positioned, baseline) = pack_alias_heaps(&items, &shares, None, 1);
        let packed_top = positioned[0].iter().map(|item| item.1).max().unwrap_or(0);
        assert!(
            packed_top <= baseline,
            "packed {packed_top} exceeded baseline {baseline}"
        );
        for &(a_from, a_to, item) in &positioned[0] {
            assert_eq!(offsets[item], a_from);
            assert_eq!(a_from % items[item].1, 0);
            for &(b_from, b_to, this_item) in &positioned[0] {
                if item != this_item && a_from < b_to && b_from < a_to {
                    assert!(
                        shares[item][this_item],
                        "non-sharing items {item} and {this_item} overlapped"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tiled_tests {
    use super::*;
    use windows::Win32;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_NONE, D3D12_TILED_RESOURCES_TIER_1,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    };

    const T: u64 = PAGE as u64;

    fn xorshift(random_seed: u64) -> impl FnMut(u64) -> u64 {
        let mut random_seed = random_seed;
        move |number: u64| {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed % number
        }
    }

    fn tiles_of_layout(
        sizes: &[(u64, u64)],
        entire: &[bool],
        offsets: &[u64],
        maps: &[Option<Vec<u32>>],
        top: u64,
    ) -> Vec<Vec<usize>> {
        let mut enabled: Vec<Vec<usize>> = vec![Vec::new(); top as usize];
        for index in 0..sizes.len() {
            if entire[index] {
                for this_index in offsets[index] / T..(offsets[index] + sizes[index].0).div_ceil(T)
                {
                    enabled[this_index as usize].push(index);
                }
            } else {
                for &item in maps[index].as_ref().expect("a tiled member's map") {
                    enabled[item as usize].push(index);
                }
            }
        }
        enabled
    }

    fn assert_tiles_shared_only_by_sharers(enabled: &[Vec<usize>], shares: &[Vec<bool>]) {
        for there in enabled {
            for &item in there {
                for &this_item in there {
                    assert!(
                        item == this_item || shares[item][this_item],
                        "members {item} and {this_item} share nothing yet lie on one tile"
                    );
                }
            }
        }
    }

    fn shares_of(pages_of: &[Vec<[usize; 2]>]) -> Vec<Vec<bool>> {
        let n = pages_of.len();
        (0..n)
            .map(|index| {
                (0..n)
                    .map(|this_index| {
                        index != this_index
                            && pages_of[index]
                                .iter()
                                .any(|item| pages_of[this_index].contains(item))
                    })
                    .collect()
            })
            .collect()
    }

    fn covered_all(pages_of: &[Vec<[usize; 2]>]) -> Vec<Vec<bool>> {
        pages_of
            .iter()
            .map(|pages| vec![true; pages.len()])
            .collect()
    }

    fn unbounded(number: usize) -> Vec<Vec<u32>> {
        vec![vec![u32::MAX; number]; number]
    }

    fn layout(
        sizes: &[(u64, u64)],
        entire: &[bool],
        pages_of: &[Vec<[usize; 2]>],
        shares: &[Vec<bool>],
    ) -> (Vec<u64>, Vec<Option<Vec<u32>>>, u64) {
        let (covered, allowance) = (covered_all(pages_of), unbounded(sizes.len()));
        tile_layout(
            sizes,
            &Tiles {
                whole: entire,
                pages_of,
                covered: &covered,
                shares,
                budget: &allowance,
            },
        )
    }

    fn assert_shared_tiles_hold_a_page_all_cover(
        enabled: &[Vec<usize>],
        pages_of: &[Vec<[usize; 2]>],
        covered: &[Vec<bool>],
    ) {
        let covers = |number: usize, p: &[usize; 2]| {
            pages_of[number]
                .iter()
                .zip(&covered[number])
                .any(|(q, &full)| full && q == p)
        };
        for there in enabled.iter().filter(|there| there.len() > 1) {
            assert!(
                pages_of[there[0]]
                    .iter()
                    .any(|item| there.iter().all(|&this_there| covers(this_there, item))),
                "a shared tile holds members with no fully covered common page: {there:?}"
            );
        }
    }

    fn pair_tiles(enabled: &[Vec<usize>], number: usize, this_number: usize) -> u32 {
        enabled
            .iter()
            .filter(|there| there.contains(&number) && there.contains(&this_number))
            .count() as u32
    }

    #[test]
    fn pooled_uav_promotion_requires_a_concrete_clearable_target_and_enabled_switch() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let mut descriptor = texture(DXGI_FORMAT_R8G8B8A8_UNORM, uav);
        descriptor.SampleDesc.Count = 1;
        for format in [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R11G11B10_FLOAT,
            DXGI_FORMAT_R32_UINT,
        ] {
            descriptor.Format = format;
            assert!(clearable_uav_format(&descriptor, true), "{format:?}");
        }
        for format in [
            DXGI_FORMAT_R32_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_D32_FLOAT,
            DXGI_FORMAT_D24_UNORM_S8_UINT,
            DXGI_FORMAT_BC1_UNORM,
            DXGI_FORMAT_BC7_UNORM,
            DXGI_FORMAT_NV12,
            DXGI_FORMAT_R32G32B32_FLOAT,
            DXGI_FORMAT_R10G10B10_XR_BIAS_A2_UNORM,
            DXGI_FORMAT_UNKNOWN,
        ] {
            descriptor.Format = format;
            assert!(!clearable_uav_format(&descriptor, true), "{format:?}");
        }
        descriptor.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        for disabled in ["0", "OFF", " false ", "no"] {
            assert!(!clearable_uav_format(
                &descriptor,
                crate::perf_flags::flag_on_default_on(Some(disabled))
            ));
        }
        descriptor.SampleDesc.Count = 4;
        assert!(!clearable_uav_format(&descriptor, true));
        descriptor.SampleDesc.Count = 1;
        descriptor.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        assert!(!clearable_uav_format(&descriptor, true));
        descriptor.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        descriptor.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | uav;
        assert!(!clearable_uav_format(&descriptor, true));
        descriptor.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | uav;
        assert!(!clearable_uav_format(&descriptor, true));
        descriptor.Flags = D3D12_RESOURCE_FLAG_NONE;
        assert!(!clearable_uav_format(&descriptor, true));
    }

    #[test]
    fn tiled_gate_on_first_by_need_layout_requires_nvidia_and_tier_two() {
        let tier2 = D3D12_TILED_RESOURCES_TIER_2.0;
        let tier3 = D3D12_TILED_RESOURCES_TIER_3.0;
        let tier1 = D3D12_TILED_RESOURCES_TIER_1.0;
        for (allowance, owned) in [(14500, 4277), (11229, 2774)] {
            let reason =
                crate::cardmem::shares_by_need(true, allowance << 20, owned << 20, 0, false)
                    .map(crate::cardmem::ShareNeed::why);
            let first = |vendor, tier| {
                shared_backing(reason, || tiled_gate(true, tier, vendor == 0x10de, false))
            };
            assert_eq!(first(0x10de, tier2).map(|(_, tiled)| tiled), Some(true));
            assert_eq!(first(0x10de, tier3).map(|(_, tiled)| tiled), Some(true));
            assert_eq!(first(0x1002, tier2).map(|(_, tiled)| tiled), Some(false));
            assert_eq!(first(0x8086, tier2).map(|(_, tiled)| tiled), Some(false));
        }
        let flagship = crate::cardmem::shares_by_need(true, 31419 << 20, 8000 << 20, 0, false)
            .map(crate::cardmem::ShareNeed::why);
        assert_eq!(
            shared_backing(flagship, || panic!("an unshared layout cannot tile")),
            None
        );
        assert!(!tiled_gate(false, tier2, true, false));
        assert!(!tiled_gate(true, tier1, true, false));
        assert!(!tiled_gate(true, tier2, true, true));
    }

    #[test]
    fn a_resources_tiles_go_to_the_heap_in_runs() {
        let short = ranges(&[4, 5, 6, 0, 1, 9]);
        assert_eq!(short.starts, [4, 0, 9]);
        assert_eq!(short.counts, [3, 2, 1]);
        for tiles in [
            &[][..],
            &[7, 7],
            &[9, 3, 4, 3, 0, 6, 8, 9, 10],
            &[u32::MAX, 0],
        ] {
            let runs = ranges(tiles);
            assert_eq!(runs.starts.len(), runs.counts.len());
            let mapped: Vec<u32> = runs
                .starts
                .iter()
                .zip(&runs.counts)
                .flat_map(|(&begin, &total)| (0..total).map(move |index| begin + index))
                .collect();
            assert_eq!(mapped, tiles);
        }
    }

    #[test]
    fn tile_batch_reuses_storage_without_carrying_mapped_ranges_into_unmaps() {
        let mut batch = TileRanges::default();
        batch.fill(&[0, 1, 2, 7, 8, 20, 30, 31, 40, 41, 42, 43]);
        assert_eq!(batch.starts, [0, 7, 20, 30, 40]);
        assert_eq!(batch.counts, [3, 2, 1, 2, 4]);
        let (starts, counts) = (batch.starts.as_ptr(), batch.counts.as_ptr());
        batch.fill(&[17, 18]);
        assert_eq!(
            (batch.starts.as_ptr(), batch.counts.as_ptr()),
            (starts, counts)
        );
        assert_eq!(batch.starts, [17]);
        assert_eq!(batch.counts, [2]);
        batch.fill(&[]);
        assert!(batch.starts.is_empty() && batch.counts.is_empty());
    }

    #[test]
    fn a_reserved_texture_is_made_in_tiles_and_a_buffer_as_it_is() {
        let texture = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 65536,
            ..Default::default()
        };
        assert_eq!(
            reserved_desc(&texture).Layout,
            D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE
        );
        assert_eq!(reserved_desc(&texture).Alignment, 0);
        let buffer = buffer_desc(1 << 16);
        assert_eq!(reserved_desc(&buffer).Layout, buffer.Layout);
    }

    #[test]
    fn buffers_depth_and_low_tier_volumes_are_placed_whole_in_the_tile_heap() {
        let tier2 = D3D12_TILED_RESOURCES_TIER_2.0;
        let tier3 = D3D12_TILED_RESOURCES_TIER_3.0;
        let color = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let depth = D3D12_RESOURCE_DESC {
            Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            ..color
        };
        let volume = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            ..color
        };
        assert!(!whole_in_tiles(&color, tier2));
        assert!(whole_in_tiles(&buffer_desc(1 << 20), tier3));
        assert!(whole_in_tiles(&depth, tier3));
        assert!(whole_in_tiles(&volume, tier2));
        assert!(!whole_in_tiles(&volume, tier3));
    }

    #[test]
    fn a_heap_tile_holds_only_members_that_share_a_page() {
        let page = |number: usize| [1, number];
        let sizes = [(2 * T, T), (3 * T, T), (T, T)];
        let entire = [true, false, false];
        let pages_of = vec![vec![page(1), page(2)], vec![page(1)], vec![page(3)]];
        let mut shares = vec![vec![false; 3]; 3];
        shares[0][1] = true;
        shares[1][0] = true;
        let (offsets, maps, top) = layout(&sizes, &entire, &pages_of, &shares);
        assert_eq!(offsets[0], 0);
        assert!(maps[0].is_none());
        assert_eq!(maps[1].as_deref(), Some(&[0, 2, 3][..]));
        assert_eq!(maps[2].as_deref(), Some(&[4][..]));
        assert_eq!(top, 5);
        assert_tiles_shared_only_by_sharers(
            &tiles_of_layout(&sizes, &entire, &offsets, &maps, top),
            &shares,
        );
    }

    #[test]
    fn random_pools_never_put_members_that_share_nothing_on_one_tile() {
        let mut rnd = xorshift(0x2545_f491_4f6c_dd1d);
        for _ in 0..200 {
            let n = 2 + rnd(30) as usize;
            let pool = 4 + rnd(60) as usize;
            let mut sizes = Vec::new();
            let mut entire = Vec::new();
            let mut pages_of: Vec<Vec<[usize; 2]>> = Vec::new();
            for _ in 0..n {
                let mut its: Vec<[usize; 2]> = Vec::new();
                for _ in 0..1 + rnd(8) {
                    let page = [0, rnd(pool as u64) as usize];
                    if !its.contains(&page) {
                        its.push(page);
                    }
                }
                let tiles = (its.len() as u64 + rnd(4)).saturating_sub(1).max(1);
                sizes.push((tiles * T, T << rnd(2)));
                entire.push(rnd(4) == 0);
                pages_of.push(its);
            }
            let shares = shares_of(&pages_of);
            let covered: Vec<Vec<bool>> = pages_of
                .iter()
                .map(|pages| pages.iter().map(|_| rnd(3) != 0).collect())
                .collect();
            let allowance: Vec<Vec<u32>> = (0..n)
                .map(|_| (0..n).map(|_| rnd(4) as u32).collect())
                .collect();
            let allowance: Vec<Vec<u32>> = (0..n)
                .map(|index| {
                    (0..n)
                        .map(|this_index| allowance[index.min(this_index)][index.max(this_index)])
                        .collect()
                })
                .collect();
            let rules = Tiles {
                whole: &entire,
                pages_of: &pages_of,
                covered: &covered,
                shares: &shares,
                budget: &allowance,
            };
            let (offsets, maps, top) = tile_layout(&sizes, &rules);
            for index in 0..n {
                if entire[index] {
                    assert!(maps[index].is_none());
                    assert_eq!(offsets[index] % sizes[index].1, 0);
                } else {
                    let mapping = maps[index].as_ref().expect("a tiled member's map");
                    assert_eq!(mapping.len() as u64, sizes[index].0 / T);
                    let mut visited = mapping.clone();
                    visited.sort_unstable();
                    visited.dedup();
                    assert_eq!(visited.len(), mapping.len());
                }
            }
            let enabled = tiles_of_layout(&sizes, &entire, &offsets, &maps, top);
            assert_tiles_shared_only_by_sharers(&enabled, &shares);
            assert_shared_tiles_hold_a_page_all_cover(&enabled, &pages_of, &covered);
            for index in 0..n {
                for this_index in (index + 1)..n {
                    assert!(
                        pair_tiles(&enabled, index, this_index) <= allowance[index][this_index],
                        "members {index} and {this_index} share more tiles than their bytes allow"
                    );
                }
            }
        }
    }

    #[test]
    fn overflow_tiles_never_alias_and_a_whole_member_joins_only_its_own_page() {
        let page = |number: usize| [1, number];
        let sizes = [(2 * T, T), (3 * T, T), (T, T), (2 * T, T)];
        let entire = [true, false, false, true];
        let pages_of = vec![
            vec![page(1), page(2)],
            vec![page(1)],
            vec![page(3)],
            vec![page(2), page(1)],
        ];
        let shares = shares_of(&pages_of);
        let (offsets, maps, top) = layout(&sizes, &entire, &pages_of, &shares);
        assert_eq!(offsets[0], 0);
        assert_eq!(
            offsets[3], T,
            "a whole member lands only where its own pages are"
        );
        let mapping = maps[1].as_ref().expect("member 1's map");
        assert_eq!(mapping[0], 0);
        assert!(
            mapping[1..].iter().all(|&item| item >= 3),
            "overflow tiles are fresh: {mapping:?}"
        );
        let enabled = tiles_of_layout(&sizes, &entire, &offsets, &maps, top);
        assert_eq!(enabled[1], [0, 3]);
        assert_eq!(enabled[2], [3]);
        assert_shared_tiles_hold_a_page_all_cover(&enabled, &pages_of, &covered_all(&pages_of));
        assert_eq!(top, 6);
    }

    #[test]
    fn members_on_disjoint_bytes_of_one_page_never_share_its_tile() {
        let p = [4, 9];
        let half = PAGE / 2;
        let spans: [Vec<Span>; 2] = [vec![(p, 0, half)], vec![(p, half, PAGE)]];
        let pages_of = vec![vec![p], vec![p]];
        let shares = shares_of(&pages_of);
        assert!(shares[0][1], "both lie on one page");
        let covered: Vec<Vec<bool>> = pages_of
            .iter()
            .zip(&spans)
            .map(|(pages, its)| covered_pages(pages, its))
            .collect();
        assert_eq!(covered, [[false], [false]]);
        let common = common_bytes(&[&spans[0], &spans[1]]);
        assert_eq!(common[0][1], 0);
        let allowed = allowed_overlap(common[0][1], half as u64, T, half as u64, T);
        let allowance = vec![vec![0, (allowed / T) as u32], vec![(allowed / T) as u32, 0]];
        let sizes = [(T, T), (T, T)];
        for (covered, allowance) in [
            (covered.clone(), allowance.clone()),
            (covered_all(&pages_of), allowance),
            (covered, unbounded(2)),
        ] {
            let rules = Tiles {
                whole: &[false, false],
                pages_of: &pages_of,
                covered: &covered,
                shares: &shares,
                budget: &allowance,
            };
            let (_, maps, top) = tile_layout(&sizes, &rules);
            assert_ne!(
                maps[0], maps[1],
                "disjoint bytes of one page got one host tile"
            );
            assert_eq!(top, 2);
        }
        let full: [Vec<Span>; 2] = [vec![(p, 0, PAGE)], vec![(p, 0, PAGE)]];
        let covered: Vec<Vec<bool>> = pages_of
            .iter()
            .zip(&full)
            .map(|(pages, its)| covered_pages(pages, its))
            .collect();
        let common = common_bytes(&[&full[0], &full[1]]);
        let both = (allowed_overlap(common[0][1], T, T, T, T) / T) as u32;
        let allowance = vec![vec![0, both], vec![both, 0]];
        let rules = Tiles {
            whole: &[false, false],
            pages_of: &pages_of,
            covered: &covered,
            shares: &shares,
            budget: &allowance,
        };
        let (_, maps, top) = tile_layout(&sizes, &rules);
        assert_eq!(
            (maps[0].as_deref(), maps[1].as_deref(), top),
            (Some(&[0][..]), Some(&[0][..]), 1)
        );
    }

    #[test]
    fn detached_tiled_partner_gets_disjoint_tiles_when_shares_cleared() {
        let sizes = [(4 * T, T), (2 * T, T)];
        let entire = [false, false];
        let pages_of = vec![vec![[0, 0], [0, 1], [0, 2], [0, 3]], Vec::new()];
        let shares = vec![vec![false; 2]; 2];
        let (_, maps, top) = layout(&sizes, &entire, &pages_of, &shares);
        let mapping = maps[0].as_ref().expect("a's map");
        let this_map = maps[1].as_ref().expect("b's map");
        assert_eq!((mapping.len(), this_map.len()), (4, 2));
        assert!(
            this_map.iter().all(|item| !mapping.contains(item)),
            "incompatible pair must not share tiles: {mapping:?} vs {this_map:?}"
        );
        assert_eq!(top, 6);
    }

    fn texture(
        format: Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        flag_bits: Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: format,
            Flags: flag_bits,
            ..Default::default()
        }
    }

    #[test]
    fn only_cross_format_writable_hdr_2d_pairs_are_kept_from_partial_overlap() {
        let storage = texture(
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        );
        let target = texture(
            DXGI_FORMAT_R11G11B10_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let hdr16 = texture(
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        assert!(cross_format_hdr(&storage, &target) && cross_format_hdr(&target, &storage));
        assert!(cross_format_hdr(&hdr16, &target));
        assert!(!cross_format_hdr(&hdr16, &hdr16));
        let volume = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            ..target
        };
        let d3_d12_resource_desc = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_R8_UNORM,
            ..target
        };
        let sampled = D3D12_RESOURCE_DESC {
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..target
        };
        for another in [d3_d12_resource_desc, sampled, volume] {
            assert!(!cross_format_hdr(&hdr16, &another) && !cross_format_hdr(&another, &hdr16));
        }
    }

    #[test]
    fn a_full_overlap_is_the_same_whole_pages_in_the_same_order_over_as_many_host_tiles() {
        let cover = |pages: &'static [[usize; 2]], covered: &'static [bool], host: u64| Cover {
            pages,
            covered,
            host,
        };
        let both = cover(&[[0, 0], [0, 1]], &[true, true], 2 * T);
        assert!(fully_overlapping(
            &both,
            &cover(&[[0, 0], [0, 1]], &[true, true], 2 * T)
        ));
        assert!(
            !fully_overlapping(&both, &cover(&[[0, 1], [0, 0]], &[true, true], 2 * T)),
            "another page order"
        );
        assert!(
            !fully_overlapping(&both, &cover(&[[0, 0], [0, 1]], &[true, false], 2 * T)),
            "a half page"
        );
        assert!(!fully_overlapping(
            &cover(&[[0, 0], [0, 1]], &[true, false], 2 * T),
            &both
        ));
        assert!(
            !fully_overlapping(&both, &cover(&[[0, 0], [0, 1]], &[true, true], 3 * T)),
            "a host tile past the pages"
        );
        assert!(!fully_overlapping(
            &cover(&[[0, 0], [0, 1]], &[true, true], 3 * T),
            &cover(&[[0, 0], [0, 1]], &[true, true], 3 * T)
        ));
        assert!(!fully_overlapping(&both, &cover(&[[0, 0]], &[true], T)));
    }

    #[test]
    fn a_half_page_each_way_keeps_cross_format_hdr_members_from_every_tile() {
        let descriptors = vec![
            rw_texture(DXGI_FORMAT_R16G16B16A16_FLOAT),
            rw_texture(DXGI_FORMAT_R11G11B10_FLOAT),
        ];
        let half = PAGE / 2;
        let (p0, p1) = ([5, 0], [5, 1]);
        let spans: [Vec<Span>; 2] = [
            vec![(p0, 0, PAGE), (p1, 0, half)],
            vec![(p1, half, PAGE), (p0, 0, PAGE)],
        ];
        let pages_of = vec![vec![p0, p1], vec![p1, p0]];
        let covered: Vec<Vec<bool>> = pages_of
            .iter()
            .zip(&spans)
            .map(|(pages, its)| covered_pages(pages, its))
            .collect();
        assert_eq!(covered, vec![vec![true, false], vec![false, true]]);
        let sizes = vec![2 * T, 2 * T];
        let mut shares = shares_of(&pages_of);
        assert!(shares[0][1]);
        assert_eq!(
            isolate(&descriptors, &sizes, &pages_of, &covered, &mut shares),
            1
        );
        assert!(!shares[0][1] && !shares[1][0]);
        let sized: Vec<(u64, u64)> = sizes.iter().map(|&size| (size, T)).collect();
        let rules = Tiles {
            whole: &[false, false],
            pages_of: &pages_of,
            covered: &covered,
            shares: &shares,
            budget: &unbounded(2),
        };
        let (_, maps, top) = tile_layout(&sized, &rules);
        let (left, right) = (maps[0].clone().expect("map"), maps[1].clone().expect("map"));
        assert_eq!(
            left.iter().filter(|item| right.contains(item)).count(),
            0,
            "shared tiles: {left:?} {right:?}"
        );
        assert_eq!(top, 4);
    }

    #[test]
    fn a_layout_that_splits_an_exact_hdr_pair_keeps_it_apart() {
        let descriptors = vec![
            texture(
                DXGI_FORMAT_R8_UNORM,
                D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ),
            rw_texture(DXGI_FORMAT_R16G16B16A16_FLOAT),
            rw_texture(DXGI_FORMAT_R11G11B10_FLOAT),
        ];
        let (r8, left, right) = (0, 1, 2);
        let pages_of = vec![vec![[6, 0]], vec![[6, 0], [6, 1]], vec![[6, 0], [6, 1]]];
        let sizes = vec![T, 2 * T, 2 * T];
        let covered = covered_all(&pages_of);
        let mut shares = shares_of(&pages_of);
        assert_eq!(
            isolate(&descriptors, &sizes, &pages_of, &covered, &mut shares),
            0,
            "the same whole pages over as many tiles"
        );
        shares[r8][left] = false;
        shares[left][r8] = false;
        let sized: Vec<(u64, u64)> = sizes.iter().map(|&size| (size, T)).collect();
        let allowance = unbounded(3);
        let rules = Tiles {
            whole: &[false; 3],
            pages_of: &pages_of,
            covered: &covered,
            shares: &shares,
            budget: &allowance,
        };
        let (_, maps, _) = tile_layout(&sized, &rules);
        let mapping = |number: usize| maps[number].clone().expect("map");
        assert!(
            partly_shared(&mapping(left), &mapping(right)),
            "B takes R8's tile for the first page: {:?} {:?}",
            mapping(left),
            mapping(right)
        );
        let partial = |number: usize, this_number: usize| {
            partly_shared(&mapping(number), &mapping(this_number))
        };
        assert_eq!(keep_apart(&descriptors, &sizes, &mut shares, partial), 1);
        assert!(!shares[left][right] && !shares[right][left]);
        let rules = Tiles {
            whole: &[false; 3],
            pages_of: &pages_of,
            covered: &covered,
            shares: &shares,
            budget: &allowance,
        };
        let (_, maps, _) = tile_layout(&sized, &rules);
        let (ma, megabytes) = (
            maps[left].clone().expect("map"),
            maps[right].clone().expect("map"),
        );
        assert!(
            ma.iter().all(|item| !megabytes.contains(item)),
            "{ma:?} {megabytes:?}"
        );
        assert_eq!(
            keep_apart(&descriptors, &sizes, &mut shares, |i, j| partly_shared(
                maps[i].as_ref().unwrap(),
                maps[j].as_ref().unwrap()
            )),
            0
        );
        assert!(partly_placed((0, 0, 2 * T), (0, T, 2 * T)));
        assert!(
            !partly_placed((0, 0, 2 * T), (0, 0, 2 * T)),
            "the same bytes alias whole"
        );
        assert!(!partly_placed((0, 0, 2 * T), (0, 2 * T, 2 * T)));
        assert!(!partly_placed((0, 0, 2 * T), (1, T, 2 * T)), "another heap");
    }

    #[test]
    fn an_exact_tile_map_takes_only_its_own_count() {
        let tiles: Arc<[u32]> = vec![4, 5, 6].into();
        let loose = TileMap {
            tiles: tiles.clone(),
            exact: false,
        };
        let exact = TileMap { tiles, exact: true };
        assert!(!loose.takes(0) && loose.takes(2) && loose.takes(3) && !loose.takes(4));
        assert!(!exact.takes(0) && !exact.takes(2) && exact.takes(3) && !exact.takes(4));
    }

    struct Pool {
        descs: Vec<D3D12_RESOURCE_DESC>,
        sizes: Vec<u64>,
        pages_of: Vec<Vec<[usize; 2]>>,
    }

    const HDR16: usize = 0;
    const HDR11: usize = 1;
    const SAME16: usize = 2;
    const MASK: usize = 3;

    fn hdr_pool() -> Pool {
        let rw =
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let pages = |origin: usize, destination: usize| {
            (origin..destination)
                .map(|index| [0, index])
                .collect::<Vec<_>>()
        };
        Pool {
            descs: vec![
                texture(DXGI_FORMAT_R16G16B16A16_FLOAT, rw),
                texture(DXGI_FORMAT_R11G11B10_FLOAT, rw),
                texture(DXGI_FORMAT_R16G16B16A16_FLOAT, rw),
                texture(
                    DXGI_FORMAT_R8_UNORM,
                    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ),
            ],
            sizes: vec![4 * T, 2 * T, 4 * T, 2 * T],
            pages_of: vec![pages(0, 4), pages(2, 4), pages(0, 4), pages(0, 2)],
        }
    }

    fn overlap(first: (u64, u64), second: (u64, u64)) -> bool {
        first.0 < second.1 && second.0 < first.1
    }

    #[test]
    fn hdr_cross_format_rw_pairs_never_partly_overlap_in_the_placed_packer() {
        let Pool {
            descs: descriptors,
            sizes,
            pages_of,
        } = hdr_pool();
        let mut shares = shares_of(&pages_of);
        assert!(shares[HDR16][HDR11] && shares[SAME16][HDR11]);
        assert_eq!(
            isolate(
                &descriptors,
                &sizes,
                &pages_of,
                &covered_all(&pages_of),
                &mut shares
            ),
            1
        );
        assert!(!shares[HDR16][HDR11] && !shares[HDR11][HDR16] && !shares[SAME16][HDR11]);
        assert!(shares[HDR16][SAME16] && shares[HDR16][MASK]);
        assert_eq!(pages_of[HDR11].len(), 2);
        let items: Vec<(u64, u64, usize, usize)> = sizes
            .iter()
            .enumerate()
            .map(|(index, &size)| (size, T, 0, index))
            .collect();
        for limit in [None, Some(vec![vec![u64::MAX; 4]; 4])] {
            let (offsets, _, _) = pack_alias_heaps(&items, &shares, limit.as_deref(), 1);
            let span = |number: usize| (offsets[number], offsets[number] + sizes[number]);
            assert!(!overlap(span(HDR16), span(HDR11)));
            assert!(!overlap(span(SAME16), span(HDR11)));
            assert!(
                overlap(span(HDR16), span(SAME16)),
                "an exact-match pair still aliases"
            );
            assert!(
                overlap(span(HDR16), span(MASK)),
                "a non-HDR pair still aliases"
            );
        }
    }

    #[test]
    fn hdr_cross_format_rw_pairs_never_partly_overlap_in_the_tiled_packer() {
        let Pool {
            descs: descriptors,
            sizes,
            pages_of,
        } = hdr_pool();
        let mut shares = shares_of(&pages_of);
        assert_eq!(
            isolate(
                &descriptors,
                &sizes,
                &pages_of,
                &covered_all(&pages_of),
                &mut shares
            ),
            1
        );
        assert_eq!(pages_of[HDR11].len(), 2);
        let sized: Vec<(u64, u64)> = sizes.iter().map(|&size| (size, T)).collect();
        let entire = [false; 4];
        let (offsets, maps, top) = layout(&sized, &entire, &pages_of, &shares);
        let mapping = |number: usize| maps[number].clone().expect("a tiled member's map");
        assert!(
            mapping(HDR11)
                .iter()
                .all(|item| !mapping(HDR16).contains(item) && !mapping(SAME16).contains(item))
        );
        assert_eq!(
            mapping(HDR16),
            mapping(SAME16),
            "an exact-match pair still aliases"
        );
        assert!(
            mapping(MASK)
                .iter()
                .all(|item| mapping(HDR16).contains(item)),
            "a non-HDR pair still aliases"
        );
        assert_eq!(top, 6);
        assert_tiles_shared_only_by_sharers(
            &tiles_of_layout(&sized, &entire, &offsets, &maps, top),
            &shares,
        );
    }

    fn rw_texture(format: Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> D3D12_RESOURCE_DESC {
        texture(
            format,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )
    }

    #[test]
    fn two_hdr_members_kept_from_a_third_never_share_tiles_with_each_other() {
        let (left, right, c) = (0, 1, 2);
        let descriptors = vec![
            rw_texture(DXGI_FORMAT_R32G32B32A32_FLOAT),
            rw_texture(DXGI_FORMAT_R16G16B16A16_FLOAT),
            rw_texture(DXGI_FORMAT_R11G11B10_FLOAT),
        ];
        let page = |number: usize| [2, number];
        let pages_of = vec![
            vec![page(0), page(1), page(2), page(3)],
            vec![page(1), page(2)],
            vec![page(1), page(2)],
        ];
        let sizes = vec![4 * T, 2 * T, 2 * T];
        let mut shares = shares_of(&pages_of);
        assert!(shares[right][c]);
        assert_eq!(
            isolate(
                &descriptors,
                &sizes,
                &pages_of,
                &covered_all(&pages_of),
                &mut shares
            ),
            2
        );
        assert_eq!(
            pages_of[right].len(),
            2,
            "the console pages stay as the title gave them"
        );
        assert!(!shares[left][right] && !shares[left][c] && !shares[right][c]);
        let sized: Vec<(u64, u64)> = sizes.iter().map(|&size| (size, T)).collect();
        let entire = [false; 3];
        let (offsets, maps, top) = layout(&sized, &entire, &pages_of, &shares);
        let mapping = |number: usize| maps[number].clone().expect("a tiled member's map");
        assert!(
            mapping(right).iter().all(|item| !mapping(c).contains(item)),
            "B and C share tiles: {:?} {:?}",
            mapping(right),
            mapping(c)
        );
        assert!(
            mapping(right)
                .iter()
                .chain(&mapping(c))
                .all(|item| !mapping(left).contains(item))
        );
        assert_eq!(top, 8);
        assert_tiles_shared_only_by_sharers(
            &tiles_of_layout(&sized, &entire, &offsets, &maps, top),
            &shares,
        );
    }

    #[test]
    fn equal_console_pages_over_unequal_host_tiles_keep_hdr_members_apart() {
        let descriptors = vec![
            rw_texture(DXGI_FORMAT_R16G16B16A16_FLOAT),
            rw_texture(DXGI_FORMAT_R11G11B10_FLOAT),
        ];
        let pages_of = vec![vec![[3, 0], [3, 1]], vec![[3, 0], [3, 1]]];
        let mut shares = shares_of(&pages_of);
        assert_eq!(
            isolate(
                &descriptors,
                &[2 * T, 2 * T],
                &pages_of,
                &covered_all(&pages_of),
                &mut shares
            ),
            0,
            "equal pages and tiles alias"
        );
        assert!(shares[0][1]);
        let sizes = vec![2 * T, 3 * T];
        assert_eq!(
            isolate(
                &descriptors,
                &sizes,
                &pages_of,
                &covered_all(&pages_of),
                &mut shares
            ),
            1
        );
        assert!(!shares[0][1] && !shares[1][0]);
        let sized: Vec<(u64, u64)> = sizes.iter().map(|&size| (size, T)).collect();
        let (_, maps, top) = layout(&sized, &[false, false], &pages_of, &shares);
        let (m0, m1) = (maps[0].clone().expect("map"), maps[1].clone().expect("map"));
        assert!(m0.iter().all(|item| !m1.contains(item)), "{m0:?} {m1:?}");
        assert_eq!(top, 5);
    }

    fn series_s_manifest() -> (Vec<(u64, u64)>, Vec<bool>, Vec<Vec<[usize; 2]>>) {
        const REGIONS: usize = 28;
        const REGION_PAGES: usize = 205;
        let mut rnd = xorshift(0x5e71_e5_0644);
        let mut sizes = Vec::new();
        let mut entire = Vec::new();
        let mut pages_of = Vec::new();
        for index in 0..644usize {
            let length = 8 + rnd(48) as usize;
            let begin =
                (index % REGIONS) * REGION_PAGES + rnd((REGION_PAGES - length) as u64) as usize;
            let mut its: Vec<[usize; 2]> = (begin..begin + length)
                .map(|this_index| [7, this_index])
                .collect();
            let cut = rnd(length as u64) as usize;
            its.rotate_left(cut);
            let extra = u64::from(index % 8 == 0);
            sizes.push(((length as u64 + extra) * T, T));
            entire.push(index % 16 == 0);
            pages_of.push(its);
        }
        (sizes, entire, pages_of)
    }

    #[test]
    fn a_644_member_series_s_manifest_packs_under_400_mb_in_tiles() {
        let (sizes, entire, pages_of) = series_s_manifest();
        let owned: u64 = sizes.iter().map(|size| size.0).sum();
        assert!(
            owned >= 1_057 << 20,
            "the manifest holds {} MB with memory of its own each",
            owned >> 20
        );
        let shares = shares_of(&pages_of);
        let (offsets, maps, top) = layout(&sizes, &entire, &pages_of, &shares);
        let retained = top * T;
        assert!(
            retained < 400 << 20,
            "644 members took {} MB of tiles",
            retained >> 20
        );
        assert_tiles_shared_only_by_sharers(
            &tiles_of_layout(&sizes, &entire, &offsets, &maps, top),
            &shares,
        );
        for (index, mapping) in maps.iter().enumerate() {
            if let Some(mapping) = mapping {
                assert_eq!(mapping.len() as u64, sizes[index].0 / T);
            }
        }
    }
}

#[cfg(test)]
mod tiled_hardware_tests {
    use super::*;
    use crate::host;
    use crate::host::Host;
    use std::env;
    use std::mem;
    use std::mem::ManuallyDrop;
    use std::process::Command;
    use std::ptr;
    use std::slice;
    use velo_core::logging;
    use windows::Win32;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

    const CHILD: &str = "VELO_TEST_POOLHEAP_TILED_CHILD";
    const SIDE: u32 = 256;

    fn run_in_child(test: &str, debug: bool) -> bool {
        if env::var(CHILD).as_deref() == Ok(test) {
            return false;
        }
        let name = format!("poolheap::tiled_hardware_tests::{test}");
        let status = Command::new(env::current_exe().expect("test executable"))
            .args([
                "--exact",
                &name,
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, test)
            .env("VELO_D3D12_DEBUG", if debug { "1" } else { "0" })
            .status()
            .expect("tiled alias pool test child");
        assert!(
            status.success(),
            "tiled alias pool test child: {test}: {status}"
        );
        true
    }

    fn graphics_queue(host: &Host) -> ID3D12CommandQueue {
        let mut queue = None;
        host.tiles_send(false, |q| queue = Some(q.clone()));
        queue.expect("the host's graphics queue")
    }

    fn finish(host: &Host, queue: &ID3D12CommandQueue) {
        unsafe {
            let finished: ID3D12Fence = host
                .device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("CreateFence");
            queue.Signal(&finished, 1).expect("Signal");
            let event = CreateEventW(None, false, false, None).expect("CreateEventW");
            finished
                .SetEventOnCompletion(1, event)
                .expect("SetEventOnCompletion");
            let waited = WaitForSingleObject(event, 10_000);
            let _ = CloseHandle(event);
            assert_eq!(
                waited,
                Win32::Foundation::WAIT_OBJECT_0,
                "the queue never finished"
            );
        }
    }

    fn transition(
        resource: &ID3D12Resource,
        earlier: D3D12_RESOURCE_STATES,
        later: D3D12_RESOURCE_STATES,
    ) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: unsafe { mem::transmute_copy(resource) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: earlier,
                    StateAfter: later,
                }),
            },
        }
    }

    fn aliasing(earlier: &ID3D12Resource, later: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: unsafe { mem::transmute_copy(earlier) },
                    pResourceAfter: unsafe { mem::transmute_copy(later) },
                }),
            },
        }
    }

    #[test]
    #[ignore = "requires D3D12 with tiled resources tier 2 and the debug layer"]
    fn d3d12_tiled_alias_pool_maps_discards_and_reads_zero_under_debug_layer() {
        check_tiled_alias_pool(
            "d3d12_tiled_alias_pool_maps_discards_and_reads_zero_under_debug_layer",
            true,
        );
    }

    #[test]
    #[ignore = "requires D3D12 hardware with tiled resources tier 2"]
    fn d3d12_tiled_alias_pool_maps_discards_and_reads_zero_on_hardware() {
        check_tiled_alias_pool(
            "d3d12_tiled_alias_pool_maps_discards_and_reads_zero_on_hardware",
            false,
        );
    }

    fn check_tiled_alias_pool(test: &str, debug: bool) {
        if run_in_child(test, debug) {
            return;
        }
        logging::init();
        let host = host::host().expect("D3D12 device");
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut options).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
            )
        }
        .expect("D3D12 options");
        assert!(
            options.TiledResourcesTier.0 >= D3D12_TILED_RESOURCES_TIER_2.0,
            "the tiled lane needs tiled resources tier 2, the adapter has {}",
            options.TiledResourcesTier.0
        );
        if debug {
            assert!(
                host.debug_layer(),
                "the tiled lane needs the D3D12 debug layer's info queue (VELO_D3D12_DEBUG=1)"
            );
        }
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(SIDE),
            Height: SIDE,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let heap: ID3D12Heap = unsafe {
            let mut heap = None;
            host.device
                .CreateHeap(
                    &D3D12_HEAP_DESC {
                        SizeInBytes: 8 * PAGE as u64,
                        Properties: D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_DEFAULT,
                            ..Default::default()
                        },
                        Alignment: PAGE as u64,
                        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES,
                    },
                    &mut heap,
                )
                .expect("CreateHeap");
            heap.expect("heap")
        };
        let device: ID3D12Device10 = host
            .device
            .cast()
            .expect("ID3D12Device10 for reserved textures");
        let reserved = || -> ID3D12Resource {
            let mut created = None;
            unsafe {
                device
                    .CreateReservedResource2(
                        &reserved_desc(&descriptor),
                        D3D12_BARRIER_LAYOUT_COMMON,
                        None,
                        None::<&ID3D12ProtectedResourceSession>,
                        None,
                        &mut created,
                    )
                    .expect("CreateReservedResource2");
            }
            created.expect("reserved texture")
        };
        let (first, second) = (reserved(), reserved());
        let tiles = TileMap {
            tiles: vec![6, 7, 2, 3].into(),
            exact: false,
        };
        assert!(map(&first, &heap, &tiles));
        assert!(map(&second, &heap, &tiles));
        assert!(pooled(&first) && pooled(&second));
        assert_eq!(heap_of(&first), heap_of(&second));
        send(host);
        assert!(
            MAPPINGS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_empty()
        );
        let queue = graphics_queue(host);
        let rtvs: ID3D12DescriptorHeap = unsafe {
            host.device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 2,
                    ..Default::default()
                })
        }
        .expect("CreateDescriptorHeap");
        let stride = unsafe {
            host.device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)
        } as usize;
        let begin = unsafe { rtvs.GetCPUDescriptorHandleForHeapStart() };
        let rtv = |number: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: begin.ptr + number * stride,
        };
        unsafe {
            host.device.CreateRenderTargetView(&first, None, rtv(0));
            host.device.CreateRenderTargetView(&second, None, rtv(1));
        }
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        unsafe {
            host.device.GetCopyableFootprints(
                &descriptor,
                0,
                1,
                0,
                Some(&mut footprint),
                None,
                None,
                Some(&mut total),
            )
        };
        let readback = || -> ID3D12Resource {
            unsafe {
                let mut created = None;
                host.device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES {
                            Type: D3D12_HEAP_TYPE_READBACK,
                            ..Default::default()
                        },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: total,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC {
                                Count: 1,
                                Quality: 0,
                            },
                            Layout: Win32::Graphics::Direct3D12::D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut created,
                    )
                    .expect("readback buffer");
                created.expect("readback")
            }
        };
        let (painted, zeroed) = (readback(), readback());
        let in_flight = unsafe {
            let allocator: ID3D12CommandAllocator = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator");
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
                .expect("CreateCommandList");
            let destination = |buffer: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            let origin = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.ResourceBarrier(&[transition(
                &first,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            list.ClearRenderTargetView(rtv(0), &[1.0, 0.5, 0.25, 1.0], None);
            list.ResourceBarrier(&[transition(
                &first,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyTextureRegion(&destination(&painted), 0, 0, 0, &origin(&first), None);
            list.ResourceBarrier(&[aliasing(&first, &second)]);
            list.ResourceBarrier(&[transition(
                &second,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            list.DiscardResource(&second, None);
            list.ClearRenderTargetView(rtv(1), &[0.0; 4], None);
            list.ResourceBarrier(&[transition(
                &second,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyTextureRegion(&destination(&zeroed), 0, 0, 0, &origin(&second), None);
            list.Close().expect("Close");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("command list"))]);
            (allocator, list)
        };
        finish(host, &queue);
        drop(in_flight);
        unsafe { host.device.GetDeviceRemovedReason() }.expect("device removed");
        let read = |readback: &ID3D12Resource| unsafe {
            let mut location = ptr::null_mut();
            readback.Map(0, None, Some(&mut location)).expect("Map");
            let table_rows = footprint.Footprint.RowPitch as usize;
            let row_bytes = SIDE as usize * 4;
            let base = location.cast::<u8>();
            let raw_bytes: Vec<u8> = (0..SIDE as usize)
                .flat_map(|index| {
                    slice::from_raw_parts(base.add(index * table_rows), row_bytes).to_vec()
                })
                .collect();
            readback.Unmap(0, None);
            raw_bytes
        };
        let first_bytes = read(&painted);
        let texel = [
            first_bytes[0],
            first_bytes[1],
            first_bytes[2],
            first_bytes[3],
        ];
        assert_eq!(
            (texel[0], texel[3]),
            (255, 255),
            "the painted alias reads back its clear through the mapped tiles: {texel:?}"
        );
        assert!(
            (127..=128).contains(&texel[1]) && (63..=64).contains(&texel[2]),
            "{texel:?}"
        );
        assert!(
            first_bytes.chunks_exact(4).all(|chunk| chunk == texel),
            "every texel of the mapped alias holds the clear"
        );
        assert!(
            read(&zeroed).iter().all(|&item| item == 0),
            "the discarded and zero-filled alias read back non-zero"
        );
        assert_eq!(
            host.log_messages(),
            None,
            "the D3D12 debug layer reported an error"
        );
    }

    #[test]
    fn rr_guide_targets_are_exempt_from_shared_pool_only_when_rr_enabled() {
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_SAMPLE_DESC,
        };
        let rt_descriptor = |format, width, height, flag_bits| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: flag_bits,
            ..Default::default()
        };
        let guide_unorm = rt_descriptor(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            2224,
            1248,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let guide_srgb = rt_descriptor(
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            1712,
            960,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let guide_typeless = rt_descriptor(
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            1712,
            960,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let motion_rg16f = rt_descriptor(
            DXGI_FORMAT_R16G16_FLOAT,
            2224,
            1248,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let depth = rt_descriptor(
            DXGI_FORMAT_D32_FLOAT,
            2224,
            1248,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        );
        let tiny_rt = rt_descriptor(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            256,
            256,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let uav_only = rt_descriptor(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            2224,
            1248,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        );

        // When RR is enabled: full-res RGBA8 RT guide targets are exempted so pooled == false.
        assert!(exempt_from_pool(0x1000, &guide_unorm, true));
        assert!(exempt_from_pool(0x1000, &guide_srgb, true));
        assert!(exempt_from_pool(0x1000, &guide_typeless, true));
        // Non-guide members stay eligible for shared alias-pool packing.
        assert!(!exempt_from_pool(0x1000, &motion_rg16f, true));
        assert!(!exempt_from_pool(0x1000, &depth, true));
        assert!(!exempt_from_pool(0x1000, &tiny_rt, true));
        assert!(!exempt_from_pool(0x1000, &uav_only, true));
        // When RR is disabled (DLSS-SR / FSR / XeSS / Own): zero exemptions.
        assert!(!exempt_from_pool(0x1000, &guide_unorm, false));
        assert!(!exempt_from_pool(0x1000, &guide_srgb, false));
        assert!(!exempt_from_pool(0x1000, &guide_typeless, false));

        // Live SR->RR toggle safety: when rr_capable() is true (even if booted in SR), full-res RGBA8 RT targets
        // remain unpooled before gbuffer::guide_slot has even registered them.
        crate::dlss::ask_upscaler(Some(crate::dlss::DLSS_RR));
        assert!(crate::dlss::rr_capable());
        assert!(exempt_from_pool(
            0x9999,
            &guide_unorm,
            crate::dlss::rr_capable()
        ));
        crate::dlss::ask_upscaler(None);
    }
}
