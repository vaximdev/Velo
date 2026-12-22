use std::array;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::HostList;

use super::super::distance::depth_view;
use super::super::energy::{
    ComputePass, OutputState, Prepared, ReadView, WriteView, cached_pass, check_extent,
    check_texture, groups, texture_desc,
};
use super::super::hit::Camera;
use super::{Target, glass::REFLECTOR_FORMAT};

const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32_FLOAT;
const NORMALS: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const ROOT: &str =
    "RootConstants(num32BitConstants=40, b0), DescriptorTable(SRV(t0, numDescriptors=5), UAV(u0))";
static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
static MOTION: Target = Target::new();

type Matrix = [[f32; 4]; 4];

#[derive(Clone, Copy, Default)]
pub(crate) enum HitBinding {
    #[default]
    Keep,
    Null,
}

pub(crate) struct Inputs<'a> {
    pub scene_depth: &'a ID3D12Resource,
    pub reflector: Option<&'a ID3D12Resource>,
    pub primary_motion: &'a ID3D12Resource,
    pub hit_distance: &'a ID3D12Resource,
    pub normals: &'a ID3D12Resource,
}

pub(crate) struct Params<'a> {
    pub current: &'a Camera,
    pub previous: &'a Camera,
    pub motion_scale_uv: [f32; 2],
    pub hit_binding: HitBinding,
}

pub(crate) struct Bindings<'a> {
    pub motion: ID3D12Resource,
    pub hit_distance: Option<&'a ID3D12Resource>,
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    pass().map(|_| ())
}

fn pass() -> Result<&'static ComputePass, &'static str> {
    cached_pass(&PASS, ROOT, "", SOURCE)
}

pub(super) fn clear() {
    MOTION.clear();
}

/// Records camera reprojection and selects which hit guide the RR evaluation binds alongside it.
pub(crate) fn record<'a>(
    host_list: &HostList,
    inputs: Inputs<'a>,
    render: [u32; 2],
    params: Params<'_>,
) -> Result<Bindings<'a>, &'static str> {
    let hit_distance =
        matches!(params.hit_binding, HitBinding::Keep).then_some(inputs.hit_distance);
    let (reads, data_words) = bindings(inputs, render, params)?;
    let motion = output(render)?;
    plan_bindings(reads, data_words, render, &motion)?.record(host_list);
    Ok(Bindings {
        motion,
        hit_distance,
    })
}

pub(crate) fn output(render: [u32; 2]) -> Result<ID3D12Resource, &'static str> {
    MOTION.acquire(render, FORMAT)
}

pub(crate) fn plan_into<'a>(
    inputs: Inputs<'a>,
    render: [u32; 2],
    parameters: Params<'_>,
    motion: &'a ID3D12Resource,
) -> Result<Prepared<'a, 5, 1, 40>, &'static str> {
    let (reads, data_words) = bindings(inputs, render, parameters)?;
    plan_bindings(reads, data_words, render, motion)
}

