use super::*;
use crate::host;
use std::ffi::CStr;
use velo_formats::texture::{Desc, Dimension, Swizzle};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

const FORMATS: &[(DXGI_FORMAT, u32, u32)] = &[
    (DXGI_FORMAT_R8_UNORM, 1, 1),
    (DXGI_FORMAT_R16_UNORM, 2, 1),
    (DXGI_FORMAT_R8G8B8A8_UNORM, 4, 1),
    (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, 1),
    (DXGI_FORMAT_R32G32B32A32_FLOAT, 16, 1),
    (DXGI_FORMAT_BC1_UNORM, 8, 4),
    (DXGI_FORMAT_BC2_UNORM, 16, 4),
    (DXGI_FORMAT_BC3_UNORM, 16, 4),
    (DXGI_FORMAT_BC4_UNORM, 8, 4),
    (DXGI_FORMAT_BC5_UNORM, 16, 4),
    (DXGI_FORMAT_BC6H_UF16, 16, 4),
    (DXGI_FORMAT_BC7_UNORM, 16, 4),
];

fn next(random_seed: &mut u32) -> u32 {
    *random_seed ^= *random_seed << 13;
    *random_seed ^= *random_seed >> 17;
    *random_seed ^= *random_seed << 5;
    *random_seed
}

fn blackwell_device() -> ID3D12Device {
    // SAFETY: factory and adapter methods fill owned COM references.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            i += 1;
            let descriptor = adapter.GetDesc1().unwrap();
            let name = String::from_utf16_lossy(&descriptor.Description)
                .trim_end_matches('\0')
                .to_owned();
            if descriptor.VendorId == 0x10de
                && name.contains("RTX PRO 6000")
                && name.contains("Blackwell")
            {
                println!(
                    "GB202 adapter {name} ({:04x}:{:04x})",
                    descriptor.VendorId, descriptor.DeviceId
                );
                let mut device = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
                return device.unwrap();
            }
        }
    }
    panic!("the GB202 test requires NVIDIA RTX PRO 6000 Blackwell");
}

#[test]
#[ignore = "requires a native GB202 D3D12 adapter"]
fn gb202_sw4kb_bit_exact() {
    let device = blackwell_device();
    let pipeline = Pipeline::new(&device).expect("cs_5_1 pipeline");
    // SAFETY: the device is live and the handles and resources are retained
    // through each fence. The CPU only reads mapped output after completion.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .unwrap();
        let allocator: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
            .unwrap();
        list.Close().unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        let mut random_seed = 0x94c4_af43;
        let (mut surfaces, mut subresources, mut tails, mut compared) = (0u64, 0u64, 0u64, 0u64);
        for &(format, element_bytes, block) in FORMATS {
            // Tiny, odd, rectangular, and larger arrays. BC mip 0 is
            // block-aligned, while later mips reach partial blocks.
            for (width, height, depth) in [(1, 1, 1), (23, 67, 2), (271, 131, 3), (641, 259, 1)] {
                let width = (width + next(&mut random_seed) % 5).next_multiple_of(block);
                let height = (height + next(&mut random_seed) % 5).next_multiple_of(block);
                let levels = width.max(height).ilog2() + 1;
                let layout = Layout::new(&Desc {
                    dimension: Dimension::Tex2d,
                    width,
                    height,
                    depth,
                    mips: levels,
                    element_bytes,
                    block,
                    samples: 1,
                    swizzle: Swizzle::SW_4KB_S,
                })
                .unwrap();
                let descriptor = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(width),
                    Height: height,
                    DepthOrArraySize: depth as u16,
                    MipLevels: levels as u16,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                };
                let mut raw_bytes = vec![0; layout.size as usize];
                for byte in &mut raw_bytes {
                    *byte = next(&mut random_seed) as u8;
                }
                let mut mips = Vec::new();
                for slice in 0..depth {
                    for level in 0..levels {
                        let subresource = slice * levels + level;
                        let (mut footprint, mut table_rows, mut row_bytes, mut total) =
                            Default::default();
                        device.GetCopyableFootprints(
                            &descriptor,
                            subresource,
                            1,
                            0,
                            Some(&mut footprint),
                            Some(&mut table_rows),
                            Some(&mut row_bytes),
                            Some(&mut total),
                        );
                        assert_ne!(total, u64::MAX);
                        let mip_level = Mip::plan(
                            &layout,
                            level,
                            slice,
                            0,
                            raw_bytes.len(),
                            subresource,
                            footprint,
                            table_rows,
                            row_bytes,
                        )
                        .expect("supported test subresource");
                        tails += u64::from(layout.mips[level as usize].tail.is_some());
                        mips.push(mip_level);
                    }
                }
                let packed = PackedMips::new(mips).unwrap();
                const UPLOAD_OFFSET: u64 = 4096;
                let buffer = |size, heap, current_state, flag_bits| {
                    committed_buffer(&device, size, heap, current_state, flag_bits)
                        .unwrap()
                        .1
                };
                let upload = buffer(
                    UPLOAD_OFFSET + packed.upload_len,
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    D3D12_RESOURCE_FLAG_NONE,
                );
                let staged = buffer(
                    packed.upload_len,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_FLAG_NONE,
                );
                let output = buffer(
                    packed.output_len,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                );
                let readback = buffer(
                    packed.output_len,
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_FLAG_NONE,
                );
                let mut mapped = std::ptr::null_mut();
                upload
                    .Map(0, Some(&D3D12_RANGE::default()), Some(&mut mapped))
                    .unwrap();
                packed.fill_upload(mapped.cast::<u8>().add(UPLOAD_OFFSET as usize), &raw_bytes);
                upload.Unmap(0, None);
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                packed.record(
                    &pipeline,
                    &list,
                    (&upload, UPLOAD_OFFSET),
                    (&staged, &output),
                );
                list.CopyBufferRegion(&readback, 0, &output, 0, packed.output_len);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                surfaces += 1;
                queue.Signal(&fence, surfaces).unwrap();
                fence.SetEventOnCompletion(surfaces, event).unwrap();
                assert_eq!(WaitForSingleObject(event, 30_000), WAIT_OBJECT_0);
                device.GetDeviceRemovedReason().unwrap();

                readback.Map(0, None, Some(&mut mapped)).unwrap();
                let actual =
                    std::slice::from_raw_parts(mapped.cast::<u8>(), packed.output_len as usize);
                for mip_level in &packed.mips {
                    let (level, slice) = (
                        mip_level.subresource % levels,
                        mip_level.subresource / levels,
                    );
                    let begin = mip_level.footprint.Offset as usize;
                    let length = mip_level.output_len() as usize;
                    let mut expected = vec![0; length];
                    layout
                        .detile(
                            &raw_bytes,
                            level,
                            slice,
                            &mut expected,
                            mip_level.constants.row_pitch as usize,
                            length,
                        )
                        .unwrap();
                    if let Some(first) = actual[begin..begin + length]
                        .iter()
                        .zip(&expected)
                        .position(|(left, right)| left != right)
                    {
                        panic!(
                            "{format:?} {width}x{height} slice {slice} mip {level} offset {first:#x}: GPU {:02x}, CPU {:02x}",
                            actual[begin + first],
                            expected[first],
                        );
                    }
                    compared += length as u64;
                    subresources += 1;
                }
                readback.Unmap(0, Some(&D3D12_RANGE::default()));
            }
        }
        CloseHandle(event).unwrap();
        assert!(tails > 0 && compared > 0);
        println!(
            "SW_4KB_S 100.0% equal: {} formats, {surfaces} surfaces, {subresources} subresources, {tails} mip tails, {compared} bytes",
            FORMATS.len()
        );
    }
}

