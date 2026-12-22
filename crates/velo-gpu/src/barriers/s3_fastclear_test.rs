use super::flush;
use crate::capture;
use crate::regions;
use crate::regions::POOL;
use std::ffi::CStr;
use std::ffi::CString;
use std::ffi::c_void;
use std::io;
use std::mem;
use std::ptr;
use std::ptr::{from_ref, null, null_mut};
use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R11G11B10_FLOAT,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT,
    DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::{IUnknown, Interface, PCSTR};

use super::{
    ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET,
    ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, GROUP_TEXTURE, Group, LAYOUT_COPY_DEST,
    LAYOUT_COPY_SOURCE, LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED,
    LAYOUT_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_NONE, SYNC_RENDER_TARGET,
    TextureRecord, WHOLE, known_zero_elided_count, s3_fast_clear_enabled, title_groups,
};
use crate::host::{Host, HostList, host, wait_test_support};
use crate::object::{S_OK, This};
use crate::resource::{self, HostTexture};

const DISCARD: u32 = 1;
const NOTHING: (u32, u32, u32) = (SYNC_NONE, ACCESS_NO_ACCESS, LAYOUT_UNDEFINED);
const UAV_STATE: (u32, u32, u32) = (
    SYNC_COMPUTE_SHADING,
    ACCESS_UNORDERED_ACCESS,
    LAYOUT_UNORDERED_ACCESS,
);
const SRV_STATE: (u32, u32, u32) = (
    SYNC_COMPUTE_SHADING,
    ACCESS_SHADER_RESOURCE,
    LAYOUT_SHADER_RESOURCE,
);
const COPY_FROM: (u32, u32, u32) = (SYNC_COPY, ACCESS_COPY_SOURCE, LAYOUT_COPY_SOURCE);
const RT_STATE: (u32, u32, u32) = (
    SYNC_RENDER_TARGET,
    ACCESS_RENDER_TARGET,
    LAYOUT_RENDER_TARGET,
);

const HLSL_UINT: &str = r#"
cbuffer Params : register(b0) {
    uint width;
    uint height;
    uint canary;
    uint written_val;
};
RWTexture2D<uint> uav_tex : register(u0);
RWByteAddressBuffer stats : register(u1);
Texture2D<uint> srv_tex : register(t0);

[numthreads(8, 8, 1)]
void fill_canary(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) return;
    uav_tex[tid.xy] = (canary ^ (tid.x * 73856093u) ^ (tid.y * 19349663u)) | 1u;
}

[numthreads(8, 8, 1)]
void partial_write(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) return;
    uint old_v = uav_tex[tid.xy];
    if (old_v != 0u) {
        stats.InterlockedAdd(0, 1);
    }
    if ((tid.x & 3u) == 0u && (tid.y & 3u) == 0u) {
        uav_tex[tid.xy] = written_val;
    }
}

[numthreads(8, 8, 1)]
void verify_srv(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) return;
    uint v = srv_tex.Load(int3(tid.xy, 0));
    if ((tid.x & 3u) == 0u && (tid.y & 3u) == 0u) {
        if (v == written_val) {
            stats.InterlockedAdd(12, 1);
        } else {
            stats.InterlockedAdd(4, 1);
        }
    } else {
        if (v == 0u) {
            stats.InterlockedAdd(16, 1);
        } else {
            stats.InterlockedAdd(8, 1);
        }
    }
}
"#;

const HLSL_FLOAT: &str = r#"
cbuffer Params : register(b0) {
    uint width;
    uint height;
    uint has_alpha;
    uint _pad;
};
RWTexture2D<float4> uav_tex : register(u0);
RWByteAddressBuffer stats : register(u1);
Texture2D<float4> srv_tex : register(t0);

[numthreads(8, 8, 1)]
void fill_canary(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) return;
    uav_tex[tid.xy] = float4(0.75, 0.5, 0.25, 1.0);
}

[numthreads(8, 8, 1)]
void partial_write(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) return;
    float4 old_v = uav_tex[tid.xy];
    uint nz = asuint(old_v.x) | asuint(old_v.y) | asuint(old_v.z) | (has_alpha != 0u ? asuint(old_v.w) : 0u);
    if (nz != 0u) {
        stats.InterlockedAdd(0, 1);
    }
    if ((tid.x & 3u) == 0u && (tid.y & 3u) == 0u) {
        uav_tex[tid.xy] = float4(0.5, 0.25, 0.75, 1.0);
    }
}

[numthreads(8, 8, 1)]
void verify_srv(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= width || tid.y >= height) return;
    float4 v = srv_tex.Load(int3(tid.xy, 0));
    if ((tid.x & 3u) == 0u && (tid.y & 3u) == 0u) {
        bool ok = abs(v.x - 0.5) < 0.02 && abs(v.y - 0.25) < 0.02 && abs(v.z - 0.75) < 0.02
            && (has_alpha == 0u || abs(v.w - 1.0) < 0.02);
        if (ok) {
            stats.InterlockedAdd(12, 1);
        } else {
            stats.InterlockedAdd(4, 1);
        }
    } else {
        uint nz = asuint(v.x) | asuint(v.y) | asuint(v.z) | (has_alpha != 0u ? asuint(v.w) : 0u);
        if (nz == 0u) {
            stats.InterlockedAdd(16, 1);
        } else {
            stats.InterlockedAdd(8, 1);
        }
    }
}
"#;

unsafe extern "system" fn message(
    _: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    d3_d12_message_id: D3D12_MESSAGE_ID,
    description: PCSTR,
    context: *mut c_void,
) {
    if severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0
        || d3_d12_message_id == D3D12_MESSAGE_ID_INVALID_BARRIER_ACCESS
    {
        let error = unsafe { &*context.cast::<AtomicI32>() };
        if error
            .compare_exchange(-1, d3_d12_message_id.0, Relaxed, Relaxed)
            .is_ok()
            && !description.is_null()
        {
            use std::io::Write;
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
        .ok()?;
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

fn compile_cs(source: &str, record: &str) -> Vec<u8> {
    let mut code: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    let entry_c = CString::new(record).unwrap();
    let target_c = CString::new("cs_5_1").unwrap();
    let status_code = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry_c.as_ptr().cast()),
            PCSTR(target_c.as_ptr().cast()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut error),
        )
    };
    if let Err(this_error) = status_code {
        let notice = error
            .map(|item| unsafe {
                slice::from_raw_parts(item.GetBufferPointer().cast::<u8>(), item.GetBufferSize())
                    .to_vec()
            })
            .map(|item| String::from_utf8_lossy(&item).into_owned())
            .unwrap_or_default();
        panic!("D3DCompile({record}) failed: {this_error:?}: {notice}");
    }
    let blob = code.expect("compiled shader blob");
    unsafe {
        slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
    }
}

