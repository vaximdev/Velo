//! Host copies of the title's textures beside the statements that fill
//! them (`crate::texevents`, `crate::mips`): what the host GPU writes into
//! them by a copy or resolve ([`host_written`]), the copy that brings a
//! view the title placed in another format up to date with the texture the
//! host writes in its memory ([`alias`]), and the detiling the statements
//! use ([`detile_into`]).
//!
//! A texture the title fills gets its bytes only at a statement of the
//! title's or a copy on the card; until the first, its host copy holds
//! zeros. Nothing reads title memory at a use. Diagnostics count a use of
//! such a texture that neither has reached ([`used`]).

use crate::barriers;
use crate::formatviews;
use crate::formatviews::N;
use crate::hostmem::Pool;
use crate::list;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use velo_formats::texture::Layout;
use windows::Win32;

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{HostList, host};
use crate::object::This;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// The buffer a texture the host writes is copied through into the texture
/// of a view the title placed in its memory in another format
/// ([`alias`]): every level of every layer as each of the two formats lays
/// it out for a copy (the same bytes: the texels are as wide), the written
/// texture's layout first.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FootprintKey {
    dimension: D3D12_RESOURCE_DIMENSION,
    width: u64,
    height: u32,
    depth_or_array_size: u16,
    mip_levels: u16,
    format: Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
}

impl FootprintKey {
    fn of(descriptor: &D3D12_RESOURCE_DESC) -> Self {
        Self {
            dimension: descriptor.Dimension,
            width: descriptor.Width,
            height: descriptor.Height,
            depth_or_array_size: descriptor.DepthOrArraySize,
            mip_levels: descriptor.MipLevels,
            format: descriptor.Format,
        }
    }
}

struct Through {
    from_key: FootprintKey,
    to_key: FootprintKey,
    bytes: u64,
    buffer: ID3D12Resource,
    parts: Vec<(
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    )>,
}

/// The most levels times layers [`alias`] copies (a cube of nine levels).
const ALIAS_PARTS: u32 = 54;

// SAFETY: a device-local buffer only lists record copies with.
unsafe impl Send for Through {}
// SAFETY: as above.
unsafe impl Sync for Through {}

/// The copy buffers of [`alias`], by the placed view's texture.
static THROUGH: Mutex<Option<HashMap<usize, Arc<Through>>>> = Mutex::new(None);

