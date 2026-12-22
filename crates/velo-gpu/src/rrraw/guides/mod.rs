use super::distance;
use super::energy::Prepared;
use crate::host;
use crate::host::HostList;
use crate::hostmem;
use crate::hostmem::Pool;
use crate::residency;
use crate::residency::Priority;
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::energy::{GUIDES_READ, ReadView, WriteView, check_extent, check_texture};
use super::hit::Camera;

pub(crate) mod glass;
pub(crate) mod specular_motion;
pub(crate) mod surfaces;
pub(crate) mod water;

#[derive(Clone, Copy)]
pub(crate) struct Targets<'a> {
    pub specular: &'a ID3D12Resource,
    pub normals: &'a ID3D12Resource,
    pub hit: &'a ID3D12Resource,
}

impl<'a> Targets<'a> {
    fn views(self, render: [u32; 2]) -> Result<[WriteView<'a>; 3], &'static str> {
        Ok([
            WriteView::texture(self.specular, render, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
            WriteView::texture(self.normals, render, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
            WriteView::texture(self.hit, render, DXGI_FORMAT_R16_FLOAT)?,
        ])
    }
}

pub(crate) struct Chain<'a> {
    pub trace: &'a super::hit::Matched,
    pub depth: &'a ID3D12Resource,
    pub targets: Targets<'a>,
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub serial: u16,
    pub water: Option<water::Inputs<'a>>,
    pub glass: Option<glass::Inputs<'a>>,
    pub motion: Option<ChainMotion<'a>>,
}

pub(crate) struct ChainMotion<'a> {
    pub primary_motion: &'a ID3D12Resource,
    pub previous: &'a Camera,
    pub motion_scale_uv: [f32; 2],
    pub hit_binding: specular_motion::HitBinding,
}

pub(crate) struct ChainOutput<'a> {
    pub reflector: Option<ID3D12Resource>,
    pub motion: Option<specular_motion::Bindings<'a>>,
}

/// Validates and reserves the complete guide stack before recording its first command.
pub(crate) fn record_chain<'a>(
    host_list: &HostList,
    chain: Chain<'a>,
) -> Result<ChainOutput<'a>, &'static str> {
    let Chain {
        trace,
        depth,
        targets,
        render,
        jitter,
        serial,
        water,
        glass,
        motion,
    } = chain;
    let camera = &trace.camera;
    if water.as_ref().is_some_and(|w| w.scene_depth != depth)
        || glass
            .as_ref()
            .is_some_and(|this_glass| this_glass.scene_depth != depth)
    {
        return Err("raw reflection guide layers do not share the scene depth");
    }
    let distance = distance::plan(
        trace,
        depth,
        targets.normals,
        targets.hit,
        render,
        jitter,
        serial,
    )?;
    let water = water
        .map(|water| water::plan(water, targets, render, camera))
        .transpose()?;
    let reflector = glass.as_ref().map(|_| glass::output(render)).transpose()?;
    let glass = glass
        .zip(reflector.as_ref())
        .map(|(glass, output)| glass::plan_into(glass, targets, render, camera, output))
        .transpose()?;
    let motion_out = motion
        .as_ref()
        .map(|_| specular_motion::output(render))
        .transpose()?;
    let hit_distance = motion.as_ref().and_then(|params| {
        matches!(params.hit_binding, specular_motion::HitBinding::Keep).then_some(targets.hit)
    });
    let motion = motion
        .zip(motion_out.as_ref())
        .map(|(motion, output)| {
            let inputs = specular_motion::Inputs {
                scene_depth: depth,
                reflector: reflector.as_ref(),
                primary_motion: motion.primary_motion,
                hit_distance: targets.hit,
                normals: targets.normals,
            };
            let parameters = specular_motion::Params {
                current: camera,
                previous: motion.previous,
                motion_scale_uv: motion.motion_scale_uv,
                hit_binding: motion.hit_binding,
            };
            specular_motion::plan_into(inputs, render, parameters, output)
        })
        .transpose()?;

    distance.record(host_list);
    record_layers(host_list, water, glass);
    if let Some(motion) = motion {
        motion.record(host_list);
    }
    let motion = motion_out.map(|motion| specular_motion::Bindings {
        motion,
        hit_distance,
    });
    Ok(ChainOutput { reflector, motion })
}