fn make_root_sig(device: &ID3D12Device) -> ID3D12RootSignature {
    let uav_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 2,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let srv_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: uav_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: srv_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let descriptor = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error: Option<ID3DBlob> = None;
    unsafe {
        D3D12SerializeRootSignature(
            &descriptor,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut blob,
            Some(&mut error),
        )
    }
    .expect("serialize root sig");
    let blob = blob.unwrap();
    let raw_bytes = unsafe {
        slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    unsafe { device.CreateRootSignature(0, raw_bytes) }.expect("CreateRootSignature")
}

fn make_pso(
    device: &ID3D12Device,
    root_signature: &ID3D12RootSignature,
    raw_bytes: &[u8],
) -> ID3D12PipelineState {
    let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: unsafe { mem::transmute_copy(root_signature) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: raw_bytes.as_ptr().cast(),
            BytecodeLength: raw_bytes.len(),
        },
        ..Default::default()
    };
    unsafe { device.CreateComputePipelineState(&descriptor) }.expect("CreateComputePipelineState")
}

fn create_buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    size: u64,
    flag_bits: D3D12_RESOURCE_FLAGS,
    initial: D3D12_RESOURCE_STATES,
) -> ID3D12Resource {
    let d3_d12_heap_properties = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flag_bits,
        ..Default::default()
    };
    let mut resource: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &d3_d12_heap_properties,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            initial,
            None,
            &mut resource,
        )
    }
    .expect("CreateCommittedResource buffer");
    resource.unwrap()
}

struct AliasTex(IUnknown, Arc<HostTexture>);

impl AliasTex {
    fn create(
        address: usize,
        w: u64,
        number: u32,
        format: DXGI_FORMAT,
        flag_bits: D3D12_RESOURCE_FLAGS,
        initial_layout: u32,
        clear_color: Option<(DXGI_FORMAT, [f32; 4])>,
    ) -> Self {
        let descriptor = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: w,
            Height: number,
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
        let clear_words = clear_color.map(|(fmt, c)| {
            [
                fmt.0 as u32,
                c[0].to_bits(),
                c[1].to_bits(),
                c[2].to_bits(),
                c[3].to_bits(),
            ]
        });
        let clear_pointer = clear_words
            .as_ref()
            .map_or(null(), |w| from_ref(w).cast::<c_void>());
        let mut raw_value = null();
        let device = ptr::without_provenance::<u8>(8);
        let at_address = resource::create_at_address(
            device.cast(),
            address as u64,
            from_ref(&descriptor).cast(),
            initial_layout,
            clear_pointer,
            &resource::PAGEABLE_IIDS[0],
            &mut raw_value,
        );
        assert_eq!(at_address, S_OK, "create_at_address");
        let holder = unsafe { IUnknown::from_raw(raw_value.cast_mut().cast()) };
        let duplicate = resource::host_copy(raw_value).expect("host_copy");
        Self(holder, duplicate)
    }

    fn guest(&self) -> This {
        self.0.as_raw().cast()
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
    let group = Group {
        kind: GROUP_TEXTURE,
        count: 1,
        records: from_ref(&record).cast(),
    };
    title_groups(host_list, 1, from_ref(&group).cast());
}

fn alloc_alias_pool_region(size: usize) -> usize {
    let space_left = std::alloc::Layout::from_size_align(size, 64 << 10).unwrap();
    let base = unsafe { std::alloc::alloc_zeroed(space_left) } as usize;
    assert_ne!(base, 0);
    let (category, flag_bits, protect) = POOL;
    regions::reserved(base, size, category, flag_bits, protect, false);
    base
}

struct FormatCase {
    name: &'static str,
    res_fmt: DXGI_FORMAT,
    view_fmt: DXGI_FORMAT,
    is_uint: bool,
    has_alpha: bool,
}

/// Live D3D12 / Blackwell GB202 verification of S3 hardware ROP fast-clear and
/// the Blackwell same-list L2 UAV cache-flush invariant across `R32_TYPELESS`,
/// `RGBA16F`, `RGBA8_UNORM`, `R11G11B10_FLOAT`, and `R32_UINT` (castable).
#[test]
#[ignore = "requires hardware/Wine D3D12 enhanced barriers; run in isolation"]
fn s3_blackwell_same_list_uav_canary_discard_partial_write_readback() {
    assert!(
        s3_fast_clear_enabled(),
        "run with VELO_S3_FAST_CLEAR=1 (default)"
    );
    crate::host::on_failure(|notice| panic!("HOST FAIL: {notice}"));
    // Exercise committed clearless UAV zeroing explicitly. Narrowed Auto skips it.
    unsafe {
        std::env::set_var("VELO_ALIAS_SHARE", "0");
        std::env::set_var("VELO_DISCARD_ZERO", "all");
    }
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!(
        "[S3-VERIFY] adapter: {}",
        wait_test_support::adapter_name(host)
    );
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);
    let check_cb = || {
        if let Some(cb) = &callback {
            cb.assert_clean();
        }
        unsafe { host.device.GetDeviceRemovedReason() }.expect("device removed");
    };

    let root_signature = make_root_sig(&host.device);
    let pipeline_state_fill_u = make_pso(
        &host.device,
        &root_signature,
        &compile_cs(HLSL_UINT, "fill_canary"),
    );
    let pipeline_state_part_u = make_pso(
        &host.device,
        &root_signature,
        &compile_cs(HLSL_UINT, "partial_write"),
    );
    let pipeline_state_version_u = make_pso(
        &host.device,
        &root_signature,
        &compile_cs(HLSL_UINT, "verify_srv"),
    );
    let pipeline_state_fill_f = make_pso(
        &host.device,
        &root_signature,
        &compile_cs(HLSL_FLOAT, "fill_canary"),
    );
    let pipeline_state_part_f = make_pso(
        &host.device,
        &root_signature,
        &compile_cs(HLSL_FLOAT, "partial_write"),
    );
    let pipeline_state_version_f = make_pso(
        &host.device,
        &root_signature,
        &compile_cs(HLSL_FLOAT, "verify_srv"),
    );

    let heap: ID3D12DescriptorHeap = unsafe {
        host.device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 8,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
    }
    .expect("shader-visible descriptor heap");
    let step = unsafe {
        host.device
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
    } as usize;
    let cpu0 = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
    let gpu0 = unsafe { heap.GetGPUDescriptorHandleForHeapStart() };