fn check_debug_messages(device: &ID3D12Device, context: &str) -> (bool, u64) {
    let Ok(details) = device.cast::<ID3D12InfoQueue>() else {
        return (false, 0);
    };
    let mut bad = 0u64;
    // SAFETY: queries stored D3D12 debug layer messages on a live InfoQueue.
    unsafe {
        let total = details.GetNumStoredMessages();
        for index in 0..total {
            let mut length = 0usize;
            if details.GetMessage(index, None, &mut length).is_ok() && length > 0 {
                let mut buffer = vec![0u8; length];
                let notice = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if details.GetMessage(index, Some(notice), &mut length).is_ok() {
                    let sev = (*notice).Severity;
                    if sev == D3D12_MESSAGE_SEVERITY_CORRUPTION
                        || sev == D3D12_MESSAGE_SEVERITY_ERROR
                        || sev == D3D12_MESSAGE_SEVERITY_WARNING
                    {
                        let contents =
                            CStr::from_ptr((*notice).pDescription.cast()).to_string_lossy();
                        eprintln!("D3D12 debug [{context}] ({sev:?}): {contents}");
                        bad += 1;
                    }
                }
            }
        }
        details.ClearStoredMessages();
    }
    (true, bad)
}

fn blackwell_agility_device() -> (ID3D12Device, bool, &'static str) {
    // SAFETY: loads Agility SDK 1.620.2 (`.\D3D12\D3D12Core.dll` + `d3d12SDKLayers.dll`) via
    // `ID3D12SDKConfiguration1::CreateDeviceFactory`, falling back to system D3D12 if needed.
    unsafe {
        let dxgi: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let mut i = 0;
        while let Ok(adapter) = dxgi.EnumAdapters1(i) {
            i += 1;
            let descriptor = adapter.GetDesc1().unwrap();
            let name = String::from_utf16_lossy(&descriptor.Description)
                .trim_end_matches('\0')
                .to_owned();
            if descriptor.VendorId == 0x10de
                && name.contains("RTX PRO 6000")
                && name.contains("Blackwell")
            {
                println!(
                    "GB202 adapter {name} ({:04x}:{:04x})",
                    descriptor.VendorId, descriptor.DeviceId
                );
                let mut config: Option<ID3D12SDKConfiguration1> = None;
                if D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config).is_ok()
                    && let Some(config) = config
                    && let Ok(factory) = config.CreateDeviceFactory::<_, ID3D12DeviceFactory>(
                        620,
                        windows::core::s!(".\\D3D12\\"),
                    )
                {
                    let debug_on =
                        match factory.GetConfigurationInterface::<ID3D12Debug>(&CLSID_D3D12Debug) {
                            Ok(debug) => {
                                debug.EnableDebugLayer();
                                true
                            }
                            Err(error) => {
                                println!(
                                    "Agility ID3D12Debug unavailable on host ({}): {}",
                                    error.code(),
                                    error.message()
                                );
                                false
                            }
                        };
                    let mut device: Option<ID3D12Device> = None;
                    factory
                        .CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)
                        .expect("Agility 1.620.2 CreateDevice on GB202");
                    return (device.unwrap(), debug_on, "agility-1.620.2");
                }
                let mut debug: Option<ID3D12Debug> = None;
                let debug_on = if D3D12GetDebugInterface(&mut debug).is_ok()
                    && let Some(debug) = debug
                {
                    debug.EnableDebugLayer();
                    true
                } else {
                    false
                };
                let mut device = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).unwrap();
                return (device.unwrap(), debug_on, "system");
            }
        }
    }
    panic!("the GB202 test requires NVIDIA RTX PRO 6000 Blackwell");
}

