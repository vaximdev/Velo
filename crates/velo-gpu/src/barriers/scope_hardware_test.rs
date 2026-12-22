use crate::regions;
use crate::regions::POOL;
use std::ffi;
use std::ffi::CStr;
use std::io;
use std::ptr;
use std::ptr::{from_ref, null};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS,
    DXGI_SAMPLE_DESC,
};
use windows::core::{IUnknown, Interface, PCSTR};

use super::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET,
    ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, GROUP_TEXTURE, Group, LAYOUT_COPY_DEST,
    LAYOUT_COPY_SOURCE, LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED,
    LAYOUT_UNORDERED_ACCESS, SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_NONE,
    SYNC_RENDER_TARGET, TextureRecord, WHOLE, title_groups,
};
use crate::host::{Host, HostList, host, wait_test_support};
use crate::object::{S_OK, This};
use crate::resource::{self, HostTexture};

struct TitleTexture(IUnknown, Arc<HostTexture>);

impl TitleTexture {
    fn new(
        format: DXGI_FORMAT,
        flag_bits: D3D12_RESOURCE_FLAGS,
        mips: u16,
        initial: D3D12_RESOURCE_STATES,
    ) -> Self {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 4,
            DepthOrArraySize: 1,
            MipLevels: mips,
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
                initial.0 as u32,
                null(),
                &resource::PAGEABLE_IIDS[0],
                &mut raw_value
            ),
            S_OK
        );
        assert!(!raw_value.is_null());
        // The returned guest interface owns one reference and has the IUnknown release slot.
        let holder = unsafe { IUnknown::from_raw(raw_value.cast_mut().cast()) };
        Self(
            holder,
            resource::host_copy(raw_value).expect("host texture"),
        )
    }

    fn guest(&self) -> This {
        self.0.as_raw().cast()
    }

    /// The title's objects of `descs` at `addresses` of its alias pool, in
    /// no layout: all made before the first has a host copy, as the title
    /// does.
    fn in_pool<const N: usize>(members: [(usize, &D3D12_RESOURCE_DESC1); N]) -> [Self; N] {
        members
            .map(|(address, descriptor)| Self::made_in_pool(address, descriptor))
            .map(|holder| {
                let duplicate = resource::host_copy(holder.as_raw().cast()).expect("host texture");
                Self(holder, duplicate)
            })
    }

    /// The title's object of `desc` at `address` of its alias pool, with no
    /// host copy.
    fn made_in_pool(address: usize, descriptor: &D3D12_RESOURCE_DESC1) -> IUnknown {
        let mut raw_value = null();
        let device = ptr::without_provenance::<u8>(8); // Only compared with null.
        let created = resource::create_at_address(
            device.cast(),
            address as u64,
            from_ref(descriptor).cast(),
            LAYOUT_UNDEFINED,
            null(),
            &resource::PAGEABLE_IIDS[0],
            &mut raw_value,
        );
        assert_eq!(created, S_OK);
        // As in `new`.
        unsafe { IUnknown::from_raw(raw_value.cast_mut().cast()) }
    }

    fn entry(
        &self,
        origin: (u32, u32, u32),
        destination: (u32, u32, u32),
        flag_bits: u32,
    ) -> TextureRecord {
        TextureRecord {
            sync: [origin.0, destination.0],
            access: [origin.1, destination.1],
            layout: [origin.2, destination.2],
            resource: self.guest() as usize,
            sub: WHOLE,
            flags: flag_bits,
            _pad: 0,
        }
    }
}

fn title_barrier(host_list: &HostList, record: TextureRecord) {
    title_barriers(host_list, &[record]);
}

fn title_barriers(host_list: &HostList, entries: &[TextureRecord]) {
    let group = Group {
        kind: GROUP_TEXTURE,
        count: entries.len() as u32,
        records: entries.as_ptr().cast(),
    };
    title_groups(host_list, 1, from_ref(&group).cast());
}