    let statistics_gpu = create_buffer(
        &host.device,
        D3D12_HEAP_TYPE_DEFAULT,
        64,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    );
    let statistics_zero = create_buffer(
        &host.device,
        D3D12_HEAP_TYPE_UPLOAD,
        64,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    );
    let statistics_rb = create_buffer(
        &host.device,
        D3D12_HEAP_TYPE_READBACK,
        64,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    unsafe {
        let mut null_mut_result: *mut c_void = null_mut();
        statistics_zero
            .Map(0, None, Some(&mut null_mut_result))
            .unwrap();
        ptr::write_bytes(null_mut_result.cast::<u8>(), 0, 64);
        statistics_zero.Unmap(0, None);
    }

    let read_statistics = || -> [u32; 5] {
        let mut null_mut_result: *mut c_void = null_mut();
        unsafe {
            statistics_rb
                .Map(
                    0,
                    Some(&D3D12_RANGE { Begin: 0, End: 20 }),
                    Some(&mut null_mut_result),
                )
                .unwrap();
            let v = *null_mut_result.cast::<[u32; 5]>();
            statistics_rb.Unmap(0, None);
            v
        }
    };

    const W: u32 = 512;
    const H: u32 = 512;
    const TOTAL: u32 = W * H;
    const EXP_WRITTEN: u32 = TOTAL / 16;
    const EXP_ZERO: u32 = TOTAL - EXP_WRITTEN;

    let cases = [
        FormatCase {
            name: "R32_TYPELESS",
            res_fmt: DXGI_FORMAT_R32_TYPELESS,
            view_fmt: DXGI_FORMAT_R32_UINT,
            is_uint: true,
            has_alpha: false,
        },
        FormatCase {
            name: "R32_UINT_CASTABLE",
            res_fmt: DXGI_FORMAT_R32_UINT,
            view_fmt: DXGI_FORMAT_R32_UINT,
            is_uint: true,
            has_alpha: false,
        },
        FormatCase {
            name: "RGBA16F",
            res_fmt: DXGI_FORMAT_R16G16B16A16_FLOAT,
            view_fmt: DXGI_FORMAT_R16G16B16A16_FLOAT,
            is_uint: false,
            has_alpha: true,
        },
        FormatCase {
            name: "RGBA8_UNORM",
            res_fmt: DXGI_FORMAT_R8G8B8A8_UNORM,
            view_fmt: DXGI_FORMAT_R8G8B8A8_UNORM,
            is_uint: false,
            has_alpha: true,
        },
        FormatCase {
            name: "R11G11B10_FLOAT",
            res_fmt: DXGI_FORMAT_R11G11B10_FLOAT,
            view_fmt: DXGI_FORMAT_R11G11B10_FLOAT,
            is_uint: false,
            has_alpha: false,
        },
    ];

    let pool_base = alloc_alias_pool_region(64 << 20);
    for (index, case) in cases.iter().enumerate() {
        let address = pool_base + index * (8 << 20);
        // Title creates a UAV-only alias-pool texture (NO ALLOW_RENDER_TARGET, NO clear value).
        let tex = AliasTex::create(
            address,
            u64::from(W),
            H,
            case.res_fmt,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            LAYOUT_UNDEFINED,
            None,
        );
        assert!(
            tex.1.s3_upgraded_rtv(),
            "{}: expected S3 ALLOW_RENDER_TARGET upgrade",
            case.name
        );
        assert!(
            tex.1
                .desc()
                .Flags
                .contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
            "{}: host desc missing ALLOW_RENDER_TARGET",
            case.name
        );
        assert!(
            tex.1.ensure_clear_rtvs().is_some(),
            "{}: ensure_clear_rtvs failed",
            case.name
        );

        let uav_texture_h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu0.ptr };
        let uav_statistics_h = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu0.ptr + step,
        };
        let srv_texture_h = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu0.ptr + 2 * step,
        };
        let gpu_uav_table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu0.ptr };
        let gpu_srv_table = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: gpu0.ptr + 2 * step as u64,
        };

        let uav_descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: case.view_fmt,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        let stats_uav_descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: 16,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        let srv_descriptor = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: case.view_fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        unsafe {
            host.device.CreateUnorderedAccessView(
                &tex.1.texture,
                None,
                Some(&uav_descriptor),
                uav_texture_h,
            );
            host.device.CreateUnorderedAccessView(
                &statistics_gpu,
                None,
                Some(&stats_uav_descriptor),
                uav_statistics_h,
            );
            host.device.CreateShaderResourceView(
                &tex.1.texture,
                Some(&srv_descriptor),
                srv_texture_h,
            );
        }

        let (pipeline_state_fill, pipeline_state_part, pipeline_state_version) = if case.is_uint {
            (
                &pipeline_state_fill_u,
                &pipeline_state_part_u,
                &pipeline_state_version_u,
            )
        } else {
            (
                &pipeline_state_fill_f,
                &pipeline_state_part_f,
                &pipeline_state_version_f,
            )
        };
        let consts: [u32; 4] = if case.is_uint {
            [W, H, 0xDEAD_BEEF, 0xCAFE_1234]
        } else {
            [W, H, u32::from(case.has_alpha), 0]
        };

        let reset_statistics = |host_list: &HostList| unsafe {
            let b0 = [D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_COPY,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
                pResource: mem::transmute_copy(&statistics_gpu),
                Offset: 0,
                Size: u64::MAX,
            }];
            let g0 = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: b0.as_ptr(),
                },
            }];
            host_list.list7.Barrier(&g0);
            host_list
                .list
                .CopyBufferRegion(&statistics_gpu, 0, &statistics_zero, 0, 64);
            let b1 = [D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COPY,
                SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                pResource: mem::transmute_copy(&statistics_gpu),
                Offset: 0,
                Size: u64::MAX,
            }];
            let g1 = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: b1.as_ptr(),
                },
            }];
            host_list.list7.Barrier(&g1);
        };
        let copy_statistics_out = |host_list: &HostList| unsafe {
            let b = [D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                SyncAfter: D3D12_BARRIER_SYNC_COPY,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                pResource: mem::transmute_copy(&statistics_gpu),
                Offset: 0,
                Size: u64::MAX,
            }];
            let g = [D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: b.as_ptr(),
                },
            }];
            host_list.list7.Barrier(&g);
            host_list
                .list
                .CopyBufferRegion(&statistics_rb, 0, &statistics_gpu, 0, 64);
        };
        let bind_compute = |host_list: &HostList| unsafe {
            host_list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
            host_list.list.SetComputeRootSignature(&root_signature);
            host_list
                .list
                .SetComputeRoot32BitConstants(0, 4, consts.as_ptr().cast(), 0);
            host_list
                .list
                .SetComputeRootDescriptorTable(1, gpu_uav_table);
            host_list
                .list
                .SetComputeRootDescriptorTable(2, gpu_srv_table);
        };

        // --- PATH A: Same-list tracked (`PriorInList::Uniform(LAYOUT_UNORDERED_ACCESS)`) ---
        {
            let list = host.new_list().unwrap();
            list.mark_work();
            reset_statistics(&list);
            bind_compute(&list);

            title_barrier(&list, tex.entry(NOTHING, UAV_STATE, DISCARD));
            flush(&list);
            unsafe {
                list.list.SetPipelineState(pipeline_state_fill);
                list.list.Dispatch(W / 8, H / 8, 1);
            }

            // BLACKWELL L2 HAZARD: same-list DISCARD over dirty UAV L2 cache!
            title_barrier(
                &list,
                tex.entry(
                    (
                        SYNC_COMPUTE_SHADING,
                        ACCESS_UNORDERED_ACCESS,
                        LAYOUT_UNDEFINED,
                    ),
                    UAV_STATE,
                    DISCARD,
                ),
            );
            flush(&list);
            unsafe {
                list.list.SetPipelineState(pipeline_state_part);
                list.list.Dispatch(W / 8, H / 8, 1);
            }
            title_barrier(&list, tex.entry(UAV_STATE, SRV_STATE, 0));
            flush(&list);
            unsafe {
                list.list.SetPipelineState(pipeline_state_version);
                list.list.Dispatch(W / 8, H / 8, 1);
            }
            copy_statistics_out(&list);
            list.close();
            host.execute(&[&list]);
            drop(list);
            check_cb();

            let statistics = read_statistics();
            assert_eq!(
                statistics,
                [0, 0, 0, EXP_WRITTEN, EXP_ZERO],
                "{} Path A (same-list tracked): [pre_nz={}, wr_err={}, zero_err={}, ok_wr={}, ok_zero={}]",
                case.name,
                statistics[0],
                statistics[1],
                statistics[2],
                statistics[3],
                statistics[4]
            );
            eprintln!(
                "[S3-VERIFY] {} Path A (same-list tracked): PASS ({TOTAL} px, 0 err)",
                case.name
            );
        }

        // --- PATH B: Same-list UNTRACKED (`PriorInList::Untouched` -> `FLUSH_FOR_RT_CLEAR`) ---
        {
            let list1 = host.new_list().unwrap();
            list1.mark_work();
            title_barrier(&list1, tex.entry(SRV_STATE, UAV_STATE, 0));
            flush(&list1);
            list1.close();
            host.execute(&[&list1]);
            drop(list1);

            let list2 = host.new_list().unwrap();
            list2.mark_work();
            reset_statistics(&list2);
            bind_compute(&list2);
            unsafe {
                list2.list.SetPipelineState(pipeline_state_fill);
                list2.list.Dispatch(W / 8, H / 8, 1);
            }
            title_barrier(
                &list2,
                tex.entry(
                    (
                        SYNC_COMPUTE_SHADING,
                        ACCESS_UNORDERED_ACCESS,
                        LAYOUT_UNDEFINED,
                    ),
                    UAV_STATE,
                    DISCARD,
                ),
            );
            flush(&list2);
            unsafe {
                list2.list.SetPipelineState(pipeline_state_part);
                list2.list.Dispatch(W / 8, H / 8, 1);
            }
            title_barrier(&list2, tex.entry(UAV_STATE, SRV_STATE, 0));
            flush(&list2);
            unsafe {
                list2.list.SetPipelineState(pipeline_state_version);
                list2.list.Dispatch(W / 8, H / 8, 1);
            }
            copy_statistics_out(&list2);
            list2.close();
            host.execute(&[&list2]);
            drop(list2);
            check_cb();

            let statistics = read_statistics();
            assert_eq!(
                statistics,
                [0, 0, 0, EXP_WRITTEN, EXP_ZERO],
                "{} Path B (same-list untracked): [pre_nz={}, wr_err={}, zero_err={}, ok_wr={}, ok_zero={}]",
                case.name,
                statistics[0],
                statistics[1],
                statistics[2],
                statistics[3],
                statistics[4]
            );
            eprintln!(
                "[S3-VERIFY] {} Path B (same-list untracked): PASS ({TOTAL} px, 0 err)",
                case.name
            );
        }

        // --- PATH C: Cross-list back-to-back in ONE ExecuteCommandLists submission ---
        {
            let list1 = host.new_list().unwrap();
            list1.mark_work();
            bind_compute(&list1);
            title_barrier(&list1, tex.entry(SRV_STATE, UAV_STATE, 0));
            flush(&list1);
            unsafe {
                list1.list.SetPipelineState(pipeline_state_fill);
                list1.list.Dispatch(W / 8, H / 8, 1);
            }
            list1.close();

            let list2 = host.new_list().unwrap();
            list2.mark_work();
            reset_statistics(&list2);
            bind_compute(&list2);
            title_barrier(&list2, tex.entry(NOTHING, UAV_STATE, DISCARD));
            flush(&list2);
            unsafe {
                list2.list.SetPipelineState(pipeline_state_part);
                list2.list.Dispatch(W / 8, H / 8, 1);
            }
            title_barrier(&list2, tex.entry(UAV_STATE, SRV_STATE, 0));
            flush(&list2);
            unsafe {
                list2.list.SetPipelineState(pipeline_state_version);
                list2.list.Dispatch(W / 8, H / 8, 1);
            }
            copy_statistics_out(&list2);
            list2.close();

            host.execute(&[&list1, &list2]);
            drop(list1);
            drop(list2);
            check_cb();

            let statistics = read_statistics();
            assert_eq!(
                statistics,
                [0, 0, 0, EXP_WRITTEN, EXP_ZERO],
                "{} Path C (cross-list overlap): [pre_nz={}, wr_err={}, zero_err={}, ok_wr={}, ok_zero={}]",
                case.name,
                statistics[0],
                statistics[1],
                statistics[2],
                statistics[3],
                statistics[4]
            );
            eprintln!(
                "[S3-VERIFY] {} Path C (cross-list overlap): PASS ({TOTAL} px, 0 err)",
                case.name
            );
        }
    }
}