#[test]
#[ignore = "requires a native GB202 D3D12 adapter"]
fn gb202_bg_compute_common_sw4kb_bit_exact_zero_churn_zero_direct_wait() {
    let (device, debug_requested, runtime_route) = blackwell_agility_device();
    println!("D3D12 route: {runtime_route} (debug_requested={debug_requested})");
    let device10: ID3D12Device10 = device.cast().expect("ID3D12Device10 required");
    // Use an 8 MiB ring so 16+ MB across 48 surfaces wraps the ring multiple times
    // and also exercises clean ring-full fallback -> recovery without per-batch allocations.
    const TEST_RING_BYTES: u64 = 8 << 20;
    let mut background_untiler =
        BgUntiler::new(&device, TEST_RING_BYTES).expect("BgUntiler on GB202");
    let expected_input_heap = if gpu_upload_supported(&device) {
        D3D12_HEAP_TYPE_GPU_UPLOAD
    } else {
        D3D12_HEAP_TYPE_UPLOAD
    };
    assert_eq!(
        background_untiler.input_heap_type, expected_input_heap,
        "input ring must select GPU_UPLOAD when OPTIONS16.GPUUploadHeapSupported (WDDM 3.2+), else clean UPLOAD fallback"
    );
    println!(
        "BgUntiler input_heap_type={:?} (gpu_upload_supported={})",
        background_untiler.input_heap_type,
        gpu_upload_supported(&device)
    );
    assert_eq!(
        background_untiler.committed_buffers, 2,
        "exactly 2 persistent ring buffers allocated at init"
    );

    // SAFETY: live GB202 D3D12Device10, persistent placed texture heap, and synchronized readback.
    unsafe {
        let texture_heap_descriptor = D3D12_HEAP_DESC {
            SizeInBytes: 64 << 20,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        let mut texture_heap: Option<ID3D12Heap> = None;
        device
            .CreateHeap(&texture_heap_descriptor, &mut texture_heap)
            .unwrap();
        let texture_heap = texture_heap.unwrap();

        let direct_queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .unwrap();
        let direct_allocation: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let direct_list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &direct_allocation, None)
            .unwrap();
        direct_list.Close().unwrap();
        let direct_fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let direct_event = CreateEventW(None, false, false, None).unwrap();
        let readback = committed_buffer(
            &device,
            16 << 20,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        )
        .unwrap()
        .1;

        let mut random_seed = 0x94c4_af43;
        let (mut surfaces, mut subresources, mut tails, mut compared, mut ring_fallbacks) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut direct_sequence = 0u64;

        struct PendingSurface {
            ticket: u64,
            format: DXGI_FORMAT,
            width: u32,
            height: u32,
            levels: u32,
            layout: Layout,
            bytes: Vec<u8>,
            packed: PackedMips,
            texture: ID3D12Resource,
        }

        let verify_completed = |background_untiler: &mut BgUntiler,
                                waiting: &mut VecDeque<PendingSurface>,
                                only_ready: bool,
                                direct_sequence: &mut u64,
                                subresources: &mut u64,
                                compared: &mut u64| {
            while let Some(front) = waiting.front() {
                let mut completed = background_untiler.fence.GetCompletedValue();
                if completed < front.ticket {
                    if only_ready {
                        break;
                    }
                    // Poll `GetCompletedValue()` until background COMPUTE finishes (ZERO `direct_queue.Wait()`!).
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                    while completed < front.ticket {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "timed out polling background COMPUTE fence for ticket {}",
                            front.ticket
                        );
                        std::hint::spin_loop();
                        completed = background_untiler.fence.GetCompletedValue();
                    }
                }
                let item = waiting.pop_front().unwrap();
                background_untiler.retire();

                // Read the COMMON placed texture directly on DIRECT with ZERO texture barriers
                // and ZERO `direct_queue.Wait()` calls!
                direct_allocation.Reset().unwrap();
                direct_list.Reset(&direct_allocation, None).unwrap();
                for mip_level in &item.packed.mips {
                    let origin = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&item.texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            SubresourceIndex: mip_level.subresource,
                        },
                    };
                    let destination = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&readback),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: mip_level.footprint,
                        },
                    };
                    direct_list.CopyTextureRegion(&destination, 0, 0, 0, &origin, None);
                }
                direct_list.Close().unwrap();
                direct_queue.ExecuteCommandLists(&[Some(direct_list.cast().unwrap())]);
                *direct_sequence += 1;
                direct_queue
                    .Signal(&direct_fence, *direct_sequence)
                    .unwrap();
                direct_fence
                    .SetEventOnCompletion(*direct_sequence, direct_event)
                    .unwrap();
                assert_eq!(WaitForSingleObject(direct_event, 30_000), WAIT_OBJECT_0);
                device.GetDeviceRemovedReason().unwrap();

                let mut mapped = std::ptr::null_mut();
                readback.Map(0, None, Some(&mut mapped)).unwrap();
                let actual = std::slice::from_raw_parts(
                    mapped.cast::<u8>(),
                    item.packed.output_len as usize,
                );
                for mip_level in &item.packed.mips {
                    let (level, slice) = (
                        mip_level.subresource % item.levels,
                        mip_level.subresource / item.levels,
                    );
                    let begin = mip_level.footprint.Offset as usize;
                    let length = mip_level.output_len() as usize;
                    let pitch = mip_level.constants.row_pitch as usize;
                    let row_bytes = (mip_level.constants.width as usize)
                        * (mip_level.constants.element_bytes as usize);
                    let table_rows = mip_level.constants.height as usize;
                    let mut expected = vec![0u8; length];
                    item.layout
                        .detile(&item.bytes, level, slice, &mut expected, pitch, length)
                        .unwrap();
                    // `CopyTextureRegion(texture -> readback)` writes the `row_bytes` valid texel/block
                    // bytes of each row and leaves `[row_bytes..pitch)` padding in the reused `readback`
                    // buffer untouched, so compare every valid texel/block byte row-by-row.
                    for table_row in 0..table_rows {
                        let row_off = table_row * pitch;
                        let gpu_row = &actual[begin + row_off..begin + row_off + row_bytes];
                        let cpu_row = &expected[row_off..row_off + row_bytes];
                        if let Some(column) = gpu_row
                            .iter()
                            .zip(cpu_row)
                            .position(|(left, right)| left != right)
                        {
                            panic!(
                                "BG COMMON {:?} {}x{} slice {slice} mip {level} row {table_row} col {column:#x}: GPU {:02x}, CPU {:02x}",
                                item.format,
                                item.width,
                                item.height,
                                gpu_row[column],
                                cpu_row[column],
                            );
                        }
                        *compared += row_bytes as u64;
                    }
                    *subresources += 1;
                }
                readback.Unmap(0, Some(&D3D12_RANGE::default()));
            }
        };

        let mut waiting: VecDeque<PendingSurface> = VecDeque::new();
        let mut heap_cursor = 0u64;
        for &(format, element_bytes, block) in FORMATS {
            for (width, height, depth) in [(1, 1, 1), (23, 67, 2), (271, 131, 3), (641, 259, 1)] {
                let width = (width + next(&mut random_seed) % 5).next_multiple_of(block);
                let height = (height + next(&mut random_seed) % 5).next_multiple_of(block);
                let levels = width.max(height).ilog2() + 1;
                let layout = Layout::new(&Desc {
                    dimension: Dimension::Tex2d,
                    width,
                    height,
                    depth,
                    mips: levels,
                    element_bytes,
                    block,
                    samples: 1,
                    swizzle: Swizzle::SW_4KB_S,
                })
                .unwrap();
                let descriptor = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(width),
                    Height: height,
                    DepthOrArraySize: depth as u16,
                    MipLevels: levels as u16,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                };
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
                let allocation_details =
                    device.GetResourceAllocationInfo(0, std::slice::from_ref(&descriptor));
                let alignment = allocation_details
                    .Alignment
                    .max(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64);
                let mut displacement = heap_cursor.next_multiple_of(alignment);
                if displacement + allocation_details.SizeInBytes
                    > texture_heap_descriptor.SizeInBytes
                {
                    // Drain all in-flight surfaces before wrapping the test placed-texture heap.
                    verify_completed(
                        &mut background_untiler,
                        &mut waiting,
                        false,
                        &mut direct_sequence,
                        &mut subresources,
                        &mut compared,
                    );
                    displacement = 0;
                }
                heap_cursor = displacement + allocation_details.SizeInBytes;

                let mut texture: Option<ID3D12Resource> = None;
                device10
                    .CreatePlacedResource2(
                        &texture_heap,
                        displacement,
                        &desc1,
                        D3D12_BARRIER_LAYOUT_COMMON,
                        None,
                        None,
                        &mut texture,
                    )
                    .expect("CreatePlacedResource2 COMMON");
                let texture = texture.unwrap();

                let mut raw_bytes = vec![0u8; layout.size as usize];
                for byte in &mut raw_bytes {
                    *byte = next(&mut random_seed) as u8;
                }
                let mut mips = Vec::new();
                for slice in 0..depth {
                    for level in 0..levels {
                        let subresource = slice * levels + level;
                        let (mut footprint, mut table_rows, mut row_bytes, mut total) =
                            Default::default();
                        device.GetCopyableFootprints(
                            &descriptor,
                            subresource,
                            1,
                            0,
                            Some(&mut footprint),
                            Some(&mut table_rows),
                            Some(&mut row_bytes),
                            Some(&mut total),
                        );
                        assert_ne!(total, u64::MAX);
                        let mip_level = Mip::plan(
                            &layout,
                            level,
                            slice,
                            0,
                            raw_bytes.len(),
                            subresource,
                            footprint,
                            table_rows,
                            row_bytes,
                        )
                        .expect("supported test subresource");
                        tails += u64::from(layout.mips[level as usize].tail.is_some());
                        mips.push(mip_level);
                    }
                }
                let packed = PackedMips::new(mips).unwrap();

                // Drain already-completed tickets non-blockingly first.
                verify_completed(
                    &mut background_untiler,
                    &mut waiting,
                    true,
                    &mut direct_sequence,
                    &mut subresources,
                    &mut compared,
                );

                let ticket =
                    match background_untiler.submit(&device, &raw_bytes, &packed, &texture, None) {
                        Some(ticket) => ticket,
                        None => {
                            // Ring temporarily saturated by pipelined in-flight surfaces: record clean fallback
                            // event, drain in-flight tickets via GetCompletedValue() polling, and retry on the ring.
                            ring_fallbacks += 1;
                            verify_completed(
                                &mut background_untiler,
                                &mut waiting,
                                false,
                                &mut direct_sequence,
                                &mut subresources,
                                &mut compared,
                            );
                            background_untiler
                                .submit(&device, &raw_bytes, &packed, &texture, None)
                                .expect("ring must fit surface once drained")
                        }
                    };
                surfaces += 1;
                waiting.push_back(PendingSurface {
                    ticket,
                    format,
                    width,
                    height,
                    levels,
                    layout,
                    bytes: raw_bytes,
                    packed,
                    texture,
                });
            }
        }
        verify_completed(
            &mut background_untiler,
            &mut waiting,
            false,
            &mut direct_sequence,
            &mut subresources,
            &mut compared,
        );
        CloseHandle(direct_event).unwrap();

        assert_eq!(
            background_untiler.committed_buffers, 2,
            "0 per-batch CreateCommittedResource churn after ring warm-up"
        );
        assert!(
            background_untiler.input_ring.tail > TEST_RING_BYTES
                || background_untiler.output_ring.tail > TEST_RING_BYTES,
            "ring must wrap across the 48-surface sweep (in_tail={}, out_tail={})",
            background_untiler.input_ring.tail,
            background_untiler.output_ring.tail
        );
        let (details_queue_active, d3d12_errors) =
            check_debug_messages(&device, "gb202_bg_compute_common");
        assert_eq!(
            d3d12_errors, 0,
            "expected 0 D3D12 validation errors/warnings"
        );
        assert!(tails > 0 && compared > 0);
        println!(
            "W40-v2 BG COMPUTE COMMON 100.0% equal: {} formats, {surfaces} surfaces, {subresources} subresources, {tails} mip tails, {compared} bytes, committed_buffers={}, in_ring_tail={}, out_ring_tail={}, ring_fallbacks_recovered={ring_fallbacks}, debug_requested={debug_requested}, info_queue_active={details_queue_active}, d3d12_errors={d3d12_errors}, direct_waits=0",
            FORMATS.len(),
            background_untiler.committed_buffers,
            background_untiler.input_ring.tail,
            background_untiler.output_ring.tail,
        );
    }
}

