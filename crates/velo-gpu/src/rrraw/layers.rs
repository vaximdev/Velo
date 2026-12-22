use super::energy;
use super::energy::Params;
use super::energy::Plan;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{D3D12_SHADER_RESOURCE_VIEW_DESC, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::*;

use super::energy::{
    ComputePass, OutputState, PACKING, PackedTarget, Prepared, ReadView, WriteView, cached_pass,
    check_extent, check_texture, groups, packed_outputs, tint_flags, title_view,
};

#[derive(Clone, Copy)]
pub(crate) enum Layer {
    Water,
    Alpha,
}

pub(crate) struct Inputs<'a> {
    pub samples: &'a ID3D12Resource,
    pub sample_format: DXGI_FORMAT,
    pub sample_srv: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
    pub owners: &'a ID3D12Resource,
    pub owner_srv: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
}

const ROOT: &str = "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0, numDescriptors=2), UAV(u0, numDescriptors=2))";
static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();

fn pass() -> Result<&'static ComputePass, &'static str> {
    cached_pass(&PASS, ROOT, PACKING, SOURCE)
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    pass().map(|_| ())
}

/// Inputs must be compute-readable and both output bindings must be in unordered-access state.
pub(crate) fn plan<'a>(
    layer: Layer,
    inputs: Inputs<'a>,
    targets: [PackedTarget<'a>; 2],
    extent: [u32; 2],
    keep_mask: u16,
    tint: f32,
) -> Result<Prepared<'a, 2, 2, 4>, &'static str> {
    let (reads, writes, data_words) = bindings(layer, inputs, targets, extent, keep_mask, tint)?;
    pass()?.plan(
        reads,
        writes,
        data_words,
        groups(extent, 8),
        OutputState::Uav,
    )
}

pub(crate) struct ColorPass<'a> {
    pub inputs: Inputs<'a>,
    pub targets: [PackedTarget<'a>; 2],
    pub extent: [u32; 2],
}

pub(crate) struct ColorPlan<'a> {
    pub opaque: Plan<'a>,
    pub water: Option<Prepared<'a, 2, 2, 4>>,
    pub alpha: Option<Prepared<'a, 2, 2, 4>>,
}

/// Reserves the available color passes together, so they can record at their respective resolve sites.
pub(crate) fn plan_color<'a>(
    opaque_inputs: super::energy::Inputs<'a>,
    opaque_targets: [PackedTarget<'a>; 2],
    opaque_extent: [u32; 2],
    parameters: Params<'a>,
    count_words: Option<u64>,
    water: Option<ColorPass<'a>>,
    alpha: Option<ColorPass<'a>>,
) -> Result<ColorPlan<'a>, &'static str> {
    let keep_mask = parameters.keep_mask;
    let tint = parameters.tint;
    let opaque = energy::plan(
        opaque_inputs,
        opaque_targets,
        opaque_extent,
        parameters,
        count_words,
    )?;
    let layer = |category, pass: ColorPass<'a>| {
        plan(
            category,
            pass.inputs,
            pass.targets,
            pass.extent,
            keep_mask,
            tint,
        )
    };
    let water = water.map(|pass| layer(Layer::Water, pass)).transpose()?;
    let alpha = alpha.map(|pass| layer(Layer::Alpha, pass)).transpose()?;
    Ok(ColorPlan {
        opaque,
        water,
        alpha,
    })
}