/// Brings `placed`, the texture of a view the title placed in the memory
/// of `source` in another format (`crate::resource::alias_of`), up to date
/// with what the host wrote to `source`: the texels of every level and
/// layer are copied as they are, through a buffer (the host copies between
/// two formats of one texel width in no other way). Recorded the first time
/// the list reads the view
/// and again whenever the list used `source` in another way since (wrote
/// it).
/// False if the copy cannot be made: the view shows what `placed`'s own
/// host copy holds.
pub(crate) fn alias(host_list: &HostList, placed: This, source: This) -> bool {
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;
    let (Some(to_copy), Some((from_copy, _))) = (
        crate::resource::host_copy(placed),
        crate::resource::host_side(source),
    ) else {
        return false;
    };
    let (destination, origin) = (&to_copy.texture, &from_copy.texture);
    let Some(host) = host() else { return false };
    // SAFETY: live textures.
    let (of_from, of_to) = unsafe { (origin.GetDesc(), destination.GetDesc()) };
    let (from_key, to_key) = (FootprintKey::of(&of_from), FootprintKey::of(&of_to));
    let through = {
        let mut mapping = THROUGH.lock().unwrap_or_else(|error| error.into_inner());
        let or_insert_with = mapping.get_or_insert_with(HashMap::new);
        let existing = or_insert_with.get(&(placed as usize));
        match existing {
            Some(through) if through.from_key == from_key && through.to_key == to_key => {
                through.clone()
            }
            _ => {
                let total = |descriptor: &D3D12_RESOURCE_DESC| {
                    let layers = if descriptor.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
                        1
                    } else {
                        u32::from(descriptor.DepthOrArraySize)
                    };
                    u32::from(descriptor.MipLevels) * layers
                };
                let parts = total(&of_from);
                if parts == 0 || parts > ALIAS_PARTS || parts != total(&of_to) {
                    return false;
                }
                let mut table_rows = [(); 2]
                    .map(|()| vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); parts as usize]);
                let mut raw_bytes = [0u64; 2];
                // SAFETY: plain queries; the out pointers are ours and
                // hold `parts` layouts each.
                unsafe {
                    host.device.GetCopyableFootprints(
                        &of_from,
                        0,
                        parts,
                        0,
                        Some(table_rows[0].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut raw_bytes[0]),
                    );
                    host.device.GetCopyableFootprints(
                        &of_to,
                        0,
                        parts,
                        0,
                        Some(table_rows[1].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut raw_bytes[1]),
                    );
                }
                let alike = table_rows[0]
                    .iter()
                    .zip(&table_rows[1])
                    .all(|(left, right)| {
                        let (fa, fb) = (left.Footprint, right.Footprint);
                        left.Offset == right.Offset
                            && (fa.Width, fa.Height, fa.Depth, fa.RowPitch)
                                == (fb.Width, fb.Height, fb.Depth, fb.RowPitch)
                    });
                if raw_bytes[0] == 0 || raw_bytes[0] != raw_bytes[1] || !alike {
                    return false;
                }
                let buffer = match existing {
                    Some(previous) if previous.bytes == raw_bytes[0] => previous.buffer.clone(),
                    _ => {
                        let Some(buffer) = host.uav_buffer(Pool::Textures, raw_bytes[0]) else {
                            return false;
                        };
                        crate::host::name(&buffer, || {
                            format!(
                                "alias copy {}x{} f{} to f{}",
                                of_from.Width, of_from.Height, of_from.Format.0, of_to.Format.0
                            )
                        });
                        buffer
                    }
                };
                tracing::debug!(
                    view = ?placed,
                    texture = ?source,
                    width = of_from.Width,
                    height = of_from.Height,
                    parts,
                    written_as = of_from.Format.0,
                    read_as = of_to.Format.0,
                    "alias copies: a view placed in the memory of a texture the host writes, in another format, is read from that texture by a copy on the host"
                );
                let [of_written, of_read] = table_rows;
                let through = Arc::new(Through {
                    from_key,
                    to_key,
                    bytes: raw_bytes[0],
                    buffer,
                    parts: of_written.into_iter().zip(of_read).collect(),
                });
                or_insert_with.insert(placed as usize, through.clone());
                through
            }
        }
    };
    let first = host_list.first_use(placed as usize);
    // Refresh on first use and whenever the source's write generation changes.
    // A source SRV read between a write and this alias copy must not hide it.
    // The copy stands where the title reads the view: the source in
    // a layout shaders read it in, which holds a copy's read
    // (`crate::barriers`); the view's own texture is one the title does
    // not track, in the common layout, which holds the copy's write.
    let stored = host_list.uses(source, &from_copy, COPY_SOURCE);
    let (alias_dirty, write_epoch) = host_list.alias_write_epoch(&to_copy, &from_copy);
    if !first && !stored && !alias_dirty {
        return true;
    }
    list::uses(host_list, placed, COPY_DEST);
    let piece = |texture: &ID3D12Resource, index: usize| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index as u32,
        },
    };
    let table_rows = |table_row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { mem::transmute_copy(&through.buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *table_row,
        },
    };
    let (common, read, stored) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    formatviews::add(N::Copies, 1);
    #[cfg(feature = "diagnostics")]
    host_list.note_op(|| format!("alias copy of {source:?} into {placed:?}"));
    // The timing run's slowest programs: what this copy moves.
    #[cfg(feature = "diagnostics")]
    if crate::host::timing_run()
        && let Some(lookup_key) = crate::copystat::where_wanted("alias copy")
    {
        let side = |this_resource: &ID3D12Resource| {
            // SAFETY: a live resource.
            let d = unsafe { this_resource.GetDesc() };
            format!(
                "{}x{}x{} mips {} f{} {}",
                d.Width,
                d.Height,
                d.DepthOrArraySize,
                d.MipLevels,
                d.Format.0,
                crate::host::heap_kind(this_resource)
            )
        };
        // SAFETY: a live buffer.
        let raw_bytes = unsafe { through.buffer.GetDesc() }.Width;
        crate::copystat::where_note(
            lookup_key,
            format!(
                "from {source:?} ({}) through a buffer of {raw_bytes:#x} bytes ({}) into {placed:?} ({}): two texture copies \
                 of {} parts, {}",
                side(origin),
                crate::host::heap_kind(&through.buffer),
                side(destination),
                through.parts.len(),
                if first {
                    "the list's first read of the view"
                } else {
                    "the source was used another way since the last copy"
                }
            ),
        );
    }
    barriers::flush(host_list);
    host_list.mark_work();
    // SAFETY: an open list and live resources; the buffer is as big as
    // the footprints and rests in the common state between copies.
    unsafe {
        host_list
            .list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, common, stored)]);
        for (index, (of_written, _)) in through.parts.iter().enumerate() {
            host_list.list.CopyTextureRegion(
                &table_rows(of_written),
                0,
                0,
                0,
                &piece(origin, index),
                None,
            );
        }
        host_list
            .list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, stored, read)]);
        for (index, (_, of_read)) in through.parts.iter().enumerate() {
            host_list.list.CopyTextureRegion(
                &piece(destination, index),
                0,
                0,
                0,
                &table_rows(of_read),
                None,
            );
        }
        host_list
            .list
            .ResourceBarrier(&[crate::host::transition(&through.buffer, read, common)]);
    }
    host_list.alias_refreshed(&to_copy, &from_copy, write_epoch);
    host_list.keep(&through.buffer);
    true
}

/// A host copy or resolve writes `resource`: its contents are on the host,
/// not in title memory, which stays as it was (a flag on the resource,
/// `crate::resource::host_wrote`).
pub(crate) fn host_written(resource: This) {
    let updated = crate::resource::note_host_written(resource);
    // Diagnostics: where its title memory is, for placed views
    // the title reads that memory through ([`placed_in_host_written`]).
    if updated && let Some((location, descriptor)) = crate::resource::texture_memory(resource) {
        // SAFETY: 56 bytes in the description's layout.
        let data_words = unsafe {
            ptr::from_ref(&descriptor)
                .cast::<[u32; 14]>()
                .read_unaligned()
        };
        let raw_bytes = crate::resource::placed_bytes(&data_words).unwrap_or(0);
        if !location.is_null() && raw_bytes > 0 {
            HOST_WRITTEN_AT
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(
                    location as u64,
                    (
                        raw_bytes,
                        data_words[4],
                        data_words[6],
                        data_words[7],
                        data_words[8],
                        resource as usize,
                    ),
                );
        }
    }
}

/// The title memory of textures the host copied into, by address: bytes
/// and description words 4, 6, 7 and 8 (width, height, layers and levels,
/// format).
static HOST_WRITTEN_AT: Mutex<BTreeMap<u64, (u64, u32, u32, u32, u32, usize)>> =
    Mutex::new(BTreeMap::new());