fn record_layers(
    host_list: &HostList,
    water: Option<Prepared<'_, 6, 3, 18>>,
    glass: Option<glass::Plan<'_>>,
) {
    if let Some(water) = water {
        water.record(host_list);
    }
    if let Some(glass) = glass {
        glass.record(host_list);
    }
}

pub(crate) fn clear() {
    glass::clear();
    specular_motion::clear();
}

fn view_words(camera: &Camera) -> [u32; 12] {
    let [right, up, back, _] = camera.view_to_world;
    [
        right[0],
        right[1],
        right[2],
        camera.projection[0][0],
        up[0],
        up[1],
        up[2],
        camera.projection[1][1],
        back[0],
        back[1],
        back[2],
        camera.projection[3][2],
    ]
    .map(f32::to_bits)
}

fn ray_views<'a>(
    hits: &'a ID3D12Resource,
    owners: Option<&'a ID3D12Resource>,
    render: [u32; 2],
    grid: [u32; 2],
) -> Result<[ReadView<'a>; 2], &'static str> {
    if grid != render && grid != render.map(|this_render| this_render.div_ceil(2)) {
        return Err("raw reflection guide ray grid is neither full nor half size");
    }
    check_texture(hits, grid, DXGI_FORMAT_R16G16_FLOAT)?;
    if let Some(owners) = owners {
        check_texture(owners, grid, DXGI_FORMAT_R32_UINT)?;
    }
    Ok([
        ReadView::texture(hits, DXGI_FORMAT_R16G16_FLOAT),
        ReadView::optional_texture(owners, DXGI_FORMAT_R32_UINT),
    ])
}

struct Target(Mutex<Option<([u32; 2], ID3D12Resource)>>);

impl Target {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }

    fn acquire(
        &self,
        render: [u32; 2],
        format: DXGI_FORMAT,
    ) -> Result<ID3D12Resource, &'static str> {
        check_extent(render)?;
        let mut target = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((size, resource)) = &*target
            && *size == render
        {
            return Ok(resource.clone());
        }
        let host = host::host().ok_or("raw reflection guide target has no device")?;
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(render[0]),
            Height: render[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut resource = None;
        unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                GUIDES_READ,
                None,
                &mut resource,
            )
        }
        .map_err(|_| "raw reflection guide target creation failed")?;
        let resource =
            resource.ok_or("raw reflection guide target creation returned no resource")?;
        hostmem::committed(Pool::Sharpen, &heap, &resource);
        residency::set_resource(&host.device, &resource, Priority::Critical);
        *target = Some((render, resource.clone()));
        Ok(resource)
    }
}

const SURFACE: &str = r#"
float3 env_brdf(float3 f0, float alpha, float ndotv) {
    ndotv = abs(ndotv);
    float4 x = float4(1.0, ndotv, ndotv * ndotv, ndotv * ndotv * ndotv);
    float4 y = float4(1.0, alpha, alpha * alpha, alpha * alpha * alpha);
    float2x2 m1 = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 m2 = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 m3 = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 m4 = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(m1, x.xy), y.xy) * rcp(dot(mul(m2, x.xyw), y.xyw));
    float scale = dot(mul(m3, x.xy), y.xy) * rcp(dot(mul(m4, x.xzw), y.xyw));
    bias *= saturate(f0.g * 50.0);
    return mad(f0, max(0.0, scale), max(0.0, bias));
}

float3 unpack_normal(uint word, bool x_high) {
    uint low = word & 0xfffu;
    uint high = (word >> 12u) & 0xfffu;
    float2 enc = float2(x_high ? uint2(high, low) : uint2(low, high)) / 2047.5 - 1.0;
    float3 n = float3(enc, 1.0 - abs(enc.x) - abs(enc.y));
    float fold = saturate(-n.z);
    n.x -= n.x >= 0.0 ? fold : -fold;
    n.y -= n.y >= 0.0 ? fold : -fold;
    return normalize(n);
}

float guide_distance(float distance) {
    return !isfinite(distance) ? 0.0 : (distance < 0.0 ? 65504.0 : distance);
}