fn readback_bytes(host: &Host, tex: &AliasTex, from_state: (u32, u32, u32)) -> Vec<u8> {
    let list = host.new_list().unwrap();
    list.mark_work();
    title_barrier(&list, tex.entry(from_state, COPY_FROM, 0));
    flush(&list);
    let (buffer, positioned) =
        capture::read_back(&host.device, &list.list, &tex.1.texture).expect("read_back");
    let shape = positioned.Footprint;
    let bpp = match shape.Format {
        DXGI_FORMAT_R16G16B16A16_FLOAT => 8usize,
        _ => 4usize,
    };
    let table_row = shape.Width as usize * bpp;
    let table_rows = shape.Height as usize;
    let mut output = vec![0xAAu8; table_row * table_rows];
    list.defer_read_back(
        buffer,
        output.as_mut_ptr(),
        [table_row, table_rows, shape.RowPitch as usize],
    );
    list.close();
    host.execute(&[&list]);
    output
}

/// Verifies every selected discard-clear executes with KnownZero birth elision disabled,
/// including fresh committed textures, previously written textures, and title clear colors.
#[test]
#[ignore = "requires hardware/Wine D3D12 enhanced barriers; run in isolation"]
fn s3_known_zero_birth_elision_stays_disabled_on_hardware() {
    assert!(
        s3_fast_clear_enabled(),
        "run with VELO_S3_FAST_CLEAR=1 (default)"
    );
    crate::host::on_failure(|notice| panic!("HOST FAIL: {notice}"));
    // Exercise committed clearless UAV zeroing explicitly. Narrowed Auto skips it.
    unsafe {
        std::env::set_var("VELO_ALIAS_SHARE", "0");
        std::env::set_var("VELO_DISCARD_ZERO", "all");
    }
    let host = host().expect("D3D12 host with enhanced barriers");
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);
    let check_cb = || {
        if let Some(cb) = &callback {
            cb.assert_clean();
        }
        unsafe { host.device.GetDeviceRemovedReason() }.expect("device removed");
    };

    let pool_base = alloc_alias_pool_region(32 << 20);

    // 1. Fresh committed alias-pool texture: both the first DISCARD and the
    //    second DISCARD after an RTV write execute their selected S3 clear.
    let texture_a = AliasTex::create(
        pool_base,
        128,
        64,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        LAYOUT_UNDEFINED,
        None,
    );
    assert!(!texture_a.1.pooled(), "committed texture expected");
    assert!(texture_a.1.s3_upgraded_rtv());
    assert_eq!(
        texture_a.1.clear_color(),
        None,
        "S3 creation clear is absent from title metadata"
    );
    assert!(!texture_a.1.is_known_zero_at_birth());
    let earlier = known_zero_elided_count();
    {
        let list = host.new_list().unwrap();
        list.mark_work();
        title_barrier(&list, texture_a.entry(NOTHING, UAV_STATE, DISCARD));
        flush(&list);
        list.close();
        host.execute(&[&list]);
    }
    assert_eq!(
        known_zero_elided_count(),
        earlier,
        "first DISCARD must execute the selected S3 clear"
    );
    let raw_bytes = readback_bytes(host, &texture_a, UAV_STATE);
    assert!(
        raw_bytes.iter().all(|&byte| byte == 0),
        "fresh committed texture must read bit-exact zero after DISCARD"
    );
    check_cb();

    let before2 = known_zero_elided_count();
    {
        let list = host.new_list().unwrap();
        list.mark_work();
        title_barrier(&list, texture_a.entry(COPY_FROM, RT_STATE, 0));
        flush(&list);
        let rtv = host.rtv(0, Some(&texture_a.1.texture), None);
        unsafe {
            list.list
                .ClearRenderTargetView(rtv, &[1.0, 0.5, 0.25, 1.0], None)
        };
        title_barrier(&list, texture_a.entry(NOTHING, UAV_STATE, DISCARD));
        flush(&list);
        list.close();
        host.execute(&[&list]);
    }
    assert_eq!(
        known_zero_elided_count(),
        before2,
        "second DISCARD must NOT elide"
    );
    let raw_bytes = readback_bytes(host, &texture_a, UAV_STATE);
    assert!(
        raw_bytes.iter().all(|&byte| byte == 0),
        "dirty texture after second DISCARD must read bit-exact zero"
    );
    check_cb();

    // 2. Pre-written before first DISCARD: transition without DISCARD -> write non-zero -> first DISCARD
    //    MUST NOT elide and MUST clear to zero!
    let texture_b = AliasTex::create(
        pool_base + (4 << 20),
        128,
        64,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        LAYOUT_UNDEFINED,
        None,
    );
    assert!(!texture_b.1.is_known_zero_at_birth());
    let before_b = known_zero_elided_count();
    {
        let list = host.new_list().unwrap();
        list.mark_work();
        title_barrier(&list, texture_b.entry(NOTHING, RT_STATE, 0));
        flush(&list);
        let rtv = host.rtv(0, Some(&texture_b.1.texture), None);
        unsafe {
            list.list
                .ClearRenderTargetView(rtv, &[1.0, 0.75, 0.5, 1.0], None)
        };
        title_barrier(&list, texture_b.entry(NOTHING, UAV_STATE, DISCARD));
        flush(&list);
        list.close();
        host.execute(&[&list]);
    }
    assert_eq!(
        known_zero_elided_count(),
        before_b,
        "pre-written texture must NEVER elide first DISCARD"
    );
    let raw_bytes = readback_bytes(host, &texture_b, UAV_STATE);
    assert!(
        raw_bytes.iter().all(|&byte| byte == 0),
        "pre-written texture must read bit-exact zero after first DISCARD"
    );
    check_cb();

    // 3. Non-zero creation clear color: birth zeros do NOT match clear_color, so KnownZero must NOT elide!
    let texture_c = AliasTex::create(
        pool_base + (8 << 20),
        128,
        64,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        LAYOUT_UNDEFINED,
        Some((DXGI_FORMAT_R8G8B8A8_UNORM, [1.0, 0.0, 1.0, 1.0])),
    );
    let before_c = known_zero_elided_count();
    {
        let list = host.new_list().unwrap();
        list.mark_work();
        title_barrier(&list, texture_c.entry(NOTHING, SRV_STATE, DISCARD));
        flush(&list);
        list.close();
        host.execute(&[&list]);
    }
    assert_eq!(
        known_zero_elided_count(),
        before_c,
        "non-zero clear_color must not elide via KnownZero"
    );
    let raw_bytes = readback_bytes(host, &texture_c, SRV_STATE);
    for chunk in raw_bytes.chunks_exact(4) {
        assert_eq!(
            chunk,
            &[255, 0, 255, 255],
            "non-zero clear color must be applied"
        );
    }
    check_cb();
    eprintln!(
        "[S3-VERIFY] KnownZero birth elision disabled with zero and non-zero clear colors: PASS"
    );
}