#[test]
fn partial_streamed_mip_requires_a_whole_tile_range_and_meets_threshold() {
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: 512,
        height: 512,
        depth: 2,
        mips: 3,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    })
    .unwrap();
    let chosen_plan = |level: u32, extra: u64, short: usize| {
        let mip_level = layout.mips[level as usize];
        let address = layout.sw4kb_address(level, 1).unwrap();
        let row_bytes = mip_level.width * layout.desc.element_bytes;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Width: mip_level.width,
                Height: mip_level.height,
                Depth: 1,
                RowPitch: row_bytes.next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT),
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            },
            ..Default::default()
        };
        assert!(address.offset > 0);
        Mip::new(
            &layout,
            level,
            1,
            address.offset + extra,
            address.size as usize - short,
            level + 3,
            footprint,
            mip_level.height,
            u64::from(row_bytes),
        )
    };
    let at_threshold = chosen_plan(1, 0, 0).expect("256 KiB fits");
    assert_eq!(at_threshold.source, 0..MIN_BYTES as usize);
    assert!(chosen_plan(1, 0, 1).is_none(), "one source byte missing");
    assert!(
        chosen_plan(1, 1, 0).is_none(),
        "the read starts after the first tile"
    );
    assert!(chosen_plan(2, 0, 0).is_none(), "64 KiB stays on the CPU");
}