static const int2 neighbors[24] = {
    int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1),
    int2(-1, -1), int2(1, -1), int2(-1, 1), int2(1, 1),
    int2(-2, 0), int2(2, 0), int2(0, -2), int2(0, 2),
    int2(-2, -1), int2(-2, 1), int2(2, -1), int2(2, 1),
    int2(-1, -2), int2(1, -2), int2(-1, 2), int2(1, 2),
    int2(-2, -2), int2(2, -2), int2(-2, 2), int2(2, 2)
};
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host;
    use std::array;
    use std::mem;

    pub(super) fn camera() -> Camera {
        let identity = array::from_fn(|r| array::from_fn(|c| f32::from(u8::from(r == c))));
        Camera {
            world_to_view: identity,
            view_to_world: identity,
            position: [0.0; 3],
            projection: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 0.0, -1.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            jitter: [0.0; 2],
        }
    }

    #[test]
    fn rrraw_record_chain_refuses_each_late_plan_before_recording() {
        use super::super::{
            energy::{
                Constants,
                tests::{Fixture, READ},
            },
            hit::{Matched, View, buffer},
        };

        let host = host::host().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let list = host.new_list().unwrap();
        let render = [1, 1];
        let mut tex = |format, bpp, writable| {
            let current_state = if writable { GUIDES_READ } else { READ };
            on_device_result.texture(render, format, bpp, &[0; 8][..bpp], current_state, writable)
        };
        let distance = tex(DXGI_FORMAT_R16G16_FLOAT, 4, false);
        let owners = tex(DXGI_FORMAT_R32_UINT, 4, false);
        let depth = tex(DXGI_FORMAT_R32_FLOAT, 4, false);
        let specular = tex(DXGI_FORMAT_R16G16B16A16_FLOAT, 8, true);
        let normals = tex(DXGI_FORMAT_R16G16B16A16_FLOAT, 8, true);
        let albedo = tex(DXGI_FORMAT_R16G16B16A16_FLOAT, 8, true);
        let hit = tex(DXGI_FORMAT_R16_FLOAT, 2, true);
        let surface = tex(DXGI_FORMAT_R8G8B8A8_UNORM, 4, false);
        let layer = tex(DXGI_FORMAT_R32G32_UINT, 8, false);
        let primary_motion = tex(DXGI_FORMAT_R16G16_FLOAT, 4, false);
        let trace = Matched {
            distance,
            owners,
            grid: render,
            camera: camera(),
            view: View {
                frame: 71,
                depth_serial: 3,
                render,
            },
            stamp: buffer(&on_device_result.device).unwrap(),
            clock: buffer(&on_device_result.device).unwrap(),
        };
        let targets = Targets {
            specular: &specular,
            normals: &normals,
            hit: &hit,
        };
        for rejected in ["water", "glass", "motion"] {
            let water = water::Inputs {
                surface: &surface,
                surface_depth: &depth,
                scene_depth: &depth,
                distance: &trace.distance,
                owners: None,
                grid: if rejected == "water" { [2, 2] } else { render },
                roughness_bias: Constants::Cpu(0.0),
            };
            let glass = glass::Inputs {
                layer: if rejected == "glass" { &depth } else { &layer },
                scene_depth: &depth,
                distance: &trace.distance,
                owners: None,
                grid: render,
                diffuse_albedo: &albedo,
            };
            let motion = ChainMotion {
                primary_motion: &primary_motion,
                previous: &trace.camera,
                motion_scale_uv: if rejected == "motion" {
                    [0.0, 1.0]
                } else {
                    [1.0; 2]
                },
                hit_binding: specular_motion::HitBinding::Keep,
            };
            let outcome = record_chain(
                &list,
                Chain {
                    trace: &trace,
                    depth: &depth,
                    targets,
                    render,
                    jitter: [0.0; 2],
                    serial: 30,
                    water: Some(water),
                    glass: Some(glass),
                    motion: Some(motion),
                },
            );
            let expected = match rejected {
                "water" => "raw reflection guide ray grid is neither full nor half size",
                "glass" => "raw reflection glass layer format is invalid",
                _ => "raw reflection motion camera scale or jitter is invalid",
            };
            assert_eq!(outcome.err(), Some(expected));
            assert!(list.untouched(), "{rejected} preflight recorded GPU work");
        }
        list.close();
    }

    fn chain_guides(with_water: bool, with_glass: bool) -> [Vec<u16>; 3] {
        use super::super::energy::{
            Constants,
            tests::{Fixture, READ, bytes_u16, bytes_u32},
        };

        let host = host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let render = [4, 1];
        let rays = |test_setup: &mut Fixture, distance: u16| {
            let data_words = bytes_u16([distance, 0].repeat(4));
            test_setup.texture(
                render,
                DXGI_FORMAT_R16G16_FLOAT,
                4,
                &data_words,
                READ,
                false,
            )
        };
        let depths = |test_setup: &mut Fixture, depth: f32| {
            let data_words = bytes_u32([depth.to_bits(); 4]);
            test_setup.texture(render, DXGI_FORMAT_R32_FLOAT, 4, &data_words, READ, false)
        };
        let guide = |test_setup: &mut Fixture, data_word: u16| {
            let data_words = bytes_u16([data_word; 16]);
            let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
            test_setup.texture(render, format, 8, &data_words, GUIDES_READ, true)
        };
        let depth = depths(&mut on_device_result, 0.5);
        let water_depth = depths(&mut on_device_result, 0.8);
        let water_rays = rays(&mut on_device_result, 0x4000);
        let glass_rays = rays(&mut on_device_result, 0x4400);
        let (wet, dry) = ([0xff, 0xf7, 0xbf, 31], [0; 4]);
        let surface = [wet, dry, wet, dry].concat();
        let surface =
            on_device_result.texture(render, DXGI_FORMAT_R8G8B8A8_UNORM, 4, &surface, READ, false);
        let pane = [0x0f7f_fbff, 0.8f32.to_bits()];
        let layer = bytes_u32([[0; 2], pane, pane, [0; 2]].concat());
        let layer =
            on_device_result.texture(render, DXGI_FORMAT_R32G32_UINT, 8, &layer, READ, false);
        let specular = guide(&mut on_device_result, 0);
        let normals = guide(&mut on_device_result, 0);
        let albedo = guide(&mut on_device_result, 0x3c00);
        let hit = bytes_u16([0x3c00; 4]);
        let hit =
            on_device_result.texture(render, DXGI_FORMAT_R16_FLOAT, 2, &hit, GUIDES_READ, true);
        let water = with_water.then(|| water::Inputs {
            surface: &surface,
            surface_depth: &water_depth,
            scene_depth: &depth,
            distance: &water_rays,
            owners: None,
            grid: render,
            roughness_bias: Constants::Cpu(0.0),
        });
        let glass = with_glass.then(|| glass::Inputs {
            layer: &layer,
            scene_depth: &depth,
            distance: &glass_rays,
            owners: None,
            grid: render,
            diffuse_albedo: &albedo,
        });
        let camera = camera();
        let targets = Targets {
            specular: &specular,
            normals: &normals,
            hit: &hit,
        };
        let reflector = glass::output(render).unwrap();
        let water = water.map(|water| water::plan(water, targets, render, &camera).unwrap());
        let glass = glass
            .map(|glass| glass::plan_into(glass, targets, render, &camera, &reflector).unwrap());
        record_layers(&list, water, glass);
        let upload = mem::replace(&mut on_device_result.list, list.list.clone());
        let read = [
            on_device_result.read(&specular, 8, GUIDES_READ),
            on_device_result.read(&normals, 8, GUIDES_READ),
            on_device_result.read(&hit, 2, GUIDES_READ),
        ];
        on_device_result.run_lists(&[&upload, &on_device_result.list]);
        read.map(|data_words| data_words.u16_words())
    }

    #[test]
    fn rrraw_record_chain_layers_water_then_glass_and_keeps_other_pixels() {
        let texel = |guides: &[Vec<u16>; 3], pixel: usize| {
            [
                guides[0][pixel * 4..][..4].to_vec(),
                guides[1][pixel * 4..][..4].to_vec(),
                vec![guides[2][pixel]],
            ]
        };
        let control = chain_guides(false, false);
        let water = chain_guides(true, false);
        let glass = chain_guides(false, true);
        let both = chain_guides(true, true);
        assert_eq!(texel(&both, 3), texel(&control, 3));
        assert_eq!(texel(&water, 1), texel(&control, 1));
        assert_eq!(texel(&glass, 0), texel(&control, 0));
        assert_eq!(texel(&both, 0), texel(&water, 0));
        assert_ne!(texel(&water, 0)[1], texel(&control, 0)[1]);
        assert_eq!(texel(&both, 1), texel(&glass, 1));
        assert_ne!(texel(&glass, 1)[1], texel(&control, 1)[1]);
        assert_eq!(texel(&both, 2), texel(&glass, 2));
        assert_ne!(texel(&water, 2), texel(&glass, 2));
        assert_eq!(texel(&water, 2)[2], [0x4000]);
        assert_eq!(texel(&both, 2)[2], [0x4400]);
    }
}