/// A texture the title placed at `address` (description words `desc`) was
/// made: says so (the first 200) if it lies in the memory of a texture the host
/// copied into ([`host_written`]). Its own host copy is not where the copy
/// wrote: the copied texels are on the card in the other texture, and only
/// [`alias`] brings them to this view.
pub(crate) fn placed_in_host_written(address: u64, desc: &[u32; 14]) {
    let hit = {
        let host_written_at = HOST_WRITTEN_AT
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        host_written_at
            .range(..=address)
            .next_back()
            .filter(|(location, d)| address < **location + d.0)
            .map(|(location, d)| (*location, *d))
    };
    if let Some((at, (bytes, width, height, layers_levels, format, _))) = hit {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 200 {
            tracing::debug!(
                view_address = format_args!("{address:#x}"),
                view_offset = address - at,
                view_width = desc[4],
                view_height = desc[6],
                view_layers_levels = format_args!("{:#x}", desc[7]),
                view_format = desc[8],
                copied_address = format_args!("{at:#x}"),
                copied_bytes = bytes,
                copied_width = width,
                copied_height = height,
                copied_layers_levels = format_args!("{layers_levels:#x}"),
                copied_format = format,
                "placed textures: a view lies in the memory of a texture the host copied into: its own host copy holds none of what the copy wrote (the first 200)"
            );
        }
    }
}

/// Whether the host GPU wrote `resource` by a copy or resolve
/// ([`host_written`]): its host copy cannot be made again from title
/// memory. `resource` is a live resource.
pub(crate) fn host_wrote(resource: usize) -> bool {
    crate::resource::host_wrote(resource as This)
}

/// The title released a resource.
pub(crate) fn forget(resource: usize) {
    // Its memory may be given to other textures now (one run: most of the
    // lines of `placed_in_host_written` were views in memory a released
    // texture had held).
    HOST_WRITTEN_AT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|_, d| d.5 != resource);
    let missing = THROUGH
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_mut()
        .and_then(|through| through.remove(&resource));
    if let Some(missing) = missing {
        crate::host::retire(missing);
    }
}

/// Diagnostics, since the last line and since the start: uses of a texture
/// the title fills whose host copy no statement fed and no list wrote
/// ([`used`]).
#[cfg(feature = "diagnostics")]
static UNFED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Diagnostics: a use of title texture `resource`, one the title fills
/// ([`title_written`]): a table's read, a copy's source, the upscaler's
/// input (not the making of a slot). A host copy the title's events feed is
/// counted by them (`crate::texevents::serves`, with its check); one no
/// statement fed and no list wrote holds zeros, and is counted here and
/// named once per description (the first 64): what it is, how it came to
/// be and whether the title's events reach it
/// (`crate::resource::describe_at`). A kind named here in the world is a
/// kind of texture with no statement.
#[cfg(feature = "diagnostics")]
pub(crate) fn used(resource: This) {
    if crate::texevents::serves(resource) || crate::resource::host_wrote(resource) {
        return;
    }
    for item in &UNFED {
        item.fetch_add(1, Ordering::Relaxed);
    }
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let Some((memory, descriptor)) = crate::resource::texture_memory(resource) else {
        return;
    };
    let (width, height, slices, levels, format) = descriptor.brief();
    let shape = format!("{width}x{height}x{slices}, {levels} levels, format {format}");
    {
        let mut visited = SEEN.lock().unwrap_or_else(|error| error.into_inner());
        if visited.len() >= 64 || visited.contains(&shape) {
            return;
        }
        visited.push(shape.clone());
    }
    tracing::debug!(
        frame = crate::frame::current(),
        address = format_args!("{:#x}", memory as usize),
        texture = %crate::resource::describe_at(memory as u64, Some(resource)),
        "a texture used before any statement of the title's or copy on the card reached it, of a description not \
         named yet: {shape}"
    );
}

/// Diagnostics: the line of [`used`], per frame since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn unfed_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "  textures used before any statement of the title's or copy on the card reached them (a table's read, a \
         copy's source, the upscaler's input; their host copies hold zeros) per frame: {:.2}, since the start {}",
        UNFED[0].swap(0, Relaxed) as f64 / frames,
        UNFED[1].load(Relaxed),
    );
}

/// Whether a host texture's contents are the title's to state (it fills
/// them itself): a texture the host GPU does not render to or write.
#[cfg(feature = "diagnostics")]
pub(crate) fn title_written(texture: &ID3D12Resource) -> bool {
    const TARGET_DEPTH_UNORDERED: i32 = 0x7;
    // SAFETY: a live resource.
    unsafe { texture.GetDesc() }.Flags.0 & TARGET_DEPTH_UNORDERED == 0
}

/// One subresource to detile into upload memory: the title's level and
/// array slice, and where its rows go (the footprint's offset is from
/// `data`) with their count.
pub(crate) struct Part {
    pub(crate) mip: u32,
    pub(crate) slice: u32,
    pub(crate) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pub(crate) rows: u32,
}

/// Detiles the subresources `parts` of a texture laid out as `layout` from
/// `tiled` (its memory from the start, at least as far as the levels named
/// reach) into upload memory at `data`. False if one could not be detiled
/// (said once).
pub(crate) fn detile_into(
    layout: &Layout,
    tiled: &[u8],
    payload: *mut u8,
    pieces: &[Part],
) -> bool {
    let _zone = velo_tracy::zone!("texture: detile");
    for p in pieces {
        let f = p.footprint.Footprint;
        let pitch = f.RowPitch as usize;
        let length = pitch * p.rows as usize * f.Depth as usize;
        // SAFETY: the caller's upload memory holds every part's footprint.
        let linear =
            unsafe { slice::from_raw_parts_mut(payload.add(p.footprint.Offset as usize), length) };
        if let Err(e) = layout.detile(
            tiled,
            p.mip,
            p.slice,
            linear,
            pitch,
            pitch * p.rows as usize,
        ) {
            once!(?e, mip = p.mip, slice = p.slice, desc = ?layout.desc, "texture of a title event not detiled");
            return false;
        }
    }
    true
}