fn bindings<'a>(
    layer: Layer,
    inputs: Inputs<'a>,
    targets: [PackedTarget<'a>; 2],
    extent: [u32; 2],
    keep_mask: u16,
    tint: f32,
) -> Result<([ReadView<'a>; 2], [WriteView<'a>; 2], [u32; 4]), &'static str> {
    let tint = tint_flags(tint, 1)?;
    check_extent(extent)?;
    if !matches!(
        inputs.sample_format,
        DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
    ) {
        return Err("raw reflection layer sample format is invalid");
    }
    if inputs.sample_srv.is_none() {
        check_texture(inputs.samples, extent, inputs.sample_format)?;
    }
    let sample_srv = inputs.sample_srv.map(|mut resource_view| {
        resource_view.Format = inputs.sample_format;
        resource_view
    });
    check_texture(inputs.owners, extent, DXGI_FORMAT_R32_UINT)?;
    let owner_srv = inputs.owner_srv.map(|mut resource_view| {
        resource_view.Format = DXGI_FORMAT_R32_UINT;
        resource_view
    });
    let shift = match layer {
        Layer::Water => 8,
        Layer::Alpha => 4,
    };
    let flag_bits = u32::from(matches!(layer, Layer::Water))
        | tint
        | (u32::from(targets[0].resource != targets[1].resource) << 2);
    let reads = [
        title_view(inputs.samples, extent, sample_srv)?,
        if owner_srv.is_some() {
            title_view(inputs.owners, extent, owner_srv)?
        } else {
            ReadView::texture(inputs.owners, DXGI_FORMAT_R32_UINT)
        },
    ];
    let writes = packed_outputs(targets, extent)?;
    Ok((
        reads,
        writes,
        [
            extent[0],
            extent[1],
            u32::from((keep_mask >> shift) & 7),
            flag_bits,
        ],
    ))
}