#[test]
fn mode_parser_covers_off_direct_and_background_gating() {
    assert_eq!(parse_mode(None, None), Mode::Off);
    assert_eq!(parse_mode(None, Some("1")), Mode::Off);
    assert_eq!(parse_mode(Some("0"), None), Mode::Off);
    assert_eq!(parse_mode(Some("0"), Some("1")), Mode::Off);
    assert_eq!(parse_mode(Some("false"), Some("1")), Mode::Off);
    assert_eq!(parse_mode(Some("true"), None), Mode::Off);

    assert_eq!(parse_mode(Some("1"), None), Mode::Direct);
    assert_eq!(parse_mode(Some(" 1 "), Some("0")), Mode::Direct);
    assert_eq!(parse_mode(Some("1"), Some("false")), Mode::Direct);

    assert_eq!(parse_mode(Some("2"), None), Mode::Background);
    assert_eq!(parse_mode(Some(" 2 "), Some("0")), Mode::Background);
    assert_eq!(parse_mode(Some("v2"), None), Mode::Background);
    assert_eq!(parse_mode(Some("bg"), None), Mode::Background);
    assert_eq!(parse_mode(Some("1"), Some("1")), Mode::Background);
    assert_eq!(parse_mode(Some("1"), Some(" true ")), Mode::Background);
}