// Host::execute drains its info queue before returning; observe messages as emitted.
unsafe extern "system" fn message(
    _: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    d3_d12_message_id: D3D12_MESSAGE_ID,
    description: PCSTR,
    context: *mut ffi::c_void,
) {
    if severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0
        || d3_d12_message_id == D3D12_MESSAGE_ID_INVALID_BARRIER_ACCESS
    {
        // Each registration passes its own static AtomicI32, valid even during teardown.
        let error = unsafe { &*context.cast::<AtomicI32>() };
        if error
            .compare_exchange(-1, d3_d12_message_id.0, Relaxed, Relaxed)
            .is_ok()
            && !description.is_null()
        {
            use std::io::Write;
            // The info queue supplies a NUL-terminated description for this callback.
            let contents = unsafe { CStr::from_ptr(description.as_ptr().cast()) };
            let _ = writeln!(
                io::stderr().lock(),
                "D3D12 ID {}: {}",
                d3_d12_message_id.0,
                contents.to_string_lossy()
            );
        }
    }
}

struct Callback(ID3D12InfoQueue1, u32, &'static AtomicI32);
impl Callback {
    fn listen(host: &Host, error: &'static AtomicI32) -> Option<Self> {
        let queue = host.device.cast::<ID3D12InfoQueue1>().ok()?;
        error.store(-1, Relaxed);
        let mut cookie = 0;
        unsafe {
            queue.RegisterMessageCallback(
                Some(message),
                D3D12_MESSAGE_CALLBACK_FLAG_NONE,
                from_ref(error).cast_mut().cast(),
                &mut cookie,
            )
        }
        .unwrap();
        Some(Self(queue, cookie, error))
    }

    fn assert_clean(&self) {
        assert_eq!(self.2.load(Relaxed), -1, "D3D12 validation message ID");
    }
}
impl Drop for Callback {
    fn drop(&mut self) {
        let _ = unsafe { self.0.UnregisterMessageCallback(self.1) };
    }
}

/// A pool of parts of `POOL_PART` bytes that show the same pages.
static POOL_PART: AtomicUsize = AtomicUsize::new(0);
static POOL_AT: AtomicUsize = AtomicUsize::new(0);

fn parts_share(origin: usize, destination: usize, output: &mut Vec<(usize, [usize; 2])>) -> bool {
    let (base, piece) = (POOL_AT.load(Relaxed), POOL_PART.load(Relaxed));
    output.extend(
        (origin..destination)
            .step_by(64 << 10)
            .map(|index| (index, [1, (index - base) % piece])),
    );
    true
}

/// The title places its pool at `base`, of `parts` parts.
fn place_pool(base: usize, pieces: usize) {
    let (category, flag_bits, protect) = POOL;
    let length = pieces * POOL_PART.load(Relaxed);
    regions::reserved(base, length, category, flag_bits, protect, false);
}

/// Whether a pool shares by what it needs is decided once for a placement
/// of it, before a host copy of any member is made; a placement after one
/// that shares does too.
#[test]
#[ignore = "requires a discrete NVIDIA card with a budget of 10 GiB to under 16 GiB on Windows; run in isolation without VELO_ALIAS_SHARE"]
fn a_placement_of_the_pool_shares_by_its_need_on_hardware() {
    if host().is_none() {
        eprintln!("skipped: no D3D12 host with enhanced barriers here");
        return;
    }
    let Some(allowance) = crate::cardmem::figures().map(|item| item.budget) else {
        eprintln!("skipped: the card gives no memory figures");
        return;
    };
    if !crate::cardmem::may_share_by_need() || !(10 << 30..16 << 30).contains(&allowance) {
        eprintln!(
            "skipped: needs a discrete NVIDIA card with a budget of 10 GiB to under 16 GiB on Windows,              without VELO_ALIAS_SHARE (budget here: {} MB)",
            allowance >> 20
        );
        return;
    }
    const PART: usize = 1 << 30;
    let member = |side: u32| D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(side),
        Height: side,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let (small, large) = (member(64), member(8192));
    let many = (allowance / 3).div_ceil(512 << 20) as usize;
    let base = 0x7000_0000_0000usize;
    POOL_AT.store(base, Relaxed);
    POOL_PART.store(PART, Relaxed);
    regions::mapped_pages_from(parts_share);

    place_pool(base, many + 2);
    let [first] = TitleTexture::in_pool([(base, &small)]);
    assert!(!first.1.pooled() && !crate::cardmem::share_pool());
    let late: Vec<_> = (2..many + 2)
        .map(|piece| TitleTexture::made_in_pool(base + piece * PART, &large))
        .collect();
    let [second] = TitleTexture::in_pool([(base + PART, &small)]);
    assert!(!second.1.pooled() && !crate::cardmem::share_pool());
    drop((first, second));

    place_pool(base, many + 2);
    let [first] = TitleTexture::in_pool([(base, &small)]);
    assert!(first.1.pooled() && crate::cardmem::share_pool());
    drop((first, late));

    place_pool(base, many + 2);
    let [first] = TitleTexture::in_pool([(base, &small)]);
    assert!(first.1.pooled() && crate::cardmem::share_pool());
}

/// The title's members of a pool that shares memory, through the calls the
/// title makes: one is filled, another of the same pages is discarded into
/// a layout shaders read, part of it is written, and the rest must be zero.
/// With no discard it holds the first one's texels, which shows the two do
/// share memory here.
#[test]
#[ignore = "requires hardware D3D12 enhanced barriers and VELO_D3D12_DEBUG=1; run in isolation"]
fn a_pooled_texture_discarded_for_shaders_reads_zero_on_hardware() {
    // Read once, at the first host copy in a pool. (Run in isolation.)
    unsafe { std::env::set_var("VELO_ALIAS_SHARE", "1") };
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!("D3D12 adapter: {}", wait_test_support::adapter_name(host));
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR)
        .expect("enable VELO_D3D12_DEBUG=1 with Windows Graphics Tools installed");
    const HALF: usize = 64 << 20;
    // Never given back: the title's memory outlives its resources.
    let space_left = std::alloc::Layout::from_size_align(2 * HALF, 64 << 10).unwrap();
    let base = unsafe { std::alloc::alloc_zeroed(space_left) } as usize;
    assert_ne!(base, 0);
    POOL_AT.store(base, Relaxed);
    POOL_PART.store(HALF, Relaxed);
    regions::mapped_pages_from(parts_share);

    const NOTHING: (u32, u32, u32) = (SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED);
    const TARGET: (u32, u32, u32) = (
        SYNC_RENDER_TARGET,
        ACCESS_RENDER_TARGET,
        LAYOUT_RENDER_TARGET,
    );
    const UNORDERED: (u32, u32, u32) = (
        SYNC_COMPUTE_SHADING,
        ACCESS_UNORDERED_ACCESS,
        LAYOUT_UNORDERED_ACCESS,
    );
    const READ: (u32, u32, u32) = (
        SYNC_ALL_SHADING,
        ACCESS_SHADER_RESOURCE,
        LAYOUT_SHADER_RESOURCE,
    );
    const COPY_TO: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_DEST, LAYOUT_COPY_DEST);
    const COPY_FROM: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_SOURCE, LAYOUT_COPY_SOURCE);
    let (rt, ua) = (
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    );
    let (typed, typeless) = (
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS,
    );
    // 8 bytes a texel: 16 MiB flat, past one copy of zeros; 16 MiB deep.
    let shaped = |deep: bool, format, flag_bits| D3D12_RESOURCE_DESC1 {
        Dimension: if deep {
            D3D12_RESOURCE_DIMENSION_TEXTURE3D
        } else {
            D3D12_RESOURCE_DIMENSION_TEXTURE2D
        },
        Width: if deep { 256 } else { 2048 },
        Height: if deep { 256 } else { 1024 },
        DepthOrArraySize: if deep { 32 } else { 1 },
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: flag_bits,
        ..Default::default()
    };
    let filler = D3D12_RESOURCE_DESC1 {
        Height: 3072,
        ..shaped(false, typed, rt | ua)
    };
    const DISCARD: u32 = 1;
    const WRITTEN: usize = 512;
    for (subject, descriptor, destination, flag_bits, zero) in [
        ("no discard", shaped(false, typed, ua), UNORDERED, 0, false),
        (
            "target, unordered",
            shaped(false, typed, rt | ua),
            UNORDERED,
            DISCARD,
            true,
        ),
        (
            "target, read",
            shaped(false, typed, rt | ua),
            READ,
            DISCARD,
            true,
        ),
        (
            "unordered only",
            shaped(false, typed, ua),
            UNORDERED,
            DISCARD,
            true,
        ),
        (
            "volume, unordered only",
            shaped(true, typed, ua),
            UNORDERED,
            DISCARD,
            true,
        ),
        (
            "typeless, unordered only",
            shaped(false, typeless, ua),
            UNORDERED,
            DISCARD,
            true,
        ),
    ] {
        // The title's pool is placed anew, and its members made, before one is used.
        place_pool(base, 2);
        let [first, second] = TitleTexture::in_pool([(base, &filler), (base + HALF, &descriptor)]);
        assert!(
            first.1.pooled() && second.1.pooled(),
            "placed in the pool's heap"
        );

        let list = host.new_list().unwrap();
        list.mark_work();
        title_barrier(&list, first.entry(NOTHING, TARGET, DISCARD));
        let rtv = host.rtv(0, Some(&first.1.texture), None);
        unsafe { list.list.ClearRenderTargetView(rtv, &[0.75; 4], None) };
        // One is let go and the other taken into use in one call, with no
        // wait for the first's draws but its own.
        title_barriers(
            &list,
            &[
                first.entry(TARGET, NOTHING, 0),
                second.entry(NOTHING, destination, flag_bits),
            ],
        );
        callback.assert_clean();
        // What the title writes then stands: a run of texels of the first's.
        title_barriers(&list, &[second.entry(destination, COPY_TO, 0)]);
        let stored = [0x3Cu8; WRITTEN];
        let (source, raw_bytes) = list.upload(host, WRITTEN as u64).unwrap();
        unsafe { raw_bytes.copy_from(stored.as_ptr(), WRITTEN) };
        let location = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(&second.1.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let origin = D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { std::mem::transmute_copy(&source) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: descriptor.Format,
                        Width: (WRITTEN / 8) as u32,
                        Height: 1,
                        Depth: 1,
                        RowPitch: WRITTEN as u32,
                    },
                },
            },
        };
        // Both are borrowed, and outlive the synchronous submission.
        super::flush(&list);
        unsafe {
            list.list
                .CopyTextureRegion(&location, 0, 0, 0, &origin, None)
        };
        title_barrier(&list, second.entry(COPY_TO, COPY_FROM, 0));
        super::flush(&list);
        let (buffer, positioned) =
            crate::capture::read_back(&host.device, &list.list, &second.1.texture).unwrap();
        let shape = positioned.Footprint;
        let table_rows = (shape.Height * shape.Depth) as usize;
        let (table_row, pitch) = (shape.Width as usize * 8, shape.RowPitch as usize);
        let mut texels = vec![0xAAu8; table_row * table_rows];
        list.defer_read_back(buffer, texels.as_mut_ptr(), [table_row, table_rows, pitch]);
        list.close();
        host.execute(&[&list]);
        callback.assert_clean();
        assert_eq!(texels[..WRITTEN], stored, "{subject}: what the title wrote");
        let stale = texels[WRITTEN..]
            .iter()
            .filter(|&&texel| texel != 0)
            .count();
        eprintln!("{subject}: {stale} of {} bytes not zero", texels.len());
        if zero {
            assert_eq!(
                stale, 0,
                "{subject}: bytes that hold another member's texels"
            );
        } else {
            assert_ne!(stale, 0, "{subject}: the two members do not share memory");
        }
    }
}

