use super::hit::BOOT_STAMP_BYTES;
use super::state;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

use super::energy::{
    ComputePass, OutputState, Prepared, ReadView, WriteView, cached_pass, check_extent,
    check_texture, groups, texture_desc,
};
use super::hit::{Matched, MismatchSlot, mismatch_ring};

const ROOT: &str = "RootConstants(num32BitConstants=20, b0), DescriptorTable(SRV(t0, numDescriptors=6), UAV(u0, numDescriptors=2))";
static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();

fn pass() -> Result<&'static ComputePass, &'static str> {
    cached_pass(&PASS, ROOT, "", SOURCE)
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    pass()?;
    mismatch_ring().map(|_| ())
}

/// The inputs must be compute-readable. The R16_FLOAT output goes from its read state to UAV and back.
pub(crate) fn record(
    host_list: &HostList,
    trace: &Matched,
    depth: &ID3D12Resource,
    normals: &ID3D12Resource,
    output: &ID3D12Resource,
    render: [u32; 2],
    jitter: [f32; 2],
    serial: u16,
) -> Result<(), &'static str> {
    plan(trace, depth, normals, output, render, jitter, serial)?.record(host_list);
    Ok(())
}

pub(crate) struct Plan<'a> {
    pass: Prepared<'a, 6, 2, 20>,
    mismatch: MismatchSlot<'static>,
    serial: u64,
}

pub(crate) fn plan<'a>(
    trace: &'a Matched,
    depth: &'a ID3D12Resource,
    normals: &'a ID3D12Resource,
    output: &'a ID3D12Resource,
    render: [u32; 2],
    jitter: [f32; 2],
    serial: u16,
) -> Result<Plan<'a>, &'static str> {
    let (reads, [output], data_words) = bindings(trace, depth, normals, output, render, jitter)?;
    let mismatch = mismatch_ring()?.acquire()?;
    let pass = pass()?.plan(
        reads,
        [output, mismatch.view()],
        data_words,
        groups(render, 8),
        OutputState::Read,
    )?;
    Ok(Plan {
        pass,
        mismatch,
        serial: state::stamp_serial(serial),
    })
}

impl Plan<'_> {
    pub(crate) fn record(self, host_list: &HostList) {
        self.pass.record(host_list);
        host_list.after_signal(self.mismatch.finish(&host_list.list, self.serial));
    }
}

pub(super) fn depth_view(
    resource: &ID3D12Resource,
    extent: [u32; 2],
) -> Result<ReadView<'_>, &'static str> {
    let descriptor = texture_desc(resource, extent)?;
    if descriptor
        .Flags
        .contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
    {
        return Err("raw reflection depth texture denies shader access");
    }
    let read = match descriptor.Format {
        DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        _ => return Err("raw reflection depth texture format is invalid"),
    };
    Ok(ReadView::texture(resource, read))
}

fn bindings<'a>(
    trace: &'a Matched,
    depth: &'a ID3D12Resource,
    normals: &'a ID3D12Resource,
    output: &'a ID3D12Resource,
    render: [u32; 2],
    jitter: [f32; 2],
) -> Result<([ReadView<'a>; 6], [WriteView<'a>; 1], [u32; 20]), &'static str> {
    check_extent(render)?;
    if trace.view.render != render || !jitter.iter().all(|this_jitter| this_jitter.is_finite()) {
        return Err("raw reflection distance view does not match the active view");
    }
    check_texture(normals, render, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
    let depth = depth_view(depth, render)?;
    let writes = [WriteView::texture(output, render, DXGI_FORMAT_R16_FLOAT)?];
    let reads = [
        ReadView::texture(normals, DXGI_FORMAT_R16G16B16A16_FLOAT),
        ReadView::texture(&trace.distance, DXGI_FORMAT_R16G16_FLOAT),
        ReadView::texture(&trace.owners, DXGI_FORMAT_R32_UINT),
        depth,
        ReadView::Stamp(&trace.stamp),
        ReadView::Stamp(&trace.clock),
    ];
    let mut data_words = [0; 20];
    data_words[..4].copy_from_slice(&[render[0], render[1], trace.grid[0], trace.grid[1]]);
    for (table_row, axis) in trace.camera.view_to_world[..3].iter().enumerate() {
        data_words[4 + table_row * 4..7 + table_row * 4]
            .copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
    }
    let projection = trace.camera.projection;
    data_words[7] = projection[0][0].to_bits();
    data_words[11] = projection[1][1].to_bits();
    data_words[15] = projection[3][2].to_bits();
    data_words[16] = projection[2][2].to_bits();
    data_words[17..19].copy_from_slice(&jitter.map(f32::to_bits));
    data_words[19] = trace.view.frame as u32;
    if unsafe { trace.stamp.GetDesc() }.Width == BOOT_STAMP_BYTES {
        data_words[2] |= 1 << 31;
    }
    Ok((reads, writes, data_words))
}

const SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    uint width;
    uint height;

    uint grid_width;
    uint grid_height;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    float depth_scale;
    float depth_bias;
    float2 jitter;
    uint frame;
};

Texture2D<float4> normals_in : register(t0);
Texture2D<float2> hit_in : register(t1);
Texture2D<uint> owner_in : register(t2);
Texture2D<float> depth_in : register(t3);
ByteAddressBuffer tile_stamp : register(t4);
ByteAddressBuffer present_stamp : register(t5);
RWTexture2D<float> hit_out : register(u0);
RWBuffer<uint> stamp_mismatch : register(u1);

#define finite(x) ((asuint(x) & 0x7f800000u) != 0x7f800000u)

bool unwritten_normal(float length_squared) {
    return !(finite(length_squared) && length_squared > 0.25);
}

bool traced_word(uint packed_owner) {
    return (packed_owner & 0x80000000u) != 0u && (packed_owner & 0x20000000u) == 0u && packed_owner != 0xffffffffu;
}

groupshared uint tile_need_halo;
groupshared uint valid_stamp;
groupshared float sm_hit[144];
groupshared float sm_z[144];
groupshared float3 sm_n[144];

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 id : SV_DispatchThreadID) {
    uint flat = gtid.y * 8u + gtid.x;
    bool boot_trace = (grid_width & 0x80000000u) != 0u;
    if (flat == 0u) {
        tile_need_halo = 0u;
        uint present_frame = present_stamp.Load(0);
        bool frame_matches = boot_trace
            ? tile_stamp.Load(0) == present_frame && tile_stamp.Load(16) == present_frame
            : tile_stamp.Load(0) == frame && present_frame == frame && tile_stamp.Load(16) == frame;
        bool camera_matches = !boot_trace || (
            all(abs(asfloat(tile_stamp.Load3(20)) - right) < 0.015)
            && all(abs(asfloat(tile_stamp.Load3(36)) - up) < 0.015)
            && all(abs(asfloat(tile_stamp.Load3(52)) - back) < 0.015));
        valid_stamp = uint(tile_stamp.Load(4) == 1u && frame_matches && camera_matches
            && all(abs(asfloat(tile_stamp.Load2(8)) - jitter) < 0.015));
        if (all(gid.xy == 0u)) stamp_mismatch[0] = 1u - valid_stamp;
    }
    GroupMemoryBarrierWithGroupSync();

    bool in_bounds = id.x < width && id.y < height;
    if (valid_stamp == 0u) {
        if (in_bounds) {
            float3 normal = normals_in[id.xy].xyz;
            hit_out[id.xy] = unwritten_normal(dot(normal, normal)) ? 65504.0 : 0.0;
        }
        return;
    }
    bool is_unwritten = false;
    float3 n = float3(0.0, 0.0, 1.0);
    float depth_tol = 0.1;
    float z = 0.0;
    float hit_distance = 0.0;
    uint2 grid = uint2(grid_width & 0x7fffffffu, grid_height);
    float4 trace_right = float4(right, scale_x);
    float4 trace_up = float4(up, scale_y);
    float4 trace_back = float4(back, depth_scale);
    float trace_bias = depth_bias;
    if (boot_trace) {
        trace_right = asfloat(tile_stamp.Load4(20));
        trace_up = asfloat(tile_stamp.Load4(36));
        trace_back = asfloat(tile_stamp.Load4(52));
        trace_bias = asfloat(tile_stamp.Load(68));
    }
    bool full = all(grid == uint2(width, height));
    bool need_halo = false;

    if (in_bounds) {
        float3 normal = normals_in[id.xy].xyz;
        float length_squared = dot(normal, normal);
        is_unwritten = unwritten_normal(length_squared);
        if (!is_unwritten) {
            n = normal * rsqrt(length_squared);
            float2 ndc = float2(((float)id.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)id.y + 0.5) / height * 2.0);
            float3 ray = normalize(ndc.x / trace_right.w * trace_right.xyz + ndc.y / trace_up.w * trace_up.xyz - trace_back.xyz);
            float n_dot_v = saturate(dot(n, -ray));
            depth_tol = 0.01 / max(n_dot_v, 0.1);
            z = trace_back.w / (depth_in[id.xy] + trace_bias);
            if (full && finite(z) && z > 0.0) {
                uint packed_owner = owner_in[id.xy];
                bool budgeted_full = packed_owner != 0xffffffffu && (packed_owner & 0xa0000000u) == 0xa0000000u;
                if (traced_word(packed_owner)) {
                    float distance = hit_in[id.xy].x;
                    if (finite(distance) && distance < 0.0) {
                        hit_distance = 65504.0;
                    } else if (finite(distance) && distance > 0.0 && distance < 65504.0) {
                        hit_distance = distance;
                    } else {
                        need_halo = true;
                    }
                } else if (budgeted_full) {
                    need_halo = true;
                }
            }
        }
    }

    if (need_halo) {
        InterlockedOr(tile_need_halo, 1u);
    }
    GroupMemoryBarrierWithGroupSync();

    if (tile_need_halo != 0u) {
        int2 tile_base = int2(gid.xy) * 8 - 2;
        for (uint idx = flat; idx < 144u; idx += 64u) {
            uint ty = idx / 12u;
            uint tx = idx - ty * 12u;
            int2 at = tile_base + int2(tx, ty);
            float sh = 0.0;
            float sz = 0.0;
            float3 sn = 0.0;
            if (at.x >= 0 && at.y >= 0 && at.x < int(width) && at.y < int(height)) {
                uint po = owner_in[at];
                if (traced_word(po)) {
                    float d = hit_in[at].x;
                    bool fh = finite(d) && d < 0.0;
                    if (fh || (finite(d) && d > 0.0 && d < 65504.0)) {
                        float oz = trace_back.w / (depth_in[at] + trace_bias);
                        float3 on = normals_in[at].xyz;
                        float ol = dot(on, on);
                        if (finite(oz) && oz > 0.0 && finite(ol) && ol > 0.25) {
                            sh = fh ? 65504.0 : d;
                            sz = oz;
                            sn = on * rsqrt(ol);
                        }
                    }
                }
            }
            sm_hit[ty * 12u + tx] = sh;
            sm_z[ty * 12u + tx] = sz;
            sm_n[ty * 12u + tx] = sn;
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (!in_bounds) {
        return;
    }
    if (is_unwritten) {
        hit_out[id.xy] = 65504.0;
        return;
    }

    if (need_halo) {
        const int2 offsets[24] = {
            int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1),
            int2(-1, -1), int2(-1, 1), int2(1, -1), int2(1, 1),
            int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2),
            int2(-2, -1), int2(-2, 1), int2(2, -1), int2(2, 1),
            int2(-1, -2), int2(1, -2), int2(-1, 2), int2(1, 2),
            int2(-2, -2), int2(-2, 2), int2(2, -2), int2(2, 2)
        };
        float best = 32.0;
        int2 local = int2(gtid.xy) + int2(2, 2);
        [loop]
        for (uint i = 0u; i < 24u; ++i) {
            if (i == 8u && hit_distance > 0.0) {
                break;
            }
            int2 at = local + offsets[i];
            float sh = sm_hit[at.y * 12u + at.x];
            if (!(sh > 0.0)) {
                continue;
            }
            float2 delta = float2(offsets[i]);
            float separation = dot(delta, delta);
            float oz = sm_z[at.y * 12u + at.x];
            if (separation >= best || abs(z - oz) > depth_tol * min(z, oz)) {
                continue;
            }
            if (dot(n, sm_n[at.y * 12u + at.x]) > 0.95) {
                hit_distance = sh;
                best = separation;
            }
        }
    } else if (!full && finite(z) && z > 0.0) {
        const int2 offsets[9] = {
            int2(0, 0),
            int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1),
            int2(-1, -1), int2(-1, 1), int2(1, -1), int2(1, 1)
        };
        float best = 32.0;
        [loop]
        for (uint i = 0u; i < 9u; ++i) {
            int2 sample_pos = int2(id.xy / 2) + offsets[i];
            if (any(sample_pos < 0) || any(sample_pos >= int2(grid))) {
                continue;
            }
            float distance = hit_in[sample_pos].x;
            uint packed_owner = owner_in[sample_pos];
            uint2 owner = uint2(sample_pos * 2) + ((packed_owner >> uint2(24, 25)) & 1);
            bool traced = traced_word(packed_owner);
            if (!traced || any(owner >= uint2(width, height))
                    || !finite(distance) || distance == 0.0 || distance >= 65504.0) {
                continue;
            }
            float2 delta = float2(owner) - float2(id.xy);
            float separation = dot(delta, delta);
            float owner_z = trace_back.w / (depth_in[owner] + trace_bias);
            if (separation >= best || !finite(owner_z) || owner_z <= 0.0
                    || abs(z - owner_z) > depth_tol * min(z, owner_z)) {
                continue;
            }
            float3 owner_n = normals_in[owner].xyz;
            float owner_length = dot(owner_n, owner_n);
            if (finite(owner_length) && owner_length > 0.25 && dot(n, owner_n) > 0.95 * sqrt(owner_length)) {
                hit_distance = distance < 0.0 ? 65504.0 : distance;
                best = separation;
                if (i == 0u) {
                    break;
                }
            }
        }
    }
    hit_out[id.xy] = hit_distance;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrraw::energy::{
        GUIDES_READ,
        tests::{Fixture, READ, bytes_u16, bytes_u32},
    };
    use crate::rrraw::hit::{
        Camera, MismatchRing, MismatchSlot, View, buffer, list2, mark_on, note_on, present_on,
        take_from,
        tests::{camera_fixture, timeline_fixture},
    };
    use std::array;
    use std::iter;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn rrraw_distance_fill_rejects_bad_normals_and_maps_sky() {
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, "", SOURCE);
        let no_normal_gate = SOURCE.replace("dot(n, sm_n[at.y * 12u + at.x]) > 0.95", "true");
        assert_ne!(no_normal_gate, SOURCE);
        let control = this_fixture.pass(ROOT, "", &no_normal_gate);
        let render = [7, 1];
        let test_setup = DistanceFixture::new(
            &mut this_fixture,
            render,
            render,
            &[0, 0x4000, 0, 0x4a00, 0, 0xbc00, 0],
            &[
                u32::MAX,
                0x80000000,
                0xa0000000,
                0x80000000,
                u32::MAX,
                0x80000000,
                0x80000000,
            ],
            &[
                [0; 4],
                [0x3c00, 0, 0, 0],
                [0, 0, 0x3c00, 0],
                [0, 0, 0x3c00, 0],
                [0, 0, 0x3c00, 0],
                [0, 0, 0x3c00, 0],
                [0, 0, 0x3c00, 0],
            ],
        );
        test_setup.mark(&this_fixture, None);
        test_setup.dispatch(&mut this_fixture, &pass, [0.0; 2]);
        let actual = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        test_setup.dispatch(&mut this_fixture, &control, [0.0; 2]);
        let falsified = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        this_fixture.run();
        assert_eq!(
            actual.u16_words(),
            [0x7bff, 0x4000, 0x4a00, 0x4a00, 0, 0x7bff, 0x7bff]
        );
        assert_eq!(falsified.u16_words()[2], 0x4000);
    }

    #[test]
    fn rrraw_distance_gpu_stamp_rejects_stale_frame_and_wrong_jitter() {
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, "", SOURCE);
        let drop_sky_source = SOURCE.replace(
            "unwritten_normal(dot(normal, normal)) ? 65504.0 : 0.0",
            "0.0",
        );
        assert_ne!(drop_sky_source, SOURCE);
        let drop_sky = this_fixture.pass(ROOT, "", &drop_sky_source);
        let render = [3, 1];
        let test_setup = DistanceFixture::new(
            &mut this_fixture,
            render,
            [2, 1],
            &[0x4000, 0x4a00],
            &[0x80000000, 0x80000000],
            &[[0, 0, 0x3c00, 0], [0, 0, 0x3c00, 0], [0; 4]],
        );
        test_setup.mark(&this_fixture, None);
        test_setup.dispatch(&mut this_fixture, &pass, [0.014, 0.0]);
        let hit = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        test_setup.dispatch(&mut this_fixture, &pass, [0.015, 0.0]);
        let wrong_jitter = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        test_setup.mark(
            &this_fixture,
            Some(test_setup.trace.view.frame.wrapping_sub(1) as u32),
        );
        test_setup.dispatch(&mut this_fixture, &pass, [0.0; 2]);
        let stale = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        test_setup.dispatch(&mut this_fixture, &drop_sky, [0.0; 2]);
        let control = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        this_fixture.run();
        assert_eq!(hit.u16_words(), [0x4000, 0x4000, 0x7bff]);
        assert_eq!(wrong_jitter.u16_words(), [0, 0, 0x7bff]);
        assert_eq!(stale.u16_words(), [0, 0, 0x7bff]);
        assert_eq!(control.u16_words(), [0; 3]);
    }

    #[test]
    fn rrraw_distance_future_draw_cannot_impersonate_the_current_clock() {
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, "", SOURCE);
        let omit_producer_check = SOURCE.replace(" && tile_stamp.Load(16) == frame", "");
        assert_ne!(omit_producer_check, SOURCE);
        let control = this_fixture.pass(ROOT, "", &omit_producer_check);
        let render = [1, 1];
        let test_setup = DistanceFixture::new(
            &mut this_fixture,
            render,
            render,
            &[0x4000],
            &[0x80000000],
            &[[0, 0, 0x3c00, 0]],
        );
        let list = list2(&this_fixture.list).unwrap();
        let frame = test_setup.trace.view.frame;
        present_on(&list, &test_setup.trace.clock, frame);
        mark_on(
            &list,
            &test_setup.trace.stamp,
            &test_setup.trace.clock,
            [0.0; 2],
            frame + 1,
            None,
        );
        test_setup.dispatch(&mut this_fixture, &pass, [0.0; 2]);
        let actual = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        test_setup.dispatch(&mut this_fixture, &control, [0.0; 2]);
        let wrong_pair = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        this_fixture.run();
        assert_eq!(actual.u16_words(), [0]);
        assert_eq!(wrong_pair.u16_words(), [0x4000]);
    }

    #[test]
    fn rrraw_distance_can_record_before_the_boot_producer() {
        use crate::rrraw::hit::{Stamp, boot_stamp, mark_boot_on};
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, "", SOURCE);
        let mut test_setup = DistanceFixture::new(
            &mut this_fixture,
            [1, 1],
            [1, 1],
            &[0x4000],
            &[0x80000000],
            &[[0, 0, 0x3c00, 0]],
        );
        test_setup.trace.stamp = boot_stamp(&this_fixture.device).unwrap();
        let producer_view = View {
            frame: test_setup.trace.view.frame + 1,
            ..test_setup.trace.view
        };
        let camera = test_setup.trace.camera;
        // The evaluate uses the producer projection even if its own frame estimate
        // and projection were obtained before the preceding present.
        test_setup.trace.camera.projection[3][2] = f32::NAN;
        let allocation: ID3D12CommandAllocator = unsafe {
            this_fixture
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap()
        };
        let mut producer: ID3D12GraphicsCommandList = unsafe {
            this_fixture
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                .unwrap()
        };
        std::mem::swap(&mut this_fixture.list, &mut producer);
        let slot = test_setup.feedback.acquire().unwrap();
        test_setup.dispatch_with_slot(&mut this_fixture, &pass, [0.0; 2], &slot);
        slot.finish(&this_fixture.list, 65_541)(crate::host::QueueFence { queue: 0, value: 7 });
        let result = this_fixture.read(&test_setup.output, 2, GUIDES_READ);
        assert_eq!(test_setup.feedback.poll(|_| 6), Ok(None));

        let producer_native = list2(&producer).unwrap();
        present_on(
            &producer_native,
            &test_setup.trace.clock,
            producer_view.frame,
        );
        mark_boot_on(
            &producer_native,
            &test_setup.trace.stamp,
            &test_setup.trace.clock,
            camera,
            producer_view,
            false,
        );
        this_fixture.run_lists(&[&producer, &this_fixture.list]);
        assert_eq!(
            test_setup.feedback.poll(|_| 7),
            Ok(Some((65_541, Stamp::Matched)))
        );
        assert_eq!(result.u16_words(), [0x4000]);
    }

    #[test]
    fn rrraw_distance_accepts_interleaved_notes_for_both_consuming_frames() {
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, "", SOURCE);
        let render = [1, 1];
        let mut test_setup = DistanceFixture::new(
            &mut this_fixture,
            render,
            render,
            &[0x4000],
            &[0x80000000],
            &[[0, 0, 0x3c00, 0]],
        );
        let timeline = timeline_fixture(&this_fixture.device);
        let allocation: ID3D12CommandAllocator = unsafe {
            this_fixture
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap()
        };
        let mut next_list: ID3D12GraphicsCommandList = unsafe {
            this_fixture
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                .unwrap()
        };
        let first = test_setup.trace.view;
        let second = View {
            frame: first.frame + 1,
            ..first
        };
        let constants = camera_fixture();
        let note = |list, resource_view| {
            note_on(
                &list2(list).unwrap(),
                &timeline,
                resource_view,
                render,
                &test_setup.trace.distance,
                &test_setup.trace.owners,
                &constants,
                false,
            )
            .unwrap()
        };
        present_on(
            &list2(&this_fixture.list).unwrap(),
            &timeline.clock,
            first.frame,
        );
        let first_stamp = note(&this_fixture.list, first);
        let next_stamp = note(&next_list, second);
        assert!(first_stamp == next_stamp);

        let cpu_mismatches = AtomicU64::new(0);
        let mut hits = Vec::new();
        for (resource_view, serial) in [(first, 19), (second, 20)] {
            if resource_view == second {
                std::mem::swap(&mut this_fixture.list, &mut next_list);
            }
            let jitter = test_setup.trace.camera.jitter_pixels(render);
            test_setup.trace =
                take_from(&timeline, resource_view, jitter, &cpu_mismatches).unwrap();
            let slot = test_setup.feedback.acquire().unwrap();
            test_setup.dispatch_with_slot(&mut this_fixture, &pass, jitter, &slot);
            slot.finish(&this_fixture.list, serial)(crate::host::QueueFence {
                queue: 0,
                value: serial.into(),
            });
            hits.push(this_fixture.read(&test_setup.output, 2, GUIDES_READ));
            if resource_view == first {
                present_on(
                    &list2(&this_fixture.list).unwrap(),
                    &timeline.clock,
                    second.frame,
                );
            }
        }
        this_fixture.run_lists(&[&next_list, &this_fixture.list]);
        assert_eq!(cpu_mismatches.load(Ordering::Relaxed), 0);
        use crate::rrraw::hit::Stamp;
        assert_eq!(
            test_setup.feedback.poll(|_| 20),
            Ok(Some((19, Stamp::Matched)))
        );
        assert_eq!(
            test_setup.feedback.poll(|_| 20),
            Ok(Some((20, Stamp::Matched)))
        );
        assert_eq!(test_setup.feedback.poll(|_| 20), Ok(None));
        for hit in hits {
            assert_eq!(hit.u16_words(), [0x4000]);
        }
    }

    #[test]
    fn rrraw_distance_gpu_readback_is_fenced_and_tags_the_token() {
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, "", SOURCE);
        let silent_source = SOURCE.replace(
            "stamp_mismatch[0] = 1u - valid_stamp",
            "stamp_mismatch[0] = 0u",
        );
        assert_ne!(silent_source, SOURCE);
        let silent = this_fixture.pass(ROOT, "", &silent_source);
        let render = [1, 1];
        let test_setup = DistanceFixture::new(
            &mut this_fixture,
            render,
            render,
            &[0x4000],
            &[0x80000000],
            &[[0, 0, 0x3c00, 0]],
        );
        for (pass, serial, stale) in [
            (&pass, 19, None),
            (&pass, 30, Some(70)),
            (&silent, 44, Some(70)),
        ] {
            test_setup.mark(&this_fixture, stale);
            let slot = test_setup.feedback.acquire().unwrap();
            test_setup.dispatch_with_slot(&mut this_fixture, pass, [0.0; 2], &slot);
            let submitted = slot.finish(&this_fixture.list, serial);
            submitted(crate::host::QueueFence {
                queue: 0,
                value: u64::from(serial),
            });
        }
        assert_eq!(test_setup.feedback.poll(|_| 0).unwrap(), None);
        this_fixture.run();
        use crate::rrraw::hit::Stamp;
        assert_eq!(
            test_setup.feedback.poll(|_| 19).unwrap(),
            Some((19, Stamp::Matched))
        );
        assert_eq!(test_setup.feedback.poll(|_| 19).unwrap(), None);
        assert_eq!(
            test_setup.feedback.poll(|_| 30).unwrap(),
            Some((30, Stamp::Mismatched))
        );
        assert_eq!(
            test_setup.feedback.poll(|_| 44).unwrap(),
            Some((44, Stamp::Matched))
        );
        assert_eq!(test_setup.feedback.poll(|_| 44).unwrap(), None);
    }

    struct DistanceFixture {
        trace: Matched,
        depth: ID3D12Resource,
        normals: ID3D12Resource,
        output: ID3D12Resource,
        feedback: MismatchRing,
    }

    impl DistanceFixture {
        fn new(
            test_setup: &mut Fixture,
            render: [u32; 2],
            grid: [u32; 2],
            distances: &[u16],
            owners: &[u32],
            normals: &[[u16; 4]],
        ) -> Self {
            let pixels = (render[0] * render[1]) as usize;
            let distance = test_setup.texture(
                grid,
                DXGI_FORMAT_R16G16_FLOAT,
                4,
                &bytes_u16(
                    distances
                        .iter()
                        .flat_map(|&this_distance| [this_distance, 0]),
                ),
                READ,
                false,
            );
            let owners = test_setup.texture(
                grid,
                DXGI_FORMAT_R32_UINT,
                4,
                &bytes_u32(owners.iter().copied()),
                READ,
                false,
            );
            let depth = test_setup.texture(
                render,
                DXGI_FORMAT_R32_FLOAT,
                4,
                &bytes_u32(iter::repeat_n(0.5f32.to_bits(), pixels)),
                READ,
                false,
            );
            let normals = test_setup.texture(
                render,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                8,
                &bytes_u16(normals.iter().flatten().copied()),
                READ,
                false,
            );
            let output = test_setup.texture(
                render,
                DXGI_FORMAT_R16_FLOAT,
                2,
                &bytes_u16(iter::repeat_n(0x1234, pixels)),
                GUIDES_READ,
                true,
            );
            let identity = array::from_fn(|r| array::from_fn(|c| f32::from(u8::from(r == c))));
            let projection = [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, -1.0],
                [0.0, 0.0, 1.0, 0.0],
            ];
            let camera = Camera {
                world_to_view: identity,
                view_to_world: identity,
                position: [0.0; 3],
                jitter: [0.0; 2],
                projection,
            };
            let trace = Matched {
                distance,
                owners,
                grid,
                camera,
                view: View {
                    frame: 71,
                    depth_serial: 3,
                    render,
                },
                clock: buffer(&test_setup.device).unwrap(),
                stamp: buffer(&test_setup.device).unwrap(),
            };
            Self {
                trace,
                depth,
                normals,
                output,
                feedback: MismatchRing::new(&test_setup.device).unwrap(),
            }
        }

        fn mark(&self, test_setup: &Fixture, stale: Option<u32>) {
            let list = list2(&test_setup.list).unwrap();
            present_on(&list, &self.trace.clock, self.trace.view.frame);
            mark_on(
                &list,
                &self.trace.stamp,
                &self.trace.clock,
                [0.0; 2],
                self.trace.view.frame,
                stale,
            );
        }

        fn dispatch(&self, test_setup: &mut Fixture, pass: &ComputePass, jitter: [f32; 2]) {
            let slot = self.feedback.acquire().unwrap();
            self.dispatch_with_slot(test_setup, pass, jitter, &slot);
        }

        fn dispatch_with_slot(
            &self,
            test_setup: &mut Fixture,
            pass: &ComputePass,
            jitter: [f32; 2],
            slot: &MismatchSlot<'_>,
        ) {
            let render = self.trace.view.render;
            let (reads, [output], data_words) = bindings(
                &self.trace,
                &self.depth,
                &self.normals,
                &self.output,
                render,
                jitter,
            )
            .unwrap();
            test_setup.dispatch(
                pass,
                &reads,
                &[output, slot.view()],
                &data_words,
                groups(render, 8),
                OutputState::Read,
            );
        }
    }
}