#[test]
fn chunk_packed_mips_splits_multi_mip_batch_and_skips_oversized_single_mip() {
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: 512,
        height: 512,
        depth: 2,
        mips: 2,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    })
    .unwrap();
    let make_mip = |slice: u32, level: u32| {
        let mip_level = layout.mips[level as usize];
        let row_bytes = mip_level.width * 4;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Width: mip_level.width,
                Height: mip_level.height,
                Depth: 1,
                RowPitch: row_bytes.next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT),
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            },
            ..Default::default()
        };
        Mip::plan(
            &layout,
            level,
            slice,
            0,
            layout.size as usize,
            slice * 2 + level,
            footprint,
            mip_level.height,
            u64::from(row_bytes),
        )
        .unwrap()
    };
    // Slice 0: mip 0 is 1 MiB, mip 1 is 256 KiB; Slice 1: mip 0 is 1 MiB, mip 1 is 256 KiB.
    let mips = vec![
        make_mip(0, 0),
        make_mip(0, 1),
        make_mip(1, 0),
        make_mip(1, 1),
    ];
    // Cap = 1280 KiB (1.25 MiB): whole 2.5 MiB batch cannot fit at once, so chunker splits into two 1.25 MiB chunks!
    let chunks = chunk_packed_mips(mips.clone(), 1280 << 10);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].mips.len(), 2);
    assert_eq!(chunks[1].mips.len(), 2);

    // Cap = 512 KiB: the two 1 MiB mip-0 subresources are skipped (for clean CPU fallback) while both 256 KiB mip-1s still pack!
    let small_chunks = chunk_packed_mips(mips.clone(), 512 << 10);
    let subs: Vec<u32> = small_chunks
        .iter()
        .flat_map(|small_chunk| {
            small_chunk
                .mips
                .iter()
                .map(|mip_level| mip_level.subresource)
        })
        .collect();
    assert_eq!(subs, vec![1, 3]);

    // Cap = 300 KiB with only one 64 KiB orphan tail mip after an oversized 1 MiB mip-0:
    // orphan `< MIN_BYTES` chunk is filtered out so tiny tail mips stay on fast CPU detile.
    let tiny_layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: 512,
        height: 512,
        depth: 1,
        mips: 3,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    })
    .unwrap();
    let make_tiny = |level: u32| {
        let mip_level = tiny_layout.mips[level as usize];
        let row_bytes = mip_level.width * 4;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Width: mip_level.width,
                Height: mip_level.height,
                Depth: 1,
                RowPitch: row_bytes.next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT),
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            },
            ..Default::default()
        };
        Mip::plan(
            &tiny_layout,
            level,
            0,
            0,
            tiny_layout.size as usize,
            level,
            footprint,
            mip_level.height,
            u64::from(row_bytes),
        )
        .unwrap()
    };
    assert!(
        chunk_packed_mips(vec![make_tiny(0), make_tiny(2)], 300 << 10).is_empty(),
        "orphan 64 KiB tail mip without its >= 256 KiB parent must stay on CPU"
    );
}

#[test]
fn ring_cursor_wraps_rejects_overlap_and_recovers_after_fence_retire() {
    let mut ring = RingCursor::new(2048);
    assert_eq!(ring.peek(0), None);
    assert_eq!(ring.peek(2049), None);

    // Slice A: 700 bytes at [0, 700).
    let slice_a = ring.peek(700).expect("slice A fits");
    assert_eq!(slice_a.offset, 0);
    ring.commit(slice_a);

    // Slice B: 700 bytes aligned up to 1024 -> [1024, 1724).
    let slice_b = ring.peek(700).expect("slice B fits");
    assert_eq!(slice_b.offset, 1024);
    assert_eq!(slice_b.start, 1024);
    ring.commit(slice_b);

    // Slice C: 700 bytes must wrap to 0, but A is still in flight at [0, 700) -> rejected!
    assert_eq!(ring.peek(700), None);

    // Retire A -> next live slice is B starting at 1024, reclaiming [0, 1024) including alignment padding.
    ring.retire_to(slice_b.start);
    // 1025 bytes at 0 would collide with B at 1024 -> rejected!
    assert_eq!(ring.peek(1025), None);
    // 1024 bytes at [0, 1024) fits right up to B without touching B!
    let slice_c = ring.peek(1024).expect("slice C wraps cleanly to 0");
    assert_eq!(slice_c.offset, 0);
    ring.commit(slice_c);

    // Ring is now completely full ([0, 1024) and [1024, 1724) active) -> next 512B rejected.
    assert_eq!(ring.peek(512), None);

    // Retire B and C (`in_flight` empty -> head advances to tail) -> full 2048B contiguous allocation succeeds again.
    ring.retire_to(ring.tail);
    let slice_d = ring.peek(2048).expect("full capacity restored");
    assert_eq!(slice_d.offset, 0);
    ring.commit(slice_d);
}