/// The title places its pool again while view slots still show members of
/// the one before: a slot whose view has ended lets go of its resource, one
/// whose view is live goes on showing it, and the old heap goes with the
/// last of them. Slots that show anything else are left as they are.
#[test]
#[ignore = "requires hardware D3D12 enhanced barriers and VELO_D3D12_DEBUG=1; run in isolation"]
fn a_replaced_pool_goes_once_no_live_view_shows_it_on_hardware() {
    use crate::{descriptor, hostmem};
    // Read once, at the first host copy in a pool. (Run in isolation.)
    unsafe { std::env::set_var("VELO_ALIAS_SHARE", "1") };
    let host = host().expect("D3D12 host with enhanced barriers");
    const HALF: usize = 64 << 20;
    // Never given back: the title's memory outlives its resources.
    let space_left = std::alloc::Layout::from_size_align(2 * HALF, 64 << 10).unwrap();
    let base = unsafe { std::alloc::alloc_zeroed(space_left) } as usize;
    assert_ne!(base, 0);
    POOL_AT.store(base, Relaxed);
    POOL_PART.store(HALF, Relaxed);
    regions::mapped_pages_from(parts_share);
    let member = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 256,
        Height: 256,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    // Two members with pages of their own, in either placement.
    let members = [(base, &member), (base + (16 << 20), &member)];

    // The title's description is followed by words of its own (zeros here).
    let desc = [descriptor::HeapDesc::views(8); 2];
    let mut views = null();
    let created = descriptor::create_heap(
        null(),
        desc.as_ptr(),
        &resource::PAGEABLE_IIDS[0],
        &mut views,
    );
    assert_eq!(created, S_OK);
    // As in `TitleTexture::new`.
    let _views = unsafe { IUnknown::from_raw(views.cast_mut().cast()) };
    let views = descriptor::heap(views);
    let slots = views.host().expect("a host view heap");
    // Listened to from here: the layer reports the size of the host's view
    // heap, past what D3D12 promises and taken by the driver.
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR)
        .expect("enable VELO_D3D12_DEBUG=1 with Windows Graphics Tools installed");
    let show = |slot: u32, texture: &TitleTexture| {
        descriptor::create_srv(null(), texture.guest(), null(), views.handle(slot).unwrap());
        assert_eq!(
            slots.kept_by(slot).as_ref(),
            Some(&texture.1.texture),
            "slot {slot}"
        );
    };
    const ENDED: u32 = 1;
    const LIVE: u32 = 2;
    const ALONE: u32 = 3;
    const NEXT: u32 = 4;

    place_pool(base, 2);
    let [ended, alive] = TitleTexture::in_pool(members);
    let alone = TitleTexture::new(
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D12_RESOURCE_FLAG_NONE,
        1,
        D3D12_RESOURCE_STATE_COMMON,
    );
    show(ENDED, &ended);
    show(LIVE, &alive);
    show(ALONE, &alone);
    let location = crate::poolheap::heap_of(&alive.1.texture).expect("placed in the pool's heap");
    assert_eq!(crate::poolheap::heap_of(&ended.1.texture), Some(location));
    assert_eq!(crate::poolheap::heap_of(&alone.1.texture), None);
    // The memory report's figure for the pool's heaps: one counts until the
    // host destroys it.
    let shared = || {
        let retained = hostmem::now().largest(hostmem::Place::Card);
        let pool = |p: &&(hostmem::Pool, u64)| matches!(p.0, hostmem::Pool::AliasPool);
        retained
            .iter()
            .find(pool)
            .map_or(0, |this_retained| this_retained.1)
    };
    let single = shared();
    assert_ne!(single, 0);

    // The live one has texels to be found after the pool is placed again.
    const NOTHING: (u32, u32, u32) = (SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED);
    const TARGET: (u32, u32, u32) = (
        SYNC_RENDER_TARGET,
        ACCESS_RENDER_TARGET,
        LAYOUT_RENDER_TARGET,
    );
    const COPY_FROM: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_SOURCE, LAYOUT_COPY_SOURCE);
    let list = host.new_list().unwrap();
    list.mark_work();
    title_barrier(&list, alive.entry(NOTHING, TARGET, 1));
    let rtv = host.rtv(0, Some(&alive.1.texture), None);
    unsafe { list.list.ClearRenderTargetView(rtv, &[1.0; 4], None) };
    title_barrier(&list, alive.entry(TARGET, COPY_FROM, 0));
    list.close();
    host.execute(&[&list]);
    drop(list);
    callback.assert_clean();

    drop(ended);
    place_pool(base, 2);
    let [following, _other] = TitleTexture::in_pool(members);
    show(NEXT, &following);
    assert_ne!(
        crate::poolheap::heap_of(&following.1.texture),
        Some(location)
    );
    assert_eq!(shared(), 2 * single);

    // A submission looks at the slots.
    let list = host.new_list().unwrap();
    list.mark_work();
    let (buffer, positioned) =
        crate::capture::read_back(&host.device, &list.list, &alive.1.texture).unwrap();
    let shape = positioned.Footprint;
    let (table_row, table_rows) = (shape.Width as usize * 8, shape.Height as usize);
    let mut texels = vec![0u16; table_row / 2 * table_rows];
    list.defer_read_back(
        buffer,
        texels.as_mut_ptr().cast(),
        [table_row, table_rows, shape.RowPitch as usize],
    );
    list.close();
    host.execute(&[&list]);
    drop(list);
    callback.assert_clean();
    let white = 0x3C00;
    assert!(
        texels.iter().all(|&texel| texel == white),
        "the live member's texels"
    );
    assert_eq!(slots.kept_by(ENDED), None);
    let still = |slot: u32, texture: &TitleTexture| {
        assert_eq!(
            slots.kept_by(slot).as_ref(),
            Some(&texture.1.texture),
            "slot {slot}"
        );
    };
    still(LIVE, &alive);
    still(ALONE, &alone);
    still(NEXT, &following);

    // The next look changes nothing while the live one is there.
    let later = crate::host::now_ms() + 10_000;
    host.let_replaced_pools_go_at(later);
    still(LIVE, &alive);
    assert_eq!(shared(), 2 * single);

    // The title releases it: its view ends, and the heap goes.
    drop(alive);
    host.let_replaced_pools_go_at(later + 10_000);
    assert_eq!(slots.kept_by(LIVE), None);
    host.let_replaced_pools_go_at(later + 20_000);
    assert_eq!(shared(), single);
    still(ALONE, &alone);
    still(NEXT, &following);
    assert!(following.1.pooled());
    callback.assert_clean();
}