/// Whether `[at, at + len)` is committed memory (streamed textures may be
/// unmapped until their pages arrive).
pub(crate) fn committed(location: *const u8, length: usize) -> bool {
    if length == 0 {
        return true;
    }
    let (there, of) = readable(location as usize, length, true);
    there == of
}

// The two questions above and below are not put to `VirtualQuery`, which
// answers with the length of the run of pages in the same state, found by
// walking the page tables to the run's end: 8.8 ms for one question in the
// title's 1.1 GB block (round 6). Asked three or more times for each of
// 3,000 textures a frame, the walks took 208-264 ms a frame, and
// the submitting thread's write-watch askings waited behind them (one run:
// 8-22 askings a frame of 6-21 ms each, 46-172 ms).

/// Of the kernel's pages that hold `[at, at + len)` (`len > 0`): how many
/// can be read, and how many there are; with `all`, it stops at the first
/// that cannot. One question to the kernel for up to 256 pages at once
/// (`QueryWorkingSetEx`: the state of each page asked about, no walk); a
/// page not in the working set may still be there (never touched, or
/// trimmed), and a one-byte read through the kernel says.
/// A page that is committed and may not be read counts as not there, which
/// is what the callers ask for: they read or write the memory next.
fn readable(location: usize, length: usize, everything: bool) -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const KERNEL_PAGE: usize = 4096;
    let (first, latest) = (
        location / KERNEL_PAGE,
        location.saturating_add(length - 1) / KERNEL_PAGE,
    );
    let of = latest - first + 1;
    let mut there = 0;
    // SAFETY: plain data.
    let mut informations: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { mem::zeroed() };
    let mut page = first;
    while page <= latest {
        let n = (latest - page + 1).min(informations.len());
        for (index, record) in informations[..n].iter_mut().enumerate() {
            record.VirtualAddress = ((page + index) * KERNEL_PAGE) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let requested = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                informations.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (index, record) in informations[..n].iter().enumerate() {
            // Bit 0 of the answer: the page is in the working set.
            // SAFETY: plain data the query filled in.
            let valid = requested && unsafe { record.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid
                || crate::host::read_into(((page + index) * KERNEL_PAGE) as *const u8, &mut byte)
            {
                there += 1;
            } else if everything {
                return (there, of);
            }
        }
        page += n;
    }
    (there, of)
}

/// How many bytes of `[at, at + len)` are committed memory: all of a
/// texture that is there, some of one streaming in (its smaller mips lie
/// at the start of its memory, and their pages are mapped first), none of
/// one not there. With neither the first nor the last page committed the
/// answer is none without a look at the pages between (two queries).
/// (Every build: `VELO_FILLED_LEVELS`, `crate::texevents`.)
pub(crate) fn mapped_bytes(location: *const u8, length: usize) -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if length == 0 {
        return 0;
    }
    let begin = location as usize;
    let finish = begin.saturating_add(length);
    if !committed(location, 1) && !committed((finish - 1) as *const u8, 1) {
        return 0;
    }
    // By 64 KiB block, one page asked of each: the title's memory is
    // mapped in blocks of that size (the console's page), and the
    // answer is a measure of how much of a texture has arrived, not a
    // promise that every byte can be read. By page, a texture half there
    // cost a failed kernel read for each of its missing pages at each
    // asking: 1,663 textures "uploaded in part", asked every frame, took
    // 90-160 ms a frame.
    const BLOCK: usize = 64 << 10;
    const KERNEL_PAGE: usize = 4096;
    let last_byte = begin.saturating_add(length - 1);
    let (first, latest) = (begin / BLOCK, last_byte / BLOCK);
    // SAFETY: plain data.
    let mut informations: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { mem::zeroed() };
    let mut there = 0u64;
    let mut block = first;
    while block <= latest {
        let n = (latest - block + 1).min(informations.len());
        for (index, record) in informations[..n].iter_mut().enumerate() {
            let low = ((block + index) * BLOCK).max(begin);
            record.VirtualAddress = (low & !(KERNEL_PAGE - 1)) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let requested = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                informations.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (index, record) in informations[..n].iter().enumerate() {
            let base = (block + index) * BLOCK;
            let low = base.max(begin);
            let high = base.saturating_add(BLOCK).min(finish);
            let probe = (low & !(KERNEL_PAGE - 1)) as *const u8;
            // SAFETY: plain data the query filled in.
            let valid = requested && unsafe { record.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid || crate::host::read_into(probe, &mut byte) {
                there += (high - low) as u64;
            }
        }
        block += n;
    }
    there
}

#[cfg(test)]
mod alias_refresh_tests {
    use crate::capture;
    use std::mem;
    use std::ptr;
    use std::ptr::{from_ref, null};
    use std::sync::Arc;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_UINT,
        DXGI_SAMPLE_DESC,
    };
    use windows::core::{IUnknown, Interface};

    use super::{THROUGH, alias};
    use crate::host::{Host, HostList, host, transition};
    use crate::object::{S_OK, This};
    use crate::resource::{self, HostTexture};

    const COPY_DEST: u32 = 0x400;
    const RENDER_TARGET: u32 = 0x4;
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    const PIXEL_SHADER_RESOURCE: u32 = 0x80;
    const COPY_SOURCE: u32 = 0x800;

    struct TitleTexture(IUnknown, Arc<HostTexture>);

    impl TitleTexture {
        fn new(format: DXGI_FORMAT, flag_bits: D3D12_RESOURCE_FLAGS) -> Self {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
                ..Default::default()
            };
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 4,
                Height: 4,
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
            let mut raw_value = null();
            assert_eq!(
                resource::create_committed(
                    null(),
                    from_ref(&heap).cast(),
                    0,
                    from_ref(&descriptor).cast(),
                    D3D12_RESOURCE_STATE_COMMON.0 as u32,
                    null(),
                    &resource::PAGEABLE_IIDS[0],
                    &mut raw_value,
                ),
                S_OK
            );
            assert!(!raw_value.is_null());
            // SAFETY: `create_committed` returns one owned guest COM reference.
            let holder = unsafe { IUnknown::from_raw(raw_value.cast_mut().cast()) };
            let duplicate = resource::host_copy(raw_value).expect("host texture");
            Self(holder, duplicate)
        }

        fn guest(&self) -> This {
            self.0.as_raw().cast()
        }
    }

    fn copy_footprint(
        host: &Host,
        texture: &ID3D12Resource,
    ) -> (D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u64) {
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: live device and texture; output pointers are valid.
        unsafe {
            let descriptor = texture.GetDesc();
            host.device.GetCopyableFootprints(
                &descriptor,
                0,
                1,
                0,
                Some(&mut footprint),
                None,
                None,
                Some(&mut total),
            );
        }
        (footprint, total)
    }

    fn upload_fill(
        host: &Host,
        host_list: &HostList,
        texture: &ID3D12Resource,
        earlier: D3D12_RESOURCE_STATES,
        later: D3D12_RESOURCE_STATES,
        data_word: u32,
    ) {
        let (footprint, total) = copy_footprint(host, texture);
        let (upload, pointer) = host_list.upload(host, total).expect("upload buffer");
        let pitch = footprint.Footprint.RowPitch as usize;
        let width = footprint.Footprint.Width as usize;
        let height = footprint.Footprint.Height as usize;
        let raw_bytes = data_word.to_le_bytes();
        // SAFETY: `upload` is persistently mapped for `total` bytes.
        unsafe {
            ptr::write_bytes(pointer, 0, total as usize);
            for index in 0..height {
                for this_index in 0..width {
                    let target =
                        pointer.add(footprint.Offset as usize + index * pitch + this_index * 4);
                    target.copy_from_nonoverlapping(raw_bytes.as_ptr(), 4);
                }
            }
        }
        let target_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: borrowed pointer never released by copy location.
            pResource: unsafe { mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let source_loc = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: borrowed pointer never released by copy location.
            pResource: unsafe { mem::transmute_copy(&upload) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        // SAFETY: open list and live resources.
        unsafe {
            if earlier != D3D12_RESOURCE_STATE_COPY_DEST {
                host_list.list.ResourceBarrier(&[transition(
                    texture,
                    earlier,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
            }
            host_list
                .list
                .CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None);
            if later != D3D12_RESOURCE_STATE_COPY_DEST {
                host_list.list.ResourceBarrier(&[transition(
                    texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    later,
                )]);
            }
        }
    }

    fn snapshot_placed(
        host: &Host,
        host_list: &HostList,
        positioned: &ID3D12Resource,
    ) -> (ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT) {
        // SAFETY: open list and live texture resting in COPY_DEST.
        unsafe {
            host_list.list.ResourceBarrier(&[transition(
                positioned,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        }
        let snapshot =
            capture::read_back(&host.device, &host_list.list, positioned).expect("read_back");
        // SAFETY: restore placed texture to COPY_DEST for subsequent alias/sentinel writes.
        unsafe {
            host_list.list.ResourceBarrier(&[transition(
                positioned,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }
        snapshot
    }

    fn read_uniform_word(
        (buffer, footprint): &(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT),
    ) -> u32 {
        let mut pointer = ptr::null_mut();
        let pitch = footprint.Footprint.RowPitch as usize;
        let width = footprint.Footprint.Width as usize;
        let height = footprint.Footprint.Height as usize;
        let span = D3D12_RANGE {
            Begin: 0,
            End: footprint.Offset as usize + pitch * height,
        };
        // SAFETY: readback buffer after completed execute.
        unsafe {
            buffer
                .Map(0, Some(&span), Some(&mut pointer))
                .expect("map readback");
        }
        let base = pointer.cast::<u8>();
        let mut first = None;
        for index in 0..height {
            for this_index in 0..width {
                let mut raw_bytes = [0u8; 4];
                // SAFETY: within mapped readback footprint.
                unsafe {
                    ptr::copy_nonoverlapping(
                        base.add(footprint.Offset as usize + index * pitch + this_index * 4),
                        raw_bytes.as_mut_ptr(),
                        4,
                    );
                }
                let data_word = u32::from_le_bytes(raw_bytes);
                match first {
                    None => first = Some(data_word),
                    Some(expected) => {
                        assert_eq!(
                            data_word, expected,
                            "inconsistent texel at ({this_index}, {index})"
                        )
                    }
                }
            }
        }
        let empty = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: matching unmap for `Map` above.
        unsafe {
            buffer.Unmap(0, Some(&empty));
        }
        first.expect("non-empty texture")
    }

    #[test]
    fn write_srv_read_then_alias_refreshes_copy() {
        let Some(host) = host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let source = TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let positioned = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let list = host.new_list().expect("open list");
        list.mark_work();
        let read_state =
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: move placed into COPY_DEST before alias copies.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COMMON,
            read_state,
            0x1122_3344,
        );
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap0 = snapshot_placed(host, &list, &positioned.1.texture);

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            read_state,
            read_state,
            0x5566_7788,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap1 = snapshot_placed(host, &list, &positioned.1.texture);

        // SAFETY: restore resources to COMMON before close.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&source.1.texture, read_state, D3D12_RESOURCE_STATE_COMMON),
                transition(
                    &positioned.1.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
            ]);
        }
        list.close();
        host.execute(&[&list]);

        assert_eq!(read_uniform_word(&snap0), 0x1122_3344);
        assert_eq!(read_uniform_word(&snap1), 0x5566_7788);
    }

    #[test]
    fn no_write_srv_read_then_alias_skips_redundant_copy() {
        let Some(host) = host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let source = TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let positioned = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let list = host.new_list().expect("open list");
        list.mark_work();
        let read_state = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
            | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            | D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: move placed into COPY_DEST before alias copies.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COMMON,
            read_state,
            0x1122_3344,
        );
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap0 = snapshot_placed(host, &list, &positioned.1.texture);

        upload_fill(
            host,
            &list,
            &positioned.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0xDEAD_BEEF,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap1 = snapshot_placed(host, &list, &positioned.1.texture);

        list.uses(source.guest(), &source.1, NON_PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap2 = snapshot_placed(host, &list, &positioned.1.texture);

        // SAFETY: restore resources to COMMON before close.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&source.1.texture, read_state, D3D12_RESOURCE_STATE_COMMON),
                transition(
                    &positioned.1.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
            ]);
        }
        list.close();
        host.execute(&[&list]);

        assert_eq!(read_uniform_word(&snap0), 0x1122_3344);
        assert_eq!(read_uniform_word(&snap1), 0xDEAD_BEEF);
        assert_eq!(read_uniform_word(&snap2), 0xDEAD_BEEF);
    }

    #[test]
    fn multiple_writes_across_interleaved_srv_reads_refresh_once_each() {
        let Some(host) = host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let source = TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let positioned = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let list = host.new_list().expect("open list");
        list.mark_work();
        let read_state =
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: move placed into COPY_DEST before alias copies.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COMMON,
            read_state,
            0x1111_0001,
        );
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap0 = snapshot_placed(host, &list, &positioned.1.texture);

        upload_fill(
            host,
            &list,
            &positioned.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0xAAAA_0001,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap1 = snapshot_placed(host, &list, &positioned.1.texture);

        list.uses(source.guest(), &source.1, RENDER_TARGET);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            read_state,
            read_state,
            0x2222_0002,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap2 = snapshot_placed(host, &list, &positioned.1.texture);

        upload_fill(
            host,
            &list,
            &positioned.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0xAAAA_0002,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap3 = snapshot_placed(host, &list, &positioned.1.texture);

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            read_state,
            read_state,
            0x3333_0003,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        list.uses(source.guest(), &source.1, NON_PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap4 = snapshot_placed(host, &list, &positioned.1.texture);

        upload_fill(
            host,
            &list,
            &positioned.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0xAAAA_0003,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap5 = snapshot_placed(host, &list, &positioned.1.texture);

        // SAFETY: restore resources to COMMON before close.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&source.1.texture, read_state, D3D12_RESOURCE_STATE_COMMON),
                transition(
                    &positioned.1.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
            ]);
        }
        list.close();
        host.execute(&[&list]);

        assert_eq!(read_uniform_word(&snap0), 0x1111_0001);
        assert_eq!(read_uniform_word(&snap1), 0xAAAA_0001);
        assert_eq!(read_uniform_word(&snap2), 0x2222_0002);
        assert_eq!(read_uniform_word(&snap3), 0xAAAA_0002);
        assert_eq!(read_uniform_word(&snap4), 0x3333_0003);
        assert_eq!(read_uniform_word(&snap5), 0xAAAA_0003);
    }

    #[test]
    fn independent_aliases_both_refresh_after_source_write() {
        let Some(host) = host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let source = TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let placed_a = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let placed_b = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let list = host.new_list().expect("open list");
        list.mark_work();
        let read_state =
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: move aliases into COPY_DEST before alias copies.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(
                    &placed_a.1.texture,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ),
                transition(
                    &placed_b.1.texture,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ),
            ]);
        }

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COMMON,
            read_state,
            0x1010_1010,
        );
        assert!(alias(&list, placed_a.guest(), source.guest()));
        assert!(alias(&list, placed_b.guest(), source.guest()));
        let a0 = snapshot_placed(host, &list, &placed_a.1.texture);
        let b0 = snapshot_placed(host, &list, &placed_b.1.texture);

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            read_state,
            read_state,
            0x2020_2020,
        );
        assert!(alias(&list, placed_a.guest(), source.guest()));
        assert!(alias(&list, placed_b.guest(), source.guest()));
        let a1 = snapshot_placed(host, &list, &placed_a.1.texture);
        let b1 = snapshot_placed(host, &list, &placed_b.1.texture);

        // SAFETY: restore resources to COMMON before close.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&source.1.texture, read_state, D3D12_RESOURCE_STATE_COMMON),
                transition(
                    &placed_a.1.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
                transition(
                    &placed_b.1.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
            ]);
        }
        list.close();
        host.execute(&[&list]);

        assert_eq!(read_uniform_word(&a0), 0x1010_1010);
        assert_eq!(read_uniform_word(&b0), 0x1010_1010);
        assert_eq!(read_uniform_word(&a1), 0x2020_2020);
        assert_eq!(read_uniform_word(&b1), 0x2020_2020);
    }

    #[test]
    fn title_barrier_write_refreshes_alias_after_intervening_srv_read() {
        let Some(host) = host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let source = TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let positioned = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let list = host.new_list().expect("open list");
        list.mark_work();
        let read_state =
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: move placed into COPY_DEST before alias copies.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }

        list.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COMMON,
            read_state,
            0x4141_0001,
        );
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap0 = snapshot_placed(host, &list, &positioned.1.texture);

        crate::barriers::title_transition(
            &list,
            source.guest() as usize,
            u32::MAX,
            PIXEL_SHADER_RESOURCE | COPY_SOURCE,
            COPY_DEST,
        );
        crate::barriers::flush(&list);
        upload_fill(
            host,
            &list,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0x4242_0002,
        );
        crate::barriers::title_transition(
            &list,
            source.guest() as usize,
            u32::MAX,
            COPY_DEST,
            PIXEL_SHADER_RESOURCE | COPY_SOURCE,
        );
        crate::barriers::flush(&list);
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap1 = snapshot_placed(host, &list, &positioned.1.texture);

        upload_fill(
            host,
            &list,
            &positioned.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0xCCCC_0002,
        );
        list.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source.guest()));
        let snap2 = snapshot_placed(host, &list, &positioned.1.texture);

        // SAFETY: restore resources to COMMON before close.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&source.1.texture, read_state, D3D12_RESOURCE_STATE_COMMON),
                transition(
                    &positioned.1.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
            ]);
        }
        list.close();
        host.execute(&[&list]);

        assert_eq!(read_uniform_word(&snap0), 0x4141_0001);
        assert_eq!(read_uniform_word(&snap1), 0x4242_0002);
        assert_eq!(read_uniform_word(&snap2), 0xCCCC_0002);
    }

    #[test]
    fn source_replacement_revalidates_through_footprint_format() {
        let Some(host) = host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let source_rgba = TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let source_rg16f = TitleTexture::new(
            DXGI_FORMAT_R16G16_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let positioned = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let list = host.new_list().expect("open list");
        list.mark_work();
        let read_state =
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: move placed into COPY_DEST before alias copies.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }

        let cached_formats = |resource_view: This| {
            let through = THROUGH.lock().unwrap_or_else(|error| error.into_inner());
            let record = through
                .as_ref()
                .and_then(|this_through| this_through.get(&(resource_view as usize)))
                .expect("THROUGH entry");
            (
                record.parts[0].0.Footprint.Format,
                record.parts[0].1.Footprint.Format,
            )
        };

        list.uses(source_rgba.guest(), &source_rgba.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source_rgba.1.texture,
            D3D12_RESOURCE_STATE_COMMON,
            read_state,
            0x1122_3344,
        );
        assert!(alias(&list, positioned.guest(), source_rgba.guest()));
        assert_eq!(
            cached_formats(positioned.guest()),
            (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT)
        );
        let snap0 = snapshot_placed(host, &list, &positioned.1.texture);

        list.uses(source_rg16f.guest(), &source_rg16f.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source_rg16f.1.texture,
            D3D12_RESOURCE_STATE_COMMON,
            read_state,
            0x3C00_4000,
        );
        list.uses(source_rg16f.guest(), &source_rg16f.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source_rg16f.guest()));
        assert_eq!(
            cached_formats(positioned.guest()),
            (DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_UINT)
        );
        let snap1 = snapshot_placed(host, &list, &positioned.1.texture);

        list.uses(source_rgba.guest(), &source_rgba.1, COPY_DEST);
        upload_fill(
            host,
            &list,
            &source_rgba.1.texture,
            read_state,
            read_state,
            0x5566_7788,
        );
        list.uses(source_rgba.guest(), &source_rgba.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list, positioned.guest(), source_rgba.guest()));
        assert_eq!(
            cached_formats(positioned.guest()),
            (DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT)
        );
        let snap2 = snapshot_placed(host, &list, &positioned.1.texture);

        // SAFETY: restore resources to COMMON before close.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(
                    &source_rgba.1.texture,
                    read_state,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
                transition(
                    &source_rg16f.1.texture,
                    read_state,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
                transition(
                    &positioned.1.texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COMMON,
                ),
            ]);
        }
        list.close();
        host.execute(&[&list]);

        assert_eq!(read_uniform_word(&snap0), 0x1122_3344);
        assert_eq!(read_uniform_word(&snap1), 0x3C00_4000);
        assert_eq!(read_uniform_word(&snap2), 0x5566_7788);
    }

    #[test]
    fn direct_queue_shader_resource_widens_for_in_list_and_record_ahead_alias_refresh() {
        const GROUP_TEXTURE: u32 = 1;
        const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
        const LAYOUT_DIRECT_SHADER_RESOURCE: u32 = 21;

        #[repr(C)]
        struct BarrierGroup {
            kind: u32,
            count: u32,
            records: *const u8,
        }

        #[repr(C)]
        struct TextureRecord {
            sync: [u32; 2],
            access: [u32; 2],
            layout: [u32; 2],
            resource: usize,
            sub: [u32; 6],
            flags: u32,
            _pad: u32,
        }

        let record_title_barrier = |host_list: &HostList,
                                    resource: This,
                                    sync: [u32; 2],
                                    access: [u32; 2],
                                    layout: [u32; 2]| {
            let record = TextureRecord {
                sync,
                access,
                layout,
                resource: resource as usize,
                sub: crate::barriers::WHOLE,
                flags: 0,
                _pad: 0,
            };
            let group = BarrierGroup {
                kind: GROUP_TEXTURE,
                count: 1,
                records: from_ref(&record).cast(),
            };
            let _ = crate::barriers::title_groups(host_list, 1, from_ref(&group).cast());
        };

        let Some(host) = host() else {
            eprintln!("skip: no D3D12 device");
            return;
        };
        let source = TitleTexture::new(
            DXGI_FORMAT_R8G8B8A8_UNORM,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        );
        let positioned = TitleTexture::new(DXGI_FORMAT_R32_UINT, D3D12_RESOURCE_FLAG_NONE);
        let list_a = host.new_list().expect("open list A");
        list_a.mark_work();
        // SAFETY: move placed into COPY_DEST before alias copies.
        unsafe {
            list_a.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }

        record_title_barrier(
            &list_a,
            source.guest(),
            [crate::barriers::SYNC_ALL, crate::barriers::SYNC_COPY],
            [
                crate::barriers::ACCESS_COMMON,
                crate::barriers::ACCESS_COPY_DEST,
            ],
            [
                crate::barriers::LAYOUT_COMMON,
                crate::barriers::LAYOUT_COPY_DEST,
            ],
        );
        crate::barriers::flush(&list_a);
        list_a.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list_a,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0x7171_0001,
        );
        record_title_barrier(
            &list_a,
            source.guest(),
            [crate::barriers::SYNC_COPY, crate::barriers::SYNC_ALL],
            [
                crate::barriers::ACCESS_COPY_DEST,
                crate::barriers::ACCESS_SHADER_RESOURCE,
            ],
            [
                crate::barriers::LAYOUT_COPY_DEST,
                LAYOUT_DIRECT_SHADER_RESOURCE,
            ],
        );
        assert_eq!(
            list_a.layout_of_now(&source.1, 0),
            Some(LAYOUT_DIRECT_GENERIC_READ)
        );
        assert!(crate::barriers::holds(
            LAYOUT_DIRECT_GENERIC_READ,
            crate::barriers::ACCESS_COPY_SOURCE
        ));

        assert!(alias(&list_a, positioned.guest(), source.guest()));
        let snap_a0 = snapshot_placed(host, &list_a, &positioned.1.texture);

        record_title_barrier(
            &list_a,
            source.guest(),
            [
                crate::barriers::SYNC_ALL_SHADING,
                crate::barriers::SYNC_COPY,
            ],
            [
                crate::barriers::ACCESS_SHADER_RESOURCE,
                crate::barriers::ACCESS_COPY_DEST,
            ],
            [
                LAYOUT_DIRECT_SHADER_RESOURCE,
                crate::barriers::LAYOUT_COPY_DEST,
            ],
        );
        crate::barriers::flush(&list_a);
        list_a.uses(source.guest(), &source.1, COPY_DEST);
        upload_fill(
            host,
            &list_a,
            &source.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0x7272_0002,
        );
        record_title_barrier(
            &list_a,
            source.guest(),
            [
                crate::barriers::SYNC_COPY,
                crate::barriers::SYNC_ALL_SHADING,
            ],
            [
                crate::barriers::ACCESS_COPY_DEST,
                crate::barriers::ACCESS_SHADER_RESOURCE,
            ],
            [
                crate::barriers::LAYOUT_COPY_DEST,
                LAYOUT_DIRECT_SHADER_RESOURCE,
            ],
        );
        record_title_barrier(
            &list_a,
            source.guest(),
            [
                crate::barriers::SYNC_ALL_SHADING,
                crate::barriers::SYNC_ALL_SHADING,
            ],
            [
                crate::barriers::ACCESS_SHADER_RESOURCE,
                crate::barriers::ACCESS_SHADER_RESOURCE,
            ],
            [
                crate::barriers::LAYOUT_UNDEFINED,
                crate::barriers::LAYOUT_UNDEFINED,
            ],
        );
        list_a.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list_a, positioned.guest(), source.guest()));
        let snap_a1 = snapshot_placed(host, &list_a, &positioned.1.texture);

        upload_fill(
            host,
            &list_a,
            &positioned.1.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_DEST,
            0xDEAD_7272,
        );
        list_a.uses(source.guest(), &source.1, PIXEL_SHADER_RESOURCE);
        assert!(alias(&list_a, positioned.guest(), source.guest()));
        let snap_a2 = snapshot_placed(host, &list_a, &positioned.1.texture);

        // SAFETY: restore placed to COMMON before close; leave source in widened layout 19.
        unsafe {
            list_a.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        list_a.close();

        assert_eq!(source.1.layout_of(0), Some(crate::barriers::LAYOUT_COMMON));
        let list_b = host.new_list().expect("open list B before A submits");
        list_b.mark_work();
        // SAFETY: move placed into COPY_DEST before record-ahead alias copy.
        unsafe {
            list_b.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }
        assert_eq!(
            list_b.layout_of_now(&source.1, 0),
            Some(crate::barriers::LAYOUT_COMMON)
        );
        assert!(alias(&list_b, positioned.guest(), source.guest()));
        let snap_b = snapshot_placed(host, &list_b, &positioned.1.texture);

        record_title_barrier(
            &list_b,
            source.guest(),
            [
                crate::barriers::SYNC_ALL_SHADING,
                crate::barriers::SYNC_COPY,
            ],
            [
                crate::barriers::ACCESS_SHADER_RESOURCE,
                crate::barriers::ACCESS_COPY_SOURCE,
            ],
            [
                LAYOUT_DIRECT_SHADER_RESOURCE,
                crate::barriers::LAYOUT_COPY_SOURCE,
            ],
        );
        crate::barriers::flush(&list_b);
        let source_snap = capture::read_back(&host.device, &list_b.list, &source.1.texture)
            .expect("read_back source");
        record_title_barrier(
            &list_b,
            source.guest(),
            [crate::barriers::SYNC_COPY, crate::barriers::SYNC_ALL],
            [
                crate::barriers::ACCESS_COPY_SOURCE,
                crate::barriers::ACCESS_COMMON,
            ],
            [
                crate::barriers::LAYOUT_COPY_SOURCE,
                crate::barriers::LAYOUT_COMMON,
            ],
        );
        crate::barriers::flush(&list_b);
        // SAFETY: restore placed to COMMON before close.
        unsafe {
            list_b.list.ResourceBarrier(&[transition(
                &positioned.1.texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        list_b.close();

        host.execute(&[&list_a, &list_b]);

        assert_eq!(read_uniform_word(&snap_a0), 0x7171_0001);
        assert_eq!(read_uniform_word(&snap_a1), 0x7272_0002);
        assert_eq!(read_uniform_word(&snap_a2), 0xDEAD_7272);
        assert_eq!(read_uniform_word(&snap_b), 0x7272_0002);
        assert_eq!(read_uniform_word(&source_snap), 0x7272_0002);
        assert_eq!(source.1.layout_of(0), Some(crate::barriers::LAYOUT_COMMON));
    }
}