const SOURCE: &str = r#"
cbuffer Set : register(b0) {
    uint2 extent;
    uint count;
    uint flags;
};
Texture2D<float4> samples : register(t0);
Texture2D<uint> owners : register(t1);
RWTexture2D<uint> lit : register(u0);
RWTexture2D<uint> second_lit : register(u1);

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= extent)) return;

    uint word = owners[id.xy];
    bool filled = (word & (1u << 29u)) != 0u;
    if (word == 0xffffffffu || (filled && count == 0u && (flags & 1u) != 0u)) return;

    float3 color = samples[id.xy].rgb;
    if (!all(color > -65000.0 && color < 48.0)) color = 0.0;
    float scale = 1.0;
    if ((word & (1u << 31u)) != 0u) {
        uint tag = (word >> 24u) & 3u;
        if (filled && count != 0u && count != 4u) {
            scale = 0.0;
        } else if (count == 7u) {
            scale = 4.0 / float(tag + 1u);
        } else if (count >= 5u) {
            scale = exp2(float(4u - tag));
        } else if (count != 0u) {
            scale = 4.0 / float(count);
        }
    }
    color *= scale;
    float peak = max(color.r, max(color.g, color.b));
    if (scale > 1.0 && peak > 24.0) color *= 24.0 / peak;
    color.r = (flags & 2u) != 0u ? color.r * tint_scale(flags) : color.r;

    uint packed = pack_title_rgb9e5(color);
    lit[id.xy] = packed;
    if ((flags & 4u) != 0u) second_lit[id.xy] = packed;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rrraw::energy::tests::{Fixture, READ, bytes_u32, packed, r11g11b10_power};
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_UNORDERED_ACCESS as UAV;

    #[test]
    fn rrraw_layers_own_sample_masks_bounds_and_second_output() {
        let allocation = [5, 1];
        let extent = [4, 1];
        let sentinel = 0xdeadbeef;
        let mut test_setup = Fixture::new();
        let pass = test_setup.pass(ROOT, PACKING, SOURCE);
        let unguarded = test_setup.pass(
            ROOT,
            PACKING,
            &SOURCE.replace("    if (any(id.xy >= extent)) return;", ""),
        );
        let color = test_setup.texture(
            allocation,
            DXGI_FORMAT_R11G11B10_FLOAT,
            4,
            &bytes_u32([r11g11b10_power(0); 5]),
            READ,
            false,
        );
        let holder = test_setup.texture(
            allocation,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([u32::MAX, 0x80000000, 0xa0000000, 0x40000000, 0x80000000]),
            READ,
            false,
        );
        let make_outputs = |test_setup: &mut Fixture| {
            std::array::from_fn(|_| {
                test_setup.texture(
                    allocation,
                    DXGI_FORMAT_R32_UINT,
                    4,
                    &bytes_u32([sentinel; 5]),
                    UAV,
                    true,
                )
            })
        };
        let dispatch = |test_setup: &mut Fixture,
                        pass: &ComputePass,
                        layer,
                        targets: &[ID3D12Resource; 2],
                        bit_mask| {
            let input = Inputs {
                samples: &color,
                sample_format: DXGI_FORMAT_R11G11B10_FLOAT,
                sample_srv: None,
                owners: &holder,
                owner_srv: None,
            };
            let (reads, writes, data_words) = bindings(
                layer,
                input,
                targets.each_ref().map(packed),
                extent,
                bit_mask,
                1.0,
            )
            .unwrap();
            test_setup.dispatch(
                pass,
                &reads,
                &writes,
                &data_words,
                groups(extent, 8),
                OutputState::Uav,
            );
        };
        let water = make_outputs(&mut test_setup);
        dispatch(&mut test_setup, &pass, Layer::Water, &water, 0x010);
        let alpha = make_outputs(&mut test_setup);
        dispatch(&mut test_setup, &pass, Layer::Alpha, &alpha, 0x010);
        let control = make_outputs(&mut test_setup);
        dispatch(&mut test_setup, &unguarded, Layer::Alpha, &control, 0x010);
        let read = |targets: &[ID3D12Resource; 2]| {
            targets
                .each_ref()
                .map(|output| test_setup.read(output, 4, UAV))
        };
        let (water, alpha, control) = (read(&water), read(&alpha), read(&control));
        test_setup.run();
        let owned = 0x84020100;
        let four_times_own = 0x94020100;
        for (water, alpha, control) in water
            .into_iter()
            .zip(alpha)
            .zip(control)
            .map(|((w, a), c)| (w, a, c))
        {
            assert_eq!(
                water.u32_words(),
                [sentinel, owned, sentinel, owned, sentinel]
            );
            assert_eq!(
                alpha.u32_words(),
                [sentinel, four_times_own, 0, owned, sentinel]
            );
            assert_eq!(control.u32_words()[4], four_times_own);
        }
    }

    #[test]
    fn rrraw_layers_tint_red_at_the_requested_scale() {
        let size = [1, 1];
        let mut test_setup = Fixture::new();
        let pass = test_setup.pass(ROOT, PACKING, SOURCE);
        let legacy_source = SOURCE.replace("color.r * tint_scale(flags)", "color.r * 1.3");
        assert_ne!(SOURCE, legacy_source);
        let legacy = test_setup.pass(ROOT, PACKING, &legacy_source);
        let samples = test_setup.texture(
            size,
            DXGI_FORMAT_R11G11B10_FLOAT,
            4,
            &bytes_u32([r11g11b10_power(0)]),
            READ,
            false,
        );
        let owners = test_setup.texture(
            size,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0x80000000]),
            READ,
            false,
        );
        let targets = std::array::from_fn(|_| {
            test_setup.texture(
                size,
                DXGI_FORMAT_R32_UINT,
                4,
                &bytes_u32([u32::MAX]),
                UAV,
                true,
            )
        });
        let inputs = || Inputs {
            samples: &samples,
            sample_format: DXGI_FORMAT_R11G11B10_FLOAT,
            sample_srv: None,
            owners: &owners,
            owner_srv: None,
        };
        assert_eq!(
            plan(
                Layer::Alpha,
                inputs(),
                targets.each_ref().map(packed),
                size,
                0x444,
                2.0
            )
            .err(),
            Some("raw reflection tint must be finite and in 1.0..=1.3"),
        );
        let mut results = Vec::new();
        for layer in [Layer::Water, Layer::Alpha] {
            for (pass, factor, expected) in [
                (&pass, 1.0, 0x84020100),
                (&pass, 1.125, 0x84020120),
                (&pass, 1.3, 0x8402014d),
                (&legacy, 1.0, 0x84020100),
                (&legacy, 1.125, 0x8402014d),
            ] {
                let (reads, writes, data_words) = bindings(
                    layer,
                    inputs(),
                    targets.each_ref().map(packed),
                    size,
                    0x444,
                    factor,
                )
                .unwrap();
                test_setup.dispatch(pass, &reads, &writes, &data_words, [1, 1], OutputState::Uav);
                results.push((
                    targets
                        .each_ref()
                        .map(|output| test_setup.read(output, 4, UAV)),
                    expected,
                ));
            }
        }
        test_setup.run();
        for (reads, expected) in results {
            assert!(reads.iter().all(|read| read.u32_words() == [expected]));
        }
    }
}