fn test_device10() -> Option<(ID3D12Device, ID3D12Device10)> {
    if let Some(host) = host::host_if_initialized()
        && let Ok(d10) = host.device.cast::<ID3D12Device10>()
    {
        return Some((host.device.clone(), d10));
    }
    unsafe {
        let dxgi: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter = dxgi.EnumAdapters1(0).ok()?;
        let mut config: Option<ID3D12SDKConfiguration1> = None;
        if D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config).is_ok()
            && let Some(config) = config
            && let Ok(factory) = config
                .CreateDeviceFactory::<_, ID3D12DeviceFactory>(620, windows::core::s!(".\\D3D12\\"))
        {
            let mut device: Option<ID3D12Device> = None;
            if factory
                .CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)
                .is_ok()
                && let Some(dev) = device
                && let Ok(d10) = dev.cast::<ID3D12Device10>()
            {
                return Some((dev, d10));
            }
        }
        let mut device: Option<ID3D12Device> = None;
        if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_ok()
            && let Some(dev) = device
            && let Ok(d10) = dev.cast::<ID3D12Device10>()
        {
            return Some((dev, d10));
        }
        None
    }
}

#[test]
fn d3d12_bg_untiler_ring_wrap_fallback_and_release_before_fence() {
    let Some((device, device10)) = test_device10() else {
        eprintln!("skip: no ID3D12Device10 adapter available");
        return;
    };
    // 1 MiB ring so four 256 KiB RGBA8 256x256 mips wrap the ring repeatedly.
    let mut background_untiler =
        BgUntiler::new(&device, 1 << 20).expect("BgUntiler on D3D12Device10");
    assert_eq!(background_untiler.committed_buffers, 2);

    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: 256,
        height: 256,
        depth: 1,
        mips: 1,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    })
    .unwrap();
    // Console description words for 256x256x1 RGBA8 1-mip 2D texture.
    let title_words: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 0x10001, 28, 1, 0, 0, 0, 0];
    let host_descriptor = crate::resource::placed_host_desc(&title_words).unwrap();
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: host_descriptor.Dimension,
        Alignment: host_descriptor.Alignment,
        Width: host_descriptor.Width,
        Height: host_descriptor.Height,
        DepthOrArraySize: host_descriptor.DepthOrArraySize,
        MipLevels: host_descriptor.MipLevels,
        Format: host_descriptor.Format,
        SampleDesc: host_descriptor.SampleDesc,
        Layout: host_descriptor.Layout,
        Flags: host_descriptor.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };

    let (mut footprint, mut table_rows, mut row_bytes, mut total) = Default::default();
    let texture_heap = unsafe {
        device.GetCopyableFootprints(
            &host_descriptor,
            0,
            1,
            0,
            Some(&mut footprint),
            Some(&mut table_rows),
            Some(&mut row_bytes),
            Some(&mut total),
        );
        let heap_descriptor = D3D12_HEAP_DESC {
            SizeInBytes: 16 << 20,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        let mut heap: Option<ID3D12Heap> = None;
        device.CreateHeap(&heap_descriptor, &mut heap).unwrap();
        heap.unwrap()
    };
    assert_eq!(total, 256 << 10);
    let allocation_details =
        unsafe { device.GetResourceAllocationInfo(0, std::slice::from_ref(&host_descriptor)) };
    let stride = allocation_details.SizeInBytes.next_multiple_of(
        allocation_details
            .Alignment
            .max(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64),
    );

    let place_common_texture = |slot_index: u64| -> ID3D12Resource {
        if host::host_if_initialized().is_some()
            && let Some((tex, _)) = crate::resource::placed_host_texture_with(&title_words, true)
        {
            return tex;
        }
        unsafe {
            let mut tex: Option<ID3D12Resource> = None;
            device10
                .CreatePlacedResource2(
                    &texture_heap,
                    slot_index * stride,
                    &desc1,
                    D3D12_BARRIER_LAYOUT_COMMON,
                    None,
                    None,
                    &mut tex,
                )
                .expect("CreatePlacedResource2 COMMON");
            tex.unwrap()
        }
    };

    // Deterministically verify oversized-batch clean `None` fallback without mutating `committed_buffers`.
    let over_layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: 512,
        height: 512,
        depth: 2,
        mips: 1,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    })
    .unwrap();
    let over_fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
            Width: 512,
            Height: 512,
            Depth: 1,
            RowPitch: 2048,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        },
        ..Default::default()
    };
    let over_mips = vec![
        Mip::plan(
            &over_layout,
            0,
            0,
            0,
            over_layout.size as usize,
            0,
            over_fp,
            512,
            2048,
        )
        .unwrap(),
        Mip::plan(
            &over_layout,
            0,
            1,
            0,
            over_layout.size as usize,
            1,
            over_fp,
            512,
            2048,
        )
        .unwrap(),
    ];
    let over_packed = PackedMips::new(over_mips).unwrap();
    let over_bytes = vec![0u8; over_layout.size as usize];
    let probe_texture = place_common_texture(0);
    assert!(
        background_untiler
            .submit(&device, &over_bytes, &over_packed, &probe_texture, None)
            .is_none(),
        "2 MiB batch against 1 MiB ring must cleanly return None for CPU fallback"
    );
    assert_eq!(background_untiler.committed_buffers, 2);

    // Hold an unsignalled async residency paging fence before batch 0 to verify `BgUntiler`
    // honors `crate::residency::gate(&self.queue)` before writing D3D12MA texture heaps.
    struct SignalOnDrop(Option<ID3D12Fence>);
    impl Drop for SignalOnDrop {
        fn drop(&mut self) {
            if let Some(f) = self.0.take() {
                let _ = unsafe { f.Signal(1) };
            }
        }
    }
    let mut paging_fence = SignalOnDrop(Some(crate::residency::delay_for_test(
        &device,
        &probe_texture,
    )));

    let mut random_seed = 0x51a7_2026u32;
    let mut submitted = Vec::new();
    for batch_index in 0..8u32 {
        let mut raw_bytes = vec![0u8; layout.size as usize];
        for byte in &mut raw_bytes {
            *byte = (next(&mut random_seed) as u8) ^ (batch_index as u8);
        }
        let mip_level = Mip::plan(
            &layout,
            0,
            0,
            0,
            raw_bytes.len(),
            0,
            footprint,
            table_rows,
            row_bytes,
        )
        .unwrap();
        let packed = PackedMips::new(vec![mip_level]).unwrap();
        let texture = place_common_texture(u64::from(batch_index) + 1);

        let ticket = match background_untiler.submit(&device, &raw_bytes, &packed, &texture, None) {
            Some(t) => t,
            None => {
                // Wait via fence polling until space opens, then retry.
                let target = background_untiler.next_ticket - 1;
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while unsafe { background_untiler.fence.GetCompletedValue() } < target {
                    assert!(std::time::Instant::now() < deadline, "fence poll timed out");
                    std::hint::spin_loop();
                }
                background_untiler
                    .submit(&device, &raw_bytes, &packed, &texture, None)
                    .expect("submit succeeds after ring drain")
            }
        };
        if batch_index == 0 {
            assert_eq!(
                unsafe { background_untiler.fence.GetCompletedValue() },
                0,
                "background COMPUTE queue must wait on pending async residency fence"
            );
            unsafe { paging_fence.0.take().unwrap().Signal(1).unwrap() };
        }
        if batch_index == 2 {
            // Simulate release-before-fence: drop external texture handle immediately while
            // BgUntiler is executing; D3D12/InFlight retirement must remain fault-free.
            drop(texture);
        } else {
            submitted.push((ticket, raw_bytes, texture));
        }
    }
    assert_eq!(
        background_untiler.committed_buffers, 2,
        "0 extra committed buffers across 8 batches + wrap"
    );
    assert!(
        background_untiler.input_ring.tail > (1 << 20),
        "1 MiB ring must wrap across 8 x 256 KiB batches"
    );

    // Poll completion for the final ticket and verify exact readback on DIRECT with 0 barriers.
    let last_ticket = background_untiler.next_ticket - 1;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while unsafe { background_untiler.fence.GetCompletedValue() } < last_ticket {
        assert!(
            std::time::Instant::now() < deadline,
            "final fence poll timed out"
        );
        std::hint::spin_loop();
    }
    background_untiler.retire();

    unsafe {
        let readback = committed_buffer(
            &device,
            total,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        )
        .unwrap()
        .1;
        let allocation: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .unwrap();
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
            .unwrap();
        list.Close().unwrap();
        let command_queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default())
            .unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();

        for (sequence, (_, raw_bytes, texture)) in submitted.into_iter().enumerate() {
            allocation.Reset().unwrap();
            list.Reset(&allocation, None).unwrap();
            let origin = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let destination = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            list.CopyTextureRegion(&destination, 0, 0, 0, &origin, None);
            list.Close().unwrap();
            command_queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let value = (sequence + 1) as u64;
            command_queue.Signal(&fence, value).unwrap();
            fence.SetEventOnCompletion(value, event).unwrap();
            assert_eq!(WaitForSingleObject(event, 10_000), WAIT_OBJECT_0);
            device.GetDeviceRemovedReason().unwrap();

            let mut mapped = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut mapped)).unwrap();
            let actual = std::slice::from_raw_parts(mapped.cast::<u8>(), total as usize);
            let mut expected = vec![0u8; total as usize];
            layout
                .detile(
                    &raw_bytes,
                    0,
                    0,
                    &mut expected,
                    footprint.Footprint.RowPitch as usize,
                    total as usize,
                )
                .unwrap();
            assert_eq!(actual, expected.as_slice());
            readback.Unmap(0, Some(&D3D12_RANGE::default()));
        }
        CloseHandle(event).unwrap();
    }
    let _ = texture_heap;
}