/// Verifies `VELO_S3_FAST_CLEAR=0` disables RTV upgrade & KnownZero and keeps
/// the legacy UAV-only `Taken::Copied` (`ZeroCopyPlan`) path cleanly.
#[test]
#[ignore = "run in a dedicated process with VELO_S3_FAST_CLEAR=0"]
fn s3_disabled_fallback_keeps_uav_only_copy_path() {
    if s3_fast_clear_enabled() {
        eprintln!("skip: run this test with VELO_S3_FAST_CLEAR=0");
        return;
    }
    crate::host::on_failure(|notice| panic!("HOST FAIL: {notice}"));
    // Exercise committed clearless UAV zeroing explicitly. Narrowed Auto skips it.
    unsafe {
        std::env::set_var("VELO_ALIAS_SHARE", "0");
        std::env::set_var("VELO_DISCARD_ZERO", "all");
    }
    let host = host().expect("D3D12 host with enhanced barriers");
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);

    let pool_base = alloc_alias_pool_region(16 << 20);
    let tex = AliasTex::create(
        pool_base,
        128,
        64,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        LAYOUT_UNDEFINED,
        None,
    );
    assert!(!tex.1.s3_upgraded_rtv(), "S3 off must not upgrade UAV-only");
    assert!(
        !tex.1
            .desc()
            .Flags
            .contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET),
        "S3 off host desc must remain UAV-only"
    );
    assert!(
        !tex.1.is_known_zero_at_birth(),
        "S3 off must disable KnownZero"
    );

    let list = host.new_list().unwrap();
    list.mark_work();
    title_barrier(
        &list,
        tex.entry(NOTHING, (SYNC_COPY, ACCESS_COPY_DEST, LAYOUT_COPY_DEST), 0),
    );
    flush(&list);
    let row_bytes = 128 * 4;
    let total_bytes = row_bytes * 64;
    let (source, pointer) = list.upload(host, total_bytes as u64).unwrap();
    unsafe { ptr::write_bytes(pointer, 0x7E, total_bytes) };
    let target_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { mem::transmute_copy(&tex.1.texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let source_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { mem::transmute_copy(&source) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 128,
                    Height: 64,
                    Depth: 1,
                    RowPitch: row_bytes as u32,
                },
            },
        },
    };
    unsafe {
        list.list
            .CopyTextureRegion(&target_loc, 0, 0, 0, &source_loc, None)
    };
    title_barrier(&list, tex.entry(NOTHING, UAV_STATE, DISCARD));
    flush(&list);
    assert!(
        tex.1.cached_zero_copy_plan().is_some(),
        "S3 off UAV-only discard must use ZeroCopyPlan (Taken::Copied)"
    );
    list.close();
    host.execute(&[&list]);
    drop(list);

    let raw_bytes = readback_bytes(host, &tex, UAV_STATE);
    assert!(
        raw_bytes.iter().all(|&byte| byte == 0),
        "S3 off Taken::Copied must zero all bytes"
    );
    if let Some(cb) = &callback {
        cb.assert_clean();
    }
    eprintln!("[S3-VERIFY] VELO_S3_FAST_CLEAR=0 fallback (Taken::Copied): PASS");
}