/// End-to-end hardware verification of `W5B-1a` (`HostTexture` cached
/// `ZeroCopyPlan`, persistent CPU RTV arena handles, `HostList::stated_all`,
/// and `DZ-1` `(SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED)` + companion
/// `Global::FULL`) across both cold first-use initialization and warm cached
/// second-pass reuse on 16 MiB 2D/3D/typeless pooled textures.
#[test]
#[ignore = "requires hardware D3D12 enhanced barriers; run in isolation"]
fn w5b_cached_discard_zero_rtv_and_copy_plan_zeroes_on_hardware() {
    unsafe { std::env::set_var("VELO_ALIAS_SHARE", "1") };
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!("D3D12 adapter: {}", wait_test_support::adapter_name(host));
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);
    let check_cb = || {
        if let Some(cb) = &callback {
            cb.assert_clean();
        }
        unsafe { host.device.GetDeviceRemovedReason() }.expect("device removed");
    };

    const HALF: usize = 64 << 20;
    let space_left = std::alloc::Layout::from_size_align(2 * HALF, 64 << 10).unwrap();
    let base = unsafe { std::alloc::alloc_zeroed(space_left) } as usize;
    assert_ne!(base, 0);
    POOL_AT.store(base, Relaxed);
    POOL_PART.store(HALF, Relaxed);
    regions::mapped_pages_from(parts_share);

    const NOTHING: (u32, u32, u32) = (SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED);
    const TARGET: (u32, u32, u32) = (
        SYNC_RENDER_TARGET,
        ACCESS_RENDER_TARGET,
        LAYOUT_RENDER_TARGET,
    );
    const UNORDERED: (u32, u32, u32) = (
        SYNC_COMPUTE_SHADING,
        ACCESS_UNORDERED_ACCESS,
        LAYOUT_UNORDERED_ACCESS,
    );
    const READ: (u32, u32, u32) = (
        SYNC_ALL_SHADING,
        ACCESS_SHADER_RESOURCE,
        LAYOUT_SHADER_RESOURCE,
    );
    const COPY_TO: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_DEST, LAYOUT_COPY_DEST);
    const COPY_FROM: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_SOURCE, LAYOUT_COPY_SOURCE);
    let (rt, ua) = (
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    );
    let (typed, typeless) = (
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS,
    );
    let shaped = |deep: bool, format, flag_bits| D3D12_RESOURCE_DESC1 {
        Dimension: if deep {
            D3D12_RESOURCE_DIMENSION_TEXTURE3D
        } else {
            D3D12_RESOURCE_DIMENSION_TEXTURE2D
        },
        Width: if deep { 256 } else { 2048 },
        Height: if deep { 256 } else { 1024 },
        DepthOrArraySize: if deep { 32 } else { 1 },
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Flags: flag_bits,
        ..Default::default()
    };
    let filler = D3D12_RESOURCE_DESC1 {
        Height: 3072,
        ..shaped(false, typed, rt | ua)
    };
    const DISCARD: u32 = 1;
    const WRITTEN: usize = 512;

    for (subject, descriptor, destination, is_rtv) in [
        (
            "target, unordered",
            shaped(false, typed, rt | ua),
            UNORDERED,
            true,
        ),
        ("target, read", shaped(false, typed, rt | ua), READ, true),
        (
            "unordered only (16 MiB > 8 MiB zero_boxes)",
            shaped(false, typed, ua),
            UNORDERED,
            false,
        ),
        (
            "volume 3D, unordered only",
            shaped(true, typed, ua),
            UNORDERED,
            false,
        ),
        (
            "typeless, unordered only",
            shaped(false, typeless, ua),
            UNORDERED,
            false,
        ),
    ] {
        place_pool(base, 2);
        let [first, second] = TitleTexture::in_pool([(base, &filler), (base + HALF, &descriptor)]);
        assert!(
            first.1.pooled() && second.1.pooled(),
            "{subject}: placed in pool heap"
        );

        // Run TWICE on the exact same `HostTexture` instance (`second`):
        // pass 0 exercises cold cache initialization, pass 1 exercises warm cached RTV / ZeroCopyPlan!
        for pass in 0..2 {
            let list = host.new_list().unwrap();
            list.mark_work();
            title_barrier(&list, first.entry(NOTHING, TARGET, DISCARD));
            super::flush(&list);
            let rtv = host.rtv(0, Some(&first.1.texture), None);
            unsafe { list.list.ClearRenderTargetView(rtv, &[0.75; 4], None) };
            title_barriers(
                &list,
                &[
                    first.entry(TARGET, NOTHING, 0),
                    second.entry(NOTHING, destination, DISCARD),
                ],
            );
            check_cb();
            if is_rtv || second.1.s3_upgraded_rtv() {
                assert!(
                    second.1.ensure_clear_rtvs().is_some(),
                    "{subject} pass {pass}: cached RTVs ready"
                );
            } else {
                assert!(
                    second.1.cached_zero_copy_plan().is_some(),
                    "{subject} pass {pass}: cached ZeroCopyPlan ready"
                );
            }
            assert!(
                list.layout_of_now(&second.1, 0).is_some(),
                "{subject} pass {pass}: stated_all recorded layout"
            );

            title_barriers(&list, &[second.entry(destination, COPY_TO, 0)]);
            super::flush(&list);
            let stored = [if pass == 0 { 0x3Cu8 } else { 0x5Au8 }; WRITTEN];
            let (source, raw_bytes) = list.upload(host, WRITTEN as u64).unwrap();
            unsafe { raw_bytes.copy_from(stored.as_ptr(), WRITTEN) };
            let location = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(&second.1.texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let origin = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(&source) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: descriptor.Format,
                            Width: (WRITTEN / 8) as u32,
                            Height: 1,
                            Depth: 1,
                            RowPitch: WRITTEN as u32,
                        },
                    },
                },
            };
            unsafe {
                list.list
                    .CopyTextureRegion(&location, 0, 0, 0, &origin, None)
            };
            title_barrier(&list, second.entry(COPY_TO, COPY_FROM, 0));
            super::flush(&list);
            let (buffer, positioned) =
                crate::capture::read_back(&host.device, &list.list, &second.1.texture).unwrap();
            let shape = positioned.Footprint;
            let table_rows = (shape.Height * shape.Depth) as usize;
            let (table_row, pitch) = (shape.Width as usize * 8, shape.RowPitch as usize);
            let mut texels = vec![0xAAu8; table_row * table_rows];
            list.defer_read_back(buffer, texels.as_mut_ptr(), [table_row, table_rows, pitch]);
            list.close();
            host.execute(&[&list]);
            check_cb();
            assert_eq!(
                texels[..WRITTEN],
                stored,
                "{subject} pass {pass}: written prefix"
            );
            let stale = texels[WRITTEN..]
                .iter()
                .filter(|&&texel| texel != 0)
                .count();
            eprintln!(
                "{subject} pass {pass}: {stale} of {} bytes not zero",
                texels.len()
            );
            assert_eq!(
                stale, 0,
                "{subject} pass {pass}: all remaining 16 MiB texels zeroed"
            );
        }
    }
}