fn bindings<'a>(
    inputs: Inputs<'a>,
    render: [u32; 2],
    parameters: Params<'_>,
) -> Result<([ReadView<'a>; 5], [u32; 40]), &'static str> {
    check_extent(render)?;
    let scene_depth = depth_view(inputs.scene_depth, render)?;
    let reflector = if let Some(reflector) = inputs.reflector {
        check_texture(reflector, render, REFLECTOR_FORMAT)?;
        ReadView::texture(reflector, REFLECTOR_FORMAT)
    } else {
        depth_view(inputs.scene_depth, render)?
    };
    let primary_format = texture_desc(inputs.primary_motion, render)?.Format;
    if !matches!(
        primary_format,
        DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R32G32_FLOAT
    ) {
        return Err("raw reflection primary motion format is invalid");
    }
    check_texture(inputs.hit_distance, render, DXGI_FORMAT_R16_FLOAT)?;
    check_texture(inputs.normals, render, NORMALS)?;
    let data_words = constants(
        render,
        parameters.current,
        parameters.previous,
        parameters.motion_scale_uv,
    )?;
    let reads = [
        reflector,
        ReadView::texture(inputs.primary_motion, primary_format),
        ReadView::texture(inputs.hit_distance, DXGI_FORMAT_R16_FLOAT),
        ReadView::texture(inputs.normals, NORMALS),
        scene_depth,
    ];
    Ok((reads, data_words))
}

fn plan_bindings<'a>(
    reads: [ReadView<'a>; 5],
    data_words: [u32; 40],
    render: [u32; 2],
    motion: &'a ID3D12Resource,
) -> Result<Prepared<'a, 5, 1, 40>, &'static str> {
    let writes = [WriteView::texture(motion, render, FORMAT)?];
    pass()?.plan(
        reads,
        writes,
        data_words,
        groups(render, 8),
        OutputState::Read,
    )
}

fn constants(
    render: [u32; 2],
    current: &Camera,
    previous: &Camera,
    motion_scale_uv: [f32; 2],
) -> Result<[u32; 40], &'static str> {
    let clip_to_previous =
        reprojection(current, previous).ok_or("raw reflection camera reprojection is invalid")?;
    let factor = [current.projection[0][0], current.projection[1][1]];
    let bias = current.projection[2][2];
    let depth_scale = current.projection[3][2];
    if !motion_scale_uv.iter().all(|this_motion_scale_uv| {
        this_motion_scale_uv.is_finite() && *this_motion_scale_uv != 0.0
    }) || !factor
        .iter()
        .all(|this_scale| this_scale.is_finite() && *this_scale > 0.0)
        || !current
            .jitter
            .iter()
            .all(|this_jitter| this_jitter.is_finite())
        || !bias.is_finite()
        || !depth_scale.is_finite()
        || depth_scale <= 0.0
    {
        return Err("raw reflection motion camera scale or jitter is invalid");
    }
    let mut data_words = [0; 40];
    data_words[..2].copy_from_slice(&render);
    data_words[2..4].copy_from_slice(&motion_scale_uv.map(f32::to_bits));
    data_words[4..6].copy_from_slice(&current.jitter.map(f32::to_bits));
    data_words[6..12]
        .copy_from_slice(&[bias, depth_scale, factor[0], factor[1], 0.45, 0.65].map(f32::to_bits));
    for (output, value) in data_words[12..28]
        .iter_mut()
        .zip(clip_to_previous.iter().flatten())
    {
        *output = value.to_bits();
    }
    for (output, value) in data_words[28..40]
        .iter_mut()
        .zip(current.world_to_view[..3].iter().flatten())
    {
        *output = value.to_bits();
    }
    Ok(data_words)
}

fn reprojection(current: &Camera, previous: &Camera) -> Option<Matrix> {
    let multiply = |matrix: &Matrix, this_matrix: &Matrix| -> Matrix {
        array::from_fn(|r| {
            array::from_fn(|c| {
                (0..4)
                    .map(|index| matrix[r][index] * this_matrix[index][c])
                    .sum()
            })
        })
    };
    let mut relative = multiply(&current.view_to_world, &previous.world_to_view);
    let eye_delta: [f32; 3] = array::from_fn(|i| previous.position[i] - current.position[i]);
    for (axis, output) in relative[3][..3].iter_mut().enumerate() {
        *output = (0..3)
            .map(|index| eye_delta[index] * previous.world_to_view[index][axis])
            .sum();
    }
    let inverse = invert(current.projection)?;
    let clip = multiply(&multiply(&inverse, &relative), &previous.projection);
    clip.iter()
        .flatten()
        .all(|item| item.is_finite())
        .then_some(clip)
}

fn invert(matrix: Matrix) -> Option<Matrix> {
    let mut table_rows: [[f64; 8]; 4] = array::from_fn(|r| {
        array::from_fn(|c| {
            if c < 4 {
                f64::from(matrix[r][c])
            } else {
                f64::from(u8::from(c - 4 == r))
            }
        })
    });
    for column in 0..4 {
        let pivot = (column..4).max_by(|&first, &second| {
            table_rows[first][column]
                .abs()
                .total_cmp(&table_rows[second][column].abs())
        })?;
        table_rows.swap(column, pivot);
        let divisor = table_rows[column][column];
        if !divisor.is_finite() || divisor.abs() <= f64::EPSILON {
            return None;
        }
        for value in &mut table_rows[column] {
            *value /= divisor;
        }
        let pivot = table_rows[column];
        for (index, table_row) in table_rows.iter_mut().enumerate() {
            if index != column {
                let factor = table_row[column];
                for (value, pivot) in table_row.iter_mut().zip(pivot) {
                    *value -= factor * pivot;
                }
            }
        }
    }
    Some(array::from_fn(|r| {
        array::from_fn(|c| table_rows[r][c + 4] as f32)
    }))
}

const SOURCE: &str = r#"
#define finite(x) ((asuint(x) & 0x7f800000u) != 0x7f800000u)
cbuffer Constants : register(b0) {
    uint2 size;
    float2 motion_scale;
    float2 jitter;
    float depth_bias;
    float depth_scale;
    float2 projection_scale;
    float2 rough_range;
    row_major float4x4 clip_to_previous;
    row_major float3x4 world_to_view;

};
Texture2D<float> depth_in : register(t0);
Texture2D<float2> motion_in : register(t1);
Texture2D<float> hit_distance_in : register(t2);
Texture2D<float4> normal_in : register(t3);
Texture2D<float> scene_depth_in : register(t4);
RWTexture2D<float2> motion_out : register(u0);
static const float2 ndc_to_uv = float2(0.5, -0.5);

float2 virtual_motion(uint2 texel, float hardware_depth, float distance, float2 primary) {
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;

    float4 clip = float4(ndc, -depth_bias, 1.0);
    if (distance != 65504.0 && distance != asfloat(0x7f7fffff)) {
        if (!finite(distance) || distance <= 0.0 || distance >= 65504.0
                || !finite(hardware_depth) || hardware_depth < 0.0 || hardware_depth > 1.0) {
            return primary;
        }
        float primary_z = depth_scale / (hardware_depth + depth_bias);
        if (!finite(primary_z) || primary_z <= 0.0) {
            return primary;
        }
        float ray_length = length(float3(ndc / projection_scale, 1.0));
        float virtual_z = primary_z + distance / ray_length;
        clip = float4(ndc * virtual_z, depth_scale - depth_bias * virtual_z, virtual_z);
    }
    float4 previous = mul(clip, clip_to_previous);
    if (!all(finite(previous)) || previous.w <= 1e-6) {
        return primary;
    }
    float2 delta = previous.xy / previous.w - ndc;
    float2 motion = delta * ndc_to_uv / motion_scale;
    return all(finite(motion)) ? motion : primary;
}

groupshared uint tile_has_specular;
groupshared float sm_d[144];
groupshared float sm_z[144];
groupshared float3 sm_n[144];

float neighbourhood_distance(uint2 texel, uint2 local, float hardware_depth, float3 n, float distance) {
    float z = depth_scale / (hardware_depth + depth_bias);
    float nn = dot(n, n);
    if (!finite(z) || z <= 0.0 || nn < 0.5) {
        return distance;
    }
    float3 view_n = mul(n, (float3x3)world_to_view);
    float2 ndc = ((float2(texel) + 0.5) / size - 0.5) / ndc_to_uv + jitter;
    float3 view_ray = normalize(float3(ndc * z / projection_scale, -z));
    float n_dot_v = abs(dot(view_n, view_ray)) * rsqrt(max(dot(view_n, view_n), 1e-6));
    float depth_tol = (0.02 / max(n_dot_v, 0.15)) * z;
    float sum = 0.0;
    uint count = 0;
    uint far = 0;
    for (int dy = -2; dy <= 2; ++dy) {
        for (int dx = -2; dx <= 2; ++dx) {
            uint lx = uint(int(local.x) + dx);
            uint ly = uint(int(local.y) + dy);
            float d = sm_d[ly * 12u + lx];
            if (!(d > 0.05)) {
                continue;
            }
            float zq = sm_z[ly * 12u + lx];
            float3 nq = sm_n[ly * 12u + lx];
            if (!finite(zq) || abs(zq - z) > depth_tol || dot(n, nq) < 0.9 * sqrt(nn * dot(nq, nq))) {
                continue;
            }
            if (d >= 65504.0) {
                ++far;
            } else {
                sum += d;
                ++count;
            }
        }
    }
    if (far > count) {
        return 65504.0;
    }
    return count > 0 ? sum / count : distance;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 id : SV_DispatchThreadID) {
    uint flat = gtid.y * 8u + gtid.x;
    if (flat == 0u) {
        tile_has_specular = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    bool in_bounds = all(id.xy < size);
    float2 surface_mv = 0.0;
    float depth = 0.0;
    float4 normal = 0.0;
    float surface = 1.0;
    if (in_bounds) {
        float2 primary = motion_in.Load(int3(id.xy, 0));
        primary = all(finite(primary)) ? primary : 0.0;
        depth = depth_in.Load(int3(id.xy, 0));
        float scene_depth = scene_depth_in.Load(int3(id.xy, 0));
        bool is_glass = scene_depth != depth;

        surface_mv = is_glass ? virtual_motion(id.xy, depth, 1e-4, primary) : primary;
        normal = normal_in.Load(int3(id.xy, 0));

        surface = rough_range.y > rough_range.x
            ? saturate((normal.w - rough_range.x) / (rough_range.y - rough_range.x)) : (normal.w >= rough_range.x ? 1.0 : 0.0);
        if (surface < 1.0) {
            InterlockedOr(tile_has_specular, 1u);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (tile_has_specular == 0u) {
        if (in_bounds) {
            motion_out[id.xy] = surface_mv;
        }
        return;
    }

    int2 tile_base = int2(gid.xy) * 8 - 2;
    for (uint idx = flat; idx < 144u; idx += 64u) {
        uint ty = idx / 12u;
        uint tx = idx - ty * 12u;
        int2 at = tile_base + int2(tx, ty);
        if (at.x >= 0 && at.y >= 0 && at.x < int(size.x) && at.y < int(size.y)) {
            float d = hit_distance_in.Load(int3(at, 0));
            sm_d[ty * 12u + tx] = d;
            if (d > 0.05) {
                sm_z[ty * 12u + tx] = depth_scale / (depth_in.Load(int3(at, 0)) + depth_bias);
                sm_n[ty * 12u + tx] = normal_in.Load(int3(at, 0)).xyz;
            } else {
                sm_z[ty * 12u + tx] = 0.0;
                sm_n[ty * 12u + tx] = 0.0;
            }
        } else {
            sm_d[ty * 12u + tx] = 0.0;
            sm_z[ty * 12u + tx] = 0.0;
            sm_n[ty * 12u + tx] = 0.0;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (!in_bounds) {
        return;
    }
    if (!(surface < 1.0)) {
        motion_out[id.xy] = surface_mv;
        return;
    }
    float distance = sm_d[(gtid.y + 2u) * 12u + (gtid.x + 2u)];
    distance = neighbourhood_distance(id.xy, gtid.xy + uint2(2, 2), depth, normal.xyz, distance);
    motion_out[id.xy] = lerp(virtual_motion(id.xy, depth, distance, surface_mv), surface_mv, surface);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrraw::energy::{
        GUIDES_READ,
        tests::{Fixture, READ, bytes_u16, bytes_u32},
    };
    use crate::rrraw::guides::tests::camera;

    #[test]
    fn rrraw_camera_motion_reprojects_reflector_and_keeps_rough_primary_motion() {
        let mut test_setup = Fixture::new();
        let pass = test_setup.pass(ROOT, "", SOURCE);
        let size = [3, 1];
        let depth = test_setup.texture(
            size,
            DXGI_FORMAT_R32_FLOAT,
            4,
            &bytes_u32([0.5f32.to_bits(); 3]),
            READ,
            false,
        );
        let primary = test_setup.texture(
            size,
            DXGI_FORMAT_R32G32_FLOAT,
            8,
            &bytes_u32([0.25f32, -0.125].map(f32::to_bits).repeat(3)),
            READ,
            false,
        );
        let hit = test_setup.texture(
            size,
            DXGI_FORMAT_R16_FLOAT,
            2,
            &bytes_u16([0x4000, 0, 0x4000]),
            READ,
            false,
        );
        let normals = test_setup.texture(
            size,
            NORMALS,
            8,
            &bytes_u16([0, 0, 0x3c00, 0, 0, 0, 0x3c00, 0, 0, 0, 0x3c00, 0x3c00]),
            READ,
            false,
        );
        let output = test_setup.texture(size, FORMAT, 8, &bytes_u32([0; 6]), GUIDES_READ, true);
        let reads = [
            depth_view(&depth, size).unwrap(),
            ReadView::texture(&primary, FORMAT),
            ReadView::texture(&hit, DXGI_FORMAT_R16_FLOAT),
            ReadView::texture(&normals, NORMALS),
            depth_view(&depth, size).unwrap(),
        ];
        let writes = [WriteView::texture(&output, size, FORMAT).unwrap()];
        let current = camera();
        let mut previous = current;
        previous.position[0] = 1.0;
        let static_words = constants(size, &current, &current, [1.0; 2]).unwrap();
        let moved_words = constants(size, &current, &previous, [1.0; 2]).unwrap();
        assert!(constants(size, &current, &previous, [0.0, 1.0]).is_err());
        test_setup.dispatch(
            &pass,
            &reads,
            &writes,
            &static_words,
            [1, 1],
            OutputState::Read,
        );
        let still = test_setup.read(&output, 8, GUIDES_READ);
        test_setup.dispatch(
            &pass,
            &reads,
            &writes,
            &moved_words,
            [1, 1],
            OutputState::Read,
        );
        let moved = test_setup.read(&output, 8, GUIDES_READ);
        test_setup.run();
        let still = still
            .u32_words()
            .into_iter()
            .map(f32::from_bits)
            .collect::<Vec<_>>();
        let moved = moved
            .u32_words()
            .into_iter()
            .map(f32::from_bits)
            .collect::<Vec<_>>();
        assert!(still[..4].iter().all(|item| item.abs() < 0.001));
        assert!((moved[2] - 0.125).abs() < 0.001 && moved[3].abs() < 0.001);
        assert_eq!(moved[4..], [0.25, -0.125]);
        assert_eq!(still[4..], moved[4..]);
    }
}