/// Hardware regression test for pooled alias siblings and pending barriers:
/// 1. Pooled alias siblings (`VELO_ALIAS_SHARE=1`): A enters UAV -> SRV, pooled
///    sibling B on the exact same heap bytes enters RT and clears to non-zero,
///    then A re-enters UAV via DISCARD in the SAME command list without calling
///    `flush()` after intermediate barriers (exercising pending-barrier flush +
///    pooled `Ambiguous` fallback -> `FLUSH_FOR_RT_CLEAR` + `UNDEFINED/DISCARD -> RT`).
#[test]
#[ignore = "requires hardware/Wine D3D12 enhanced barriers; run in isolation with VELO_ALIAS_SHARE=1"]
fn s3_pooled_alias_sibling_same_list_reentry_and_pending_barriers() {
    crate::host::on_failure(|notice| panic!("HOST FAIL: {notice}"));
    assert!(s3_fast_clear_enabled(), "run with VELO_S3_FAST_CLEAR=1");
    unsafe {
        std::env::set_var("VELO_ALIAS_SHARE", "1");
        std::env::set_var("VELO_DISCARD_ZERO", "auto");
    }
    let host = host().expect("D3D12 host with enhanced barriers");
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);

    static SIB_PART: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static SIB_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn sib_share(origin: usize, destination: usize, output: &mut Vec<(usize, [usize; 2])>) -> bool {
        let (base, piece) = (SIB_AT.load(Relaxed), SIB_PART.load(Relaxed));
        output.extend(
            (origin..destination)
                .step_by(64 << 10)
                .map(|index| (index, [1, (index - base) % piece])),
        );
        true
    }

    const HALF: usize = 16 << 20;
    let space_left = std::alloc::Layout::from_size_align(2 * HALF, 64 << 10).unwrap();
    let base = unsafe { std::alloc::alloc_zeroed(space_left) } as usize;
    assert_ne!(base, 0);
    SIB_AT.store(base, Relaxed);
    SIB_PART.store(HALF, Relaxed);
    regions::mapped_pages_from(sib_share);
    let (category, flag_bits, protect) = POOL;
    regions::reserved(base, 2 * HALF, category, flag_bits, protect, false);

    // Register both pooled members BEFORE creating host copies so poolheap places both in one shared heap!
    let make_guest = |address: usize, flags: D3D12_RESOURCE_FLAGS| {
        let descriptor = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: flags,
            ..Default::default()
        };
        let mut raw_value = null();
        let device = ptr::without_provenance::<u8>(8);
        assert_eq!(
            resource::create_at_address(
                device.cast(),
                address as u64,
                from_ref(&descriptor).cast(),
                LAYOUT_UNDEFINED,
                null(),
                &resource::PAGEABLE_IIDS[0],
                &mut raw_value,
            ),
            S_OK
        );
        unsafe { IUnknown::from_raw(raw_value.cast_mut().cast()) }
    };
    let raw_a = make_guest(base, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let raw_b = make_guest(
        base + HALF,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    );
    let texture_a = AliasTex(
        raw_a.clone(),
        resource::host_copy(raw_a.as_raw().cast()).unwrap(),
    );
    let texture_b = AliasTex(
        raw_b.clone(),
        resource::host_copy(raw_b.as_raw().cast()).unwrap(),
    );
    assert!(
        texture_a.1.pooled() && texture_b.1.pooled(),
        "both siblings must be pooled in shared heap"
    );
    assert!(
        texture_a.1.s3_upgraded_rtv(),
        "UAV-only pooled sibling A must be S3-upgraded"
    );
    assert_eq!(
        texture_a.1.clear_color(),
        None,
        "S3 creation clear is absent from title metadata"
    );
    assert!(
        !texture_a.1.is_known_zero_at_birth(),
        "pooled texture must NEVER be known_zero_at_birth"
    );

    // Same-list sequence (pooled alias sibling re-entry with NO manual flush between A->SRV and B->RT, exercising pending barriers):
    // 1. A: UNDEFINED -> UAV + DISCARD
    // 2. A: UAV -> SRV (buffered in pending_barriers if deep_barriers on!)
    // 3. B (same heap bytes!): UNDEFINED -> RT + DISCARD, ClearRenderTargetView(non-zero!)
    // 4. A: UNDEFINED -> UAV + DISCARD (MUST NOT rewrite to SRV->RT; MUST flush B + zero A!)
    let list = host.new_list().unwrap();
    list.mark_work();
    title_barrier(&list, texture_a.entry(NOTHING, UAV_STATE, DISCARD));
    title_barrier(&list, texture_a.entry(UAV_STATE, SRV_STATE, 0));
    title_barrier(&list, texture_b.entry(NOTHING, RT_STATE, DISCARD));
    flush(&list);
    let rtv_b = host.rtv(0, Some(&texture_b.1.texture), None);
    unsafe {
        list.list
            .ClearRenderTargetView(rtv_b, &[1.0, 0.75, 0.5, 1.0], None)
    };
    title_barrier(&list, texture_a.entry(NOTHING, UAV_STATE, DISCARD));
    flush(&list);
    list.close();
    host.execute(&[&list]);
    drop(list);

    assert!(
        texture_a.1.cached_zero_copy_plan().is_none(),
        "pooled Auto must use S3 ROP fast-clear"
    );
    let raw_bytes = readback_bytes(host, &texture_a, UAV_STATE);
    assert!(
        raw_bytes.iter().all(|&byte| byte == 0),
        "pooled alias sibling A must read bit-exact zero after sibling B wrote shared heap"
    );
    if let Some(cb) = &callback {
        cb.assert_clean();
    }
    eprintln!("[S3-VERIFY] pooled alias sibling + pending barriers: PASS (262144 bytes, 0 err)");
}

/// Same-binary hardware check of v1 title barriers with external DXIL.
#[test]
#[ignore = "requires native enhanced-barrier D3D12 and the DXIL canary fixtures"]
fn store_provenance_direct_dispatch_canary() {
    use super::{
        ACCESS_INDIRECT_ARGUMENT, BufferRecord, COMPUTE_UAV, GROUP_BUFFER, SYNC_EXECUTE_INDIRECT,
    };
    use velo_shader::emit::StoreProvenance;

    velo_core::logging::init();
    assert!(
        crate::perf_flags::deep_barriers(),
        "run with VELO_DEEP_BARRIERS=1"
    );
    let folder =
        std::path::PathBuf::from(std::env::var_os("VELO_STORE_PROVENANCE_FIXTURES").unwrap());
    if std::env::var_os("VELO_STORE_PROVENANCE_AGILITY").is_some() {
        let mut sdk: Option<ID3D12SDKConfiguration1> = None;
        unsafe {
            D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).unwrap();
            let factory: ID3D12DeviceFactory = sdk
                .unwrap()
                .CreateDeviceFactory(620, windows::core::s!(".\\D3D12\\"))
                .unwrap();
            factory.ApplyToGlobalState().unwrap();
        }
    }
    let host = host().expect("D3D12 host with enhanced barriers");
    eprintln!(
        "[store-provenance] adapter: {}",
        wait_test_support::adapter_name(host)
    );
    static ERROR: AtomicI32 = AtomicI32::new(-1);
    let callback = Callback::listen(host, &ERROR);
    let root_signature = make_root_sig(&host.device);
    let shader = |name| {
        let code = std::fs::read(folder.join(name)).unwrap();
        (
            make_pso(&host.device, &root_signature, &code),
            StoreProvenance::scan_dxil(&code),
        )
    };
    let buffer_writer = shader("write_buffer.dxil");
    let image_writer = shader("write_image.dxil");
    let uav_reader = shader("read_uav.dxil");
    let srv_reader = shader("read_srv.dxil");
    let local_only = shader("local_only.dxil");
    let verify = shader("verify.dxil");
    assert!(uav_reader.1.is_read_only() && uav_reader.1.accesses_resources);
    assert!(srv_reader.1.is_read_only() && srv_reader.1.accesses_resources);
    assert!(local_only.1.is_read_only() && !local_only.1.accesses_resources);
    assert!(buffer_writer.1.writes_any_unknown_buffer());
    assert!(matches!(
        std::env::var("VELO_STORE_PROVENANCE").as_deref(),
        Ok("0" | "1")
    ));
    assert_eq!(
        image_writer.1.store_flags,
        StoreProvenance::STORES_DYNAMIC_HEAP_IMG
    );
    let use_provenance = crate::perf_flags::store_provenance();
    let before_elided = super::STORE_PROV_UAV_BARRIERS_ELIDED.load(Relaxed);
    let before_readers = super::STORE_PROV_READONLY_DISPATCHES.load(Relaxed);
    let before_binds = super::STORE_PROV_READONLY_UAV_BINDS_SKIPPED.load(Relaxed);

    let make_card = |flag_bits| {
        create_buffer(
            &host.device,
            D3D12_HEAP_TYPE_DEFAULT,
            64,
            flag_bits,
            D3D12_RESOURCE_STATE_COMMON,
        )
    };
    let guest = alloc_alias_pool_region(64 << 10);
    crate::shadow::register(guest, guest as u64, 64);
    let arguments_shadow = crate::shadow::find(guest as u64, 64).expect("guest argument buffer");
    let arguments = &arguments_shadow.buffer;
    let displacement =
        arguments_shadow.gpu(guest as u64) - unsafe { arguments.GetGPUVirtualAddress() };
    let card = make_card(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let rb = create_buffer(
        &host.device,
        D3D12_HEAP_TYPE_READBACK,
        64,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let picture = AliasTex::create(
        alloc_alias_pool_region(4 << 20),
        16,
        16,
        DXGI_FORMAT_R32_UINT,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        LAYOUT_UNDEFINED,
        None,
    );
    let heap: ID3D12DescriptorHeap = unsafe {
        host.device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 5,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
    }
    .unwrap();
    let step = unsafe {
        host.device
            .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
    };
    let cpu = |number: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: unsafe { heap.GetCPUDescriptorHandleForHeapStart() }.ptr + (number * step) as usize,
    };
    let gpu = |number: u32| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: unsafe { heap.GetGPUDescriptorHandleForHeapStart() }.ptr + u64::from(number * step),
    };
    let raw_descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                NumElements: 16,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                ..Default::default()
            },
        },
    };
    unsafe {
        host.device
            .CreateUnorderedAccessView(&picture.1.texture, None, None, cpu(0));
        let mut arguments_descriptor = raw_descriptor;
        arguments_descriptor.Anonymous.Buffer.FirstElement = displacement / 4;
        host.device
            .CreateUnorderedAccessView(arguments, None, Some(&arguments_descriptor), cpu(1));
        host.device
            .CreateUnorderedAccessView(&picture.1.texture, None, None, cpu(2));
        host.device
            .CreateUnorderedAccessView(&card, None, Some(&raw_descriptor), cpu(3));
        host.device
            .CreateShaderResourceView(&picture.1.texture, None, cpu(4));
    }
    let list = host.new_list().unwrap();
    unsafe {
        list.list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.list.SetComputeRootSignature(&root_signature);
        list.list.SetComputeRootDescriptorTable(1, gpu(0));
        list.list.SetComputeRootDescriptorTable(2, gpu(4));
    }
    let global = |barrier: super::Global| {
        let record = BufferRecord {
            sync: barrier.sync,
            access: barrier.access,
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let group = Group {
            kind: GROUP_BUFFER,
            count: 1,
            records: from_ref(&record).cast(),
        };
        title_groups(&list, 1, from_ref(&group).cast())
    };
    let dispatch = |(pipeline_state, stores): &(ID3D12PipelineState, StoreProvenance)| {
        let read_only = use_provenance && stores.is_read_only();
        let resource_free = read_only && !stores.accesses_resources;
        super::flush_for_shader_dispatch(&list, resource_free);
        super::mark_dispatch(&list, read_only, resource_free);
        unsafe {
            list.list.SetPipelineState(pipeline_state);
            list.list.Dispatch(1, 1, 1);
        }
    };
    title_barrier(&list, picture.entry(NOTHING, UAV_STATE, 0));
    arguments_shadow.gpu_writes(&list, guest as u64, 64);
    dispatch(&buffer_writer);
    dispatch(&image_writer);
    global(COMPUTE_UAV);
    let mut resource = [0; 14];
    resource[0] = 1; // buffer
    resource[4] = 64; // width
    let mut resource_view = [0; 16];
    resource_view[0] = DXGI_FORMAT_R32_TYPELESS.0 as u32;
    resource_view[1] = D3D12_UAV_DIMENSION_BUFFER.0 as u32;
    resource_view[4] = 16;
    resource_view[8] = D3D12_BUFFER_UAV_FLAG_RAW.0 as u32;
    resource_view[10] = guest as u32;
    resource_view[11] = (guest as u64 >> 32) as u32;
    crate::draw::store_provenance_canary_uav(
        &list,
        &crate::descriptor::View::Placed(true, resource.into(), resource_view.into()),
        &uav_reader.1,
    );
    dispatch(&uav_reader);
    global(COMPUTE_UAV);
    assert_eq!(
        super::STORE_PROV_UAV_BARRIERS_ELIDED.load(Relaxed),
        before_elided,
        "kept WAR"
    );
    dispatch(&buffer_writer);
    title_barrier(&list, picture.entry(UAV_STATE, SRV_STATE, 0));
    flush(&list);
    global(COMPUTE_UAV);
    dispatch(&srv_reader);
    global(COMPUTE_UAV);
    assert_eq!(
        super::STORE_PROV_UAV_BARRIERS_ELIDED.load(Relaxed),
        before_elided,
        "kept SRV WAR"
    );
    dispatch(&srv_reader);
    global(COMPUTE_UAV);
    dispatch(&local_only);
    global(COMPUTE_UAV);
    dispatch(&local_only);

    let indirect_descriptor = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
        ..Default::default()
    };
    let mut indirect: Option<ID3D12CommandSignature> = None;
    unsafe {
        host.device.CreateCommandSignature(
            &D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: 12,
                NumArgumentDescs: 1,
                pArgumentDescs: &indirect_descriptor,
                NodeMask: 0,
            },
            None,
            &mut indirect,
        )
    }
    .unwrap();
    assert!(global(super::Global {
        sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
    }));
    flush(&list);
    list.mark_work();
    unsafe {
        list.list.SetComputeRootDescriptorTable(1, gpu(2));
        list.list.SetPipelineState(&verify.0);
        list.list
            .ExecuteIndirect(&indirect.unwrap(), 1, arguments, displacement, None, 0);
    }
    global(super::Global {
        sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
    });
    flush(&list);
    list.mark_work();
    unsafe { list.list.CopyBufferRegion(&rb, 0, &card, 0, 4) };
    list.close();
    host.execute(&[&list]);
    drop(list);
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
    if let Some(callback) = callback {
        callback.assert_clean();
    }
    let mut mapped = null_mut();
    unsafe {
        rb.Map(
            0,
            Some(&D3D12_RANGE { Begin: 0, End: 4 }),
            Some(&mut mapped),
        )
    }
    .unwrap();
    let raw_bytes = unsafe { mapped.cast::<[u8; 4]>().read_unaligned() };
    unsafe { rb.Unmap(0, None) };
    assert_eq!(u32::from_le_bytes(raw_bytes), 0xcafe_1234);
    let readers = super::STORE_PROV_READONLY_DISPATCHES.load(Relaxed) - before_readers;
    let elided = super::STORE_PROV_UAV_BARRIERS_ELIDED.load(Relaxed) - before_elided;
    let binds = super::STORE_PROV_READONLY_UAV_BINDS_SKIPPED.load(Relaxed) - before_binds;
    assert_eq!(binds, u64::from(use_provenance));
    assert_eq!(readers, 5 * u64::from(use_provenance));
    assert_eq!(elided, u64::from(use_provenance));
    eprintln!(
        "[store-provenance] readback BLAKE3={} readers={readers} binds_skipped={binds} elided={elided}",
        blake3::hash(&raw_bytes)
    );
    crate::shadow::unregister(guest, guest as u64);
}
