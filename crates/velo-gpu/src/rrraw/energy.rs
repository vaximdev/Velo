use crate::host;
use std::mem;
use std::mem::ManuallyDrop;
use std::ptr;
use std::slice;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

use crate::host::{HostList, QueueFence};

pub(crate) struct BufferSlice<'a> {
    pub resource: &'a ID3D12Resource,
    pub offset: u64,
    pub size: u32,
}

pub(crate) enum Constants<'a, T> {
    Cpu(T),
    Gpu(BufferSlice<'a>),
}

pub(crate) struct Inputs<'a> {
    pub samples: &'a ID3D12Resource,
    pub rays: &'a ID3D12Resource,
    pub ray_grid: [u32; 2],
    pub material: &'a ID3D12Resource,
    pub material_srv: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
    pub exposure: &'a ID3D12Resource,
    pub exposure_srv: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
}

pub(crate) struct Params<'a> {
    pub scales: Constants<'a, [f32; 2]>,
    pub frame: Constants<'a, [f32; 3]>,
    pub keep_mask: u16,
    pub force_unit_factor: f32,
    pub tint: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct PackedTarget<'a> {
    pub resource: &'a ID3D12Resource,
    pub format: DXGI_FORMAT,
}

const ROOT: &str = "RootConstants(num32BitConstants=12, b0), DescriptorTable(SRV(t0, numDescriptors=6), UAV(u0, numDescriptors=2))";

const COUNTS_ROOT: &str = "RootConstants(num32BitConstants=12, b0), DescriptorTable(SRV(t0, numDescriptors=6), UAV(u0, numDescriptors=3))";

pub(super) const PACKING: &str = r#"
uint pack_title_rgb9e5(float3 color) {
    color = float3(color.r > 0.0 ? min(color.r, 65408.0) : 0.0,
                   color.g > 0.0 ? min(color.g, 65408.0) : 0.0,
                   color.b > 0.0 ? min(color.b, 65408.0) : 0.0);
    float peak = max(asfloat(0x37800000u), max(color.r, max(color.g, color.b)));
    uint bias_bits = (asuint(peak) + 0x07804000u) & 0x7f800000u;
    precise float3 mantissa = color + asfloat(bias_bits);
    uint3 m = asuint(mantissa) & 511u;
    uint exponent = (bias_bits << 4u) + 0x10000000u;
    return m.r | (m.g << 9u) | (m.b << 18u) | exponent;
}

float tint_scale(uint flags) {
    return asfloat(0x3f800000u | (flags >> 8u));
}
"#;

static PASS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();

fn pass() -> Result<&'static ComputePass, &'static str> {
    cached_pass(&PASS, ROOT, PACKING, SOURCE)
}

fn counting_pass() -> Result<&'static ComputePass, &'static str> {
    static COUNTING: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
    static HELPERS: OnceLock<String> = OnceLock::new();
    let helpers = HELPERS.get_or_init(|| format!("#define RR_COUNT_WORDS 1\n{PACKING}"));
    cached_pass(&COUNTING, COUNTS_ROOT, helpers, SOURCE)
}

fn blended_pass(count_words: bool) -> Result<&'static ComputePass, &'static str> {
    static BLENDED: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
    static BLENDED_COUNTS: OnceLock<Result<ComputePass, &'static str>> = OnceLock::new();
    static HELPERS: OnceLock<String> = OnceLock::new();
    static COUNT_HELPERS: OnceLock<String> = OnceLock::new();
    if count_words {
        let helpers = COUNT_HELPERS.get_or_init(|| {
            format!("#define RR_BLEND_UNIT 1\n#define RR_COUNT_WORDS 1\n{PACKING}")
        });
        cached_pass(&BLENDED_COUNTS, COUNTS_ROOT, helpers, SOURCE)
    } else {
        let helpers = HELPERS.get_or_init(|| format!("#define RR_BLEND_UNIT 1\n{PACKING}"));
        cached_pass(&BLENDED, ROOT, helpers, SOURCE)
    }
}

pub(crate) fn prepare_counts() -> Result<(), &'static str> {
    counting_pass().map(|_| ())
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    pass().map(|_| ())
}

fn params<'a, const N: usize>(
    value: Constants<'a, [f32; N]>,
    required: u32,
) -> Result<([u32; N], ReadView<'a>), &'static str> {
    match value {
        Constants::Cpu(values) => Ok((values.map(f32::to_bits), ReadView::Raw(None))),
        Constants::Gpu(slice) => {
            validate_slice(&slice, required)?;
            Ok(([0; N], ReadView::Raw(Some(slice))))
        }
    }
}

/// Inputs must be compute-readable and both output bindings must be in unordered-access state.
pub(crate) fn record(
    host_list: &HostList,
    inputs: Inputs<'_>,
    targets: [PackedTarget<'_>; 2],
    extent: [u32; 2],
    parameters: Params<'_>,
    count_words: Option<u64>,
) -> Result<Option<WordReadback>, &'static str> {
    Ok(plan(inputs, targets, extent, parameters, count_words)?.record(host_list))
}

pub(crate) struct Plan<'a> {
    pass: &'static ComputePass,
    slot: DescriptorSlot,
    reads: [ReadView<'a>; 6],
    writes: [WriteView<'a>; 2],
    words: [u32; 12],
    groups: [u32; 2],
    counts: Option<(u64, WordBuffers)>,
}

pub(crate) fn plan<'a>(
    inputs: Inputs<'a>,
    targets: [PackedTarget<'a>; 2],
    extent: [u32; 2],
    parameters: Params<'a>,
    count_words: Option<u64>,
) -> Result<Plan<'a>, &'static str> {
    let blend = intermediate_blend(parameters.force_unit_factor);
    let (reads, writes, data_words) = bindings(inputs, targets, extent, parameters)?;
    let groups = groups(extent, 16);
    let pass = match (blend, count_words.is_some()) {
        (true, counts) => blended_pass(counts)?,
        (false, true) => counting_pass()?,
        (false, false) => pass()?,
    };
    let counts = count_words
        .map(|serial| WordBuffers::new(&pass.device, groups).map(|buffers| (serial, buffers)))
        .transpose()?;
    let slot = pass.reserve(&reads, &writes)?;
    Ok(Plan {
        pass,
        slot,
        reads,
        writes,
        words: data_words,
        groups,
        counts,
    })
}

impl Plan<'_> {
    pub(crate) fn record(self, host_list: &HostList) -> Option<WordReadback> {
        let Self {
            pass,
            slot,
            reads,
            writes,
            words: data_words,
            groups,
            counts,
        } = self;
        if let Some((serial, buffers)) = counts {
            let [first, second] = writes;
            pass.record_reserved(
                host_list,
                slot,
                &reads,
                &[first, second, buffers.view()],
                &data_words,
                groups,
                OutputState::Uav,
            );
            Some(buffers.finish(host_list, serial))
        } else {
            pass.record_reserved(
                host_list,
                slot,
                &reads,
                &writes,
                &data_words,
                groups,
                OutputState::Uav,
            );
            None
        }
    }
}

fn opaque_inverse_rate(code: u16) -> f32 {
    match code {
        1..=3 => 4.0 / f32::from(code),
        _ => 1.0,
    }
}

fn intermediate_blend(blend: f32) -> bool {
    blend > 0.0 && blend < 1.0
}

pub(super) fn tint_flags(factor: f32, enabled_bit: u32) -> Result<u32, &'static str> {
    if !(1.0..=1.3).contains(&factor) {
        return Err("raw reflection tint must be finite and in 1.0..=1.3");
    }
    let mantissa = factor.to_bits() & 0x007f_ffff;
    Ok((mantissa << 8) | (u32::from(mantissa != 0) << enabled_bit))
}

fn bindings<'a>(
    inputs: Inputs<'a>,
    targets: [PackedTarget<'a>; 2],
    extent: [u32; 2],
    settings: Params<'a>,
) -> Result<([ReadView<'a>; 6], [WriteView<'a>; 2], [u32; 12]), &'static str> {
    let blend = settings.force_unit_factor;
    if !(0.0..=1.0).contains(&blend) {
        return Err("raw reflection unit-factor blend must be finite and in 0.0..=1.0");
    }
    let tint = tint_flags(settings.tint, 4)?;
    check_extent(extent)?;
    check_texture(inputs.samples, extent, DXGI_FORMAT_R11G11B10_FLOAT)?;
    let half = inputs.ray_grid != extent;
    if half && inputs.ray_grid != extent.map(|this_extent| this_extent.div_ceil(2)) {
        return Err("raw energy ray grid is neither full nor half size");
    }
    check_texture(inputs.rays, inputs.ray_grid, DXGI_FORMAT_R32_UINT)?;
    let material = title_view(inputs.material, extent, inputs.material_srv)?;
    let exposure = title_view(inputs.exposure, [1, 1], inputs.exposure_srv)?;
    let outputs = packed_outputs(targets, extent)?;
    let gpu_scales = matches!(&settings.scales, Constants::Gpu(_));
    let gpu_frame = matches!(&settings.frame, Constants::Gpu(_));
    let opaque_code = settings.keep_mask & 7;
    let flag_bits = u32::from(gpu_scales)
        | (u32::from(gpu_frame) << 1)
        | (u32::from(matches!(opaque_code, 5 | 6)) << 2)
        | (u32::from(opaque_code == 7) << 3)
        | tint
        | (u32::from(targets[0].resource != targets[1].resource) << 5)
        | (u32::from(blend == 1.0) << 6);
    let ([in_scale, out_scale], scales) = params(settings.scales, 8)?;
    let ([s1, s2, taps], frame) = params(settings.frame, 0x194)?;
    let reads = [
        ReadView::texture(inputs.samples, DXGI_FORMAT_R11G11B10_FLOAT),
        ReadView::texture(inputs.rays, DXGI_FORMAT_R32_UINT),
        material,
        exposure,
        scales,
        frame,
    ];
    let data_words = [
        flag_bits,
        in_scale,
        out_scale,
        s1,
        s2,
        taps,
        if intermediate_blend(blend) {
            blend.to_bits()
        } else {
            4
        },
        0.1f32.to_bits(),
        opaque_inverse_rate(opaque_code).to_bits(),
        extent[0],
        extent[1],
        u32::from(half),
    ];
    Ok((reads, outputs, data_words))
}

const SLOTS: usize = 256;
const STRIDE: usize = 12;
pub(super) const GUIDES_READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0,
);

struct DescriptorRing {
    heap: ID3D12DescriptorHeap,
    free: Mutex<(usize, [bool; SLOTS])>,
}

impl DescriptorRing {
    fn new(device: &ID3D12Device) -> windows::core::Result<Arc<Self>> {
        let heap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: (SLOTS * STRIDE) as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?
        };
        Ok(Arc::new(Self {
            heap,
            free: Mutex::new((0, [true; SLOTS])),
        }))
    }

    fn take(self: &Arc<Self>) -> Result<DescriptorSlot, &'static str> {
        let mut free = self.free.lock().unwrap_or_else(|error| error.into_inner());
        let index = (0..SLOTS)
            .map(|this_index| (free.0 + this_index) % SLOTS)
            .find(|&item| free.1[item])
            .ok_or("raw reflection descriptor ring is full")?;
        free.0 = (index + 1) % SLOTS;
        free.1[index] = false;
        Ok(DescriptorSlot {
            ring: self.clone(),
            index,
        })
    }
}

struct DescriptorSlot {
    ring: Arc<DescriptorRing>,
    index: usize,
}

impl Drop for DescriptorSlot {
    fn drop(&mut self) {
        self.ring
            .free
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .1[self.index] = true;
    }
}

pub(super) struct ComputePass {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    ring: Arc<DescriptorRing>,
}

pub(super) fn cached_pass(
    pass: &'static OnceLock<Result<ComputePass, &'static str>>,
    root: &str,
    helpers: &str,
    source: &str,
) -> Result<&'static ComputePass, &'static str> {
    static RING: OnceLock<Result<Arc<DescriptorRing>, &'static str>> = OnceLock::new();

    if let Some(pass) = pass.get() {
        return pass.as_ref().map_err(|&reason| reason);
    }
    let host = host::host().ok_or("no host device for raw reflections")?;
    let ring = RING.get_or_init(|| {
        DescriptorRing::new(&host.device)
            .map_err(|_| "raw reflection descriptor ring creation failed")
    });
    let ring = ring.as_ref().map_err(|&reason| reason)?;
    pass.get_or_init(|| ComputePass::new(&host.device, ring.clone(), root, helpers, source))
        .as_ref()
        .map_err(|&reason| reason)
}

#[derive(Clone, Copy)]
pub(super) enum OutputState {
    Uav,
    Read,
}

pub(crate) struct Prepared<'a, const I: usize, const O: usize, const C: usize> {
    pass: &'static ComputePass,
    slot: DescriptorSlot,
    reads: [ReadView<'a>; I],
    writes: [WriteView<'a>; O],
    words: [u32; C],
    groups: [u32; 2],
    state: OutputState,
}

impl<const I: usize, const O: usize, const C: usize> Prepared<'_, I, O, C> {
    pub(crate) fn record(self, host_list: &HostList) {
        self.pass.record_reserved(
            host_list,
            self.slot,
            &self.reads,
            &self.writes,
            &self.words,
            self.groups,
            self.state,
        );
    }
}

impl ComputePass {
    fn new(
        device: &ID3D12Device,
        ring: Arc<DescriptorRing>,
        root: &str,
        helpers: &str,
        source: &str,
    ) -> Result<Self, &'static str> {
        let contents = format!("#define RS \"{root}\"\n{helpers}\n{source}");
        let bytecode = host::compile(&contents, s!("main"), s!("cs_5_1"))
            .map_err(|_| "raw reflection shader compilation failed")?;
        let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &bytecode) }
            .map_err(|_| "raw reflection root signature creation failed")?;
        let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytecode.as_ptr().cast(),
                BytecodeLength: bytecode.len(),
            },
            ..Default::default()
        };
        let mut descriptor = descriptor;
        let pipeline_state = unsafe { device.CreateComputePipelineState(&descriptor) };
        unsafe { ManuallyDrop::drop(&mut descriptor.pRootSignature) };
        let pipeline_state = pipeline_state.map_err(|_| "raw reflection PSO creation failed")?;
        Ok(Self {
            device: device.clone(),
            root,
            pso: pipeline_state,
            ring,
        })
    }

    pub(super) fn plan<'a, const I: usize, const O: usize, const C: usize>(
        &'static self,
        reads: [ReadView<'a>; I],
        writes: [WriteView<'a>; O],
        data_words: [u32; C],
        groups: [u32; 2],
        current_state: OutputState,
    ) -> Result<Prepared<'a, I, O, C>, &'static str> {
        let slot = self.reserve(&reads, &writes)?;
        Ok(Prepared {
            pass: self,
            slot,
            reads,
            writes,
            words: data_words,
            groups,
            state: current_state,
        })
    }

    fn reserve(
        &self,
        reads: &[ReadView<'_>],
        writes: &[WriteView<'_>],
    ) -> Result<DescriptorSlot, &'static str> {
        debug_assert!(reads.len() + writes.len() <= STRIDE);
        for (index, write) in writes.iter().enumerate() {
            if let Some(output) = write.resource {
                if reads.iter().any(|read| read.resource() == Some(output)) {
                    return Err("raw reflection input aliases an output");
                }
                if writes[..index]
                    .iter()
                    .any(|prior| prior.resource == Some(output))
                {
                    return Err("raw reflection outputs alias each other");
                }
            }
        }
        self.ring.take()
    }

    fn record_reserved(
        &self,
        host_list: &HostList,
        slot: DescriptorSlot,
        reads: &[ReadView<'_>],
        writes: &[WriteView<'_>],
        data_words: &[u32],
        groups: [u32; 2],
        current_state: OutputState,
    ) {
        self.encode(
            &host_list.list,
            &slot,
            reads,
            writes,
            data_words,
            groups,
            current_state,
        );
        host_list.mark_work();
        host_list.hold(Box::new(slot));
        for resource in reads.iter().filter_map(ReadView::resource).chain(
            writes
                .iter()
                .filter_map(|resource_view| resource_view.resource),
        ) {
            host_list.keep(resource);
        }
    }

    #[cfg(test)]
    fn record_on(
        &self,
        list: &ID3D12GraphicsCommandList,
        reads: &[ReadView<'_>],
        writes: &[WriteView<'_>],
        data_words: &[u32],
        groups: [u32; 2],
        current_state: OutputState,
    ) -> Result<DescriptorSlot, &'static str> {
        let slot = self.reserve(reads, writes)?;
        self.encode(
            list,
            &slot,
            reads,
            writes,
            data_words,
            groups,
            current_state,
        );
        Ok(slot)
    }

    fn encode(
        &self,
        list: &ID3D12GraphicsCommandList,
        slot: &DescriptorSlot,
        reads: &[ReadView<'_>],
        writes: &[WriteView<'_>],
        data_words: &[u32],
        groups: [u32; 2],
        current_state: OutputState,
    ) {
        let heap = &slot.ring.heap;
        let displacement = slot.index * STRIDE;
        let device = &self.device;
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let barrier = |(resource_view, resource): (&WriteView<'_>, _), later| match current_state {
            _ if resource_view.elements.is_some() => uav_barrier(resource),
            OutputState::Uav => uav_barrier(resource),
            OutputState::Read if later => host::transition(resource, uav, GUIDES_READ),
            OutputState::Read => host::transition(resource, GUIDES_READ, uav),
        };
        let outputs = || {
            writes.iter().filter_map(|resource_view| {
                resource_view
                    .resource
                    .map(|this_resource| (resource_view, this_resource))
            })
        };
        let stamp_barriers = |later| {
            let common = D3D12_RESOURCE_STATE_COMMON;
            let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            reads.iter().filter_map(move |resource_view| {
                let ReadView::Stamp(resource) = resource_view else {
                    return None;
                };
                Some(if later {
                    host::transition(resource, read, common)
                } else {
                    host::transition(resource, common, read)
                })
            })
        };

        unsafe {
            let step =
                device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            let cpu = heap.GetCPUDescriptorHandleForHeapStart().ptr + displacement * step as usize;
            let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr
                + displacement as u64 * u64::from(step);
            let location = |index: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: cpu + index * step as usize,
            };
            for (index, resource_view) in reads.iter().enumerate() {
                resource_view.write(device, location(index));
            }
            for (index, resource_view) in writes.iter().enumerate() {
                resource_view.write(device, location(reads.len() + index));
            }
            let barriers: Vec<_> = outputs()
                .map(|item| barrier(item, false))
                .chain(stamp_barriers(false))
                .collect();
            list.ResourceBarrier(&barriers);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRoot32BitConstants(
                0,
                data_words.len() as u32,
                data_words.as_ptr().cast(),
                0,
            );
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu });
            list.Dispatch(groups[0], groups[1], 1);
            let barriers: Vec<_> = outputs()
                .map(|item| barrier(item, true))
                .chain(stamp_barriers(true))
                .collect();
            list.ResourceBarrier(&barriers);
        }
    }
}

pub(super) fn groups(extent: [u32; 2], group: u32) -> [u32; 2] {
    extent.map(|this_extent| this_extent.div_ceil(group))
}

pub(super) fn check_extent(extent: [u32; 2]) -> Result<(), &'static str> {
    if extent.contains(&0)
        || extent
            .iter()
            .any(|&this_extent| this_extent > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION)
    {
        return Err("raw reflection extent is invalid");
    }
    Ok(())
}

pub(super) fn texture_desc(
    resource: &ID3D12Resource,
    extent: [u32; 2],
) -> Result<D3D12_RESOURCE_DESC, &'static str> {
    let descriptor = unsafe { resource.GetDesc() };
    if descriptor.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || descriptor.DepthOrArraySize != 1
        || descriptor.SampleDesc.Count != 1
        || descriptor.Width < u64::from(extent[0])
        || descriptor.Height < extent[1]
    {
        return Err("raw reflection texture layout or extent is invalid");
    }
    Ok(descriptor)
}

pub(super) fn check_texture(
    resource: &ID3D12Resource,
    extent: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), &'static str> {
    let descriptor = texture_desc(resource, extent)?;
    if descriptor.Format != format
        && !(descriptor.Format == DXGI_FORMAT_R32_TYPELESS && format == DXGI_FORMAT_R32_UINT)
    {
        return Err("raw reflection texture format is invalid");
    }
    Ok(())
}

pub(super) fn title_view(
    resource: &ID3D12Resource,
    extent: [u32; 2],
    descriptor: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
) -> Result<ReadView<'_>, &'static str> {
    let resource_descriptor = texture_desc(resource, extent)?;
    if let Some(descriptor) = descriptor {
        if descriptor.ViewDimension != D3D12_SRV_DIMENSION_TEXTURE2D {
            return Err("raw reflection SRV must be a Texture2D");
        }
        let tex = unsafe { descriptor.Anonymous.Texture2D };
        if tex.MostDetailedMip != 0 || tex.PlaneSlice != 0 || tex.MipLevels == 0 {
            return Err("raw reflection SRV is not on mip zero and plane zero");
        }
        return Ok(ReadView::Texture(Some(resource), descriptor));
    }
    Ok(ReadView::texture(resource, resource_descriptor.Format))
}

pub(super) fn validate_slice(slice: &BufferSlice<'_>, required: u32) -> Result<(), &'static str> {
    let descriptor = unsafe { slice.resource.GetDesc() };
    let valid = descriptor.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
        && slice.size >= required
        && slice.size.is_multiple_of(4)
        && slice.offset.is_multiple_of(4)
        && slice
            .offset
            .checked_add(u64::from(slice.size))
            .is_some_and(|finish| finish <= descriptor.Width);
    if !valid {
        return Err("raw reflection constant buffer range is invalid");
    }
    Ok(())
}

pub(super) enum ReadView<'a> {
    Texture(Option<&'a ID3D12Resource>, D3D12_SHADER_RESOURCE_VIEW_DESC),
    Raw(Option<BufferSlice<'a>>),
    Stamp(&'a ID3D12Resource),
}

impl<'a> ReadView<'a> {
    pub(super) fn texture(resource: &'a ID3D12Resource, format: DXGI_FORMAT) -> Self {
        Self::optional_texture(Some(resource), format)
    }

    pub(super) fn optional_texture(
        resource: Option<&'a ID3D12Resource>,
        format: DXGI_FORMAT,
    ) -> Self {
        Self::Texture(
            resource,
            D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        ..Default::default()
                    },
                },
            },
        )
    }

    fn resource(&self) -> Option<&'a ID3D12Resource> {
        match self {
            Self::Texture(resource, _) => *resource,
            Self::Raw(slice) => slice.as_ref().map(|slice| slice.resource),
            Self::Stamp(resource) => Some(resource),
        }
    }

    unsafe fn write(&self, device: &ID3D12Device, raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE) {
        match self {
            Self::Texture(resource, descriptor) => unsafe {
                device.CreateShaderResourceView(*resource, Some(descriptor), raw_handle)
            },
            Self::Raw(_) | Self::Stamp(_) => {
                let (first, total) = match self {
                    Self::Raw(Some(raw_value)) => (raw_value.offset / 4, raw_value.size / 4),
                    Self::Stamp(resource) => (0, (unsafe { resource.GetDesc() }.Width / 4) as u32),
                    _ => (0, 1),
                };
                let descriptor = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: first,
                            NumElements: total,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                unsafe {
                    device.CreateShaderResourceView(self.resource(), Some(&descriptor), raw_handle)
                };
            }
        }
    }
}

pub(super) struct WriteView<'a> {
    resource: Option<&'a ID3D12Resource>,
    format: DXGI_FORMAT,
    elements: Option<(u64, u32)>,
}

impl<'a> WriteView<'a> {
    pub(super) fn texture(
        resource: &'a ID3D12Resource,
        extent: [u32; 2],
        format: DXGI_FORMAT,
    ) -> Result<Self, &'static str> {
        check_texture(resource, extent, format)?;
        if !unsafe { resource.GetDesc() }
            .Flags
            .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
        {
            return Err("raw reflection texture does not support UAV access");
        }
        Ok(Self {
            resource: Some(resource),
            format,
            elements: None,
        })
    }

    pub(super) fn buffer(resource: &'a ID3D12Resource, first: u64, total: u32) -> Self {
        Self {
            resource: Some(resource),
            format: DXGI_FORMAT_R32_UINT,
            elements: Some((first, total)),
        }
    }

    unsafe fn write(&self, device: &ID3D12Device, raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE) {
        let (dimension, resource_view) = match self.elements {
            Some((first, elements)) => (
                D3D12_UAV_DIMENSION_BUFFER,
                D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: first,
                        NumElements: elements,
                        ..Default::default()
                    },
                },
            ),
            None => (
                D3D12_UAV_DIMENSION_TEXTURE2D,
                D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV::default(),
                },
            ),
        };
        let descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: self.format,
            ViewDimension: dimension,
            Anonymous: resource_view,
        };
        unsafe {
            device.CreateUnorderedAccessView(
                self.resource,
                None::<&ID3D12Resource>,
                Some(&descriptor),
                raw_handle,
            )
        };
    }
}

pub(super) fn packed_outputs(
    targets: [PackedTarget<'_>; 2],
    extent: [u32; 2],
) -> Result<[WriteView<'_>; 2], &'static str> {
    if targets
        .iter()
        .any(|target| target.format != DXGI_FORMAT_R32_UINT)
    {
        return Err(
            "raw reflection color output host UAV format is unsupported (expected R32_UINT)",
        );
    }
    let [first, second] = targets;
    let second_view = if first.resource == second.resource {
        WriteView {
            resource: None,
            format: second.format,
            elements: None,
        }
    } else {
        WriteView::texture(second.resource, extent, second.format)?
    };
    Ok([
        WriteView::texture(first.resource, extent, first.format)?,
        second_view,
    ])
}

pub(crate) struct WordReadback {
    serial: u64,
    buffer: ID3D12Resource,
    groups: u32,
    submission: Arc<Mutex<Submission>>,
}

#[derive(Clone, Copy)]
pub(crate) struct WordCounts {
    pub serial: u64,
    pub sentinel: u32,
    pub canon_nan: u32,
}

enum Submission {
    Pending,
    Sent(QueueFence),
    Discarded,
}

struct PendingSubmission(Arc<Mutex<Submission>>);

impl PendingSubmission {
    fn submitted(self, fence: QueueFence) {
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) = Submission::Sent(fence);
    }
}

impl Drop for PendingSubmission {
    fn drop(&mut self) {
        let mut submission = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if matches!(*submission, Submission::Pending) {
            *submission = Submission::Discarded;
        }
    }
}

impl WordReadback {
    /// Returns this token's exact counts after the submitting queue completes.
    pub(crate) fn poll(&self) -> Result<Option<WordCounts>, &'static str> {
        let submitted = self
            .submission
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match *submitted {
            Submission::Discarded => Err("raw reflection word-count list was discarded"),
            Submission::Sent(fence) if fence.is_complete() => {
                read_counts(&self.buffer, self.groups, self.serial).map(Some)
            }
            _ => Ok(None),
        }
    }
}

fn read_counts(
    buffer: &ID3D12Resource,
    groups: u32,
    serial: u64,
) -> Result<WordCounts, &'static str> {
    let mut mapped = ptr::null_mut();
    let span = D3D12_RANGE {
        Begin: 0,
        End: groups as usize * 4,
    };
    unsafe { buffer.Map(0, Some(&span), Some(&mut mapped)) }
        .map_err(|_| "raw reflection word counts could not be mapped")?;
    if mapped.is_null() {
        unsafe { buffer.Unmap(0, Some(&D3D12_RANGE::default())) };
        return Err("raw reflection word count map returned no data");
    }
    let table_rows = unsafe { slice::from_raw_parts(mapped.cast::<u32>(), groups as usize) };
    let (sentinel, canon_nan) =
        table_rows
            .iter()
            .fold((0, 0), |(sentinel, canon_nan), &table_row| {
                (
                    sentinel + (table_row & 0xffff),
                    canon_nan + (table_row >> 16),
                )
            });
    unsafe { buffer.Unmap(0, Some(&D3D12_RANGE::default())) };
    Ok(WordCounts {
        serial,
        sentinel,
        canon_nan,
    })
}

struct WordBuffers {
    output: ID3D12Resource,
    readback: ID3D12Resource,
    count: u32,
}

impl WordBuffers {
    fn new(device: &ID3D12Device, groups: [u32; 2]) -> Result<Self, &'static str> {
        let total = groups[0] * groups[1];
        let make = |heap, flag_bits, current_state| {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            };
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: u64::from(total) * 4,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flag_bits,
                ..Default::default()
            };
            let mut resource = None;
            unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    current_state,
                    None,
                    &mut resource,
                )
            }
            .map_err(|_| "raw reflection word-count buffer creation failed")?;
            resource.ok_or("raw reflection word-count buffer creation returned no resource")
        };
        let output = make(
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let readback = make(
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        Ok(Self {
            output,
            readback,
            count: total,
        })
    }

    fn view(&self) -> WriteView<'_> {
        WriteView::buffer(&self.output, 0, self.count)
    }

    fn copy(&self, list: &ID3D12GraphicsCommandList) {
        unsafe {
            list.ResourceBarrier(&[host::transition(
                &self.output,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyBufferRegion(
                &self.readback,
                0,
                &self.output,
                0,
                u64::from(self.count) * 4,
            );
        }
    }

    fn finish(self, host_list: &HostList, serial: u64) -> WordReadback {
        self.copy(&host_list.list);
        host_list.keep(&self.readback);
        let submission = Arc::new(Mutex::new(Submission::Pending));
        let waiting = PendingSubmission(submission.clone());
        host_list.after_signal(move |fence| waiting.submitted(fence));
        WordReadback {
            serial,
            buffer: self.readback,
            groups: self.count,
            submission,
        }
    }
}

fn uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: unsafe { mem::transmute_copy(resource) },
            }),
        },
    }
}

const SOURCE: &str = r#"
cbuffer Set : register(b0) {
    uint flags;
    float cpu_in_scale;
    float cpu_out_scale;
    float cpu_s1_const;
    float cpu_s2_const;
    float cpu_spatial_taps;
#ifdef RR_BLEND_UNIT
    float unit_factor_blend;
#else
    uint win_radius;
#endif
    float max_rough_diff;
    float inv_rate;
    uint width;
    uint height;
    uint half_rays;
};
Texture2D<float4> samples : register(t0);
Texture2D<uint> rays : register(t1);
Texture2D<float4> material : register(t2);
Texture2D<float4> exposure : register(t3);
ByteAddressBuffer scales_buf : register(t4);
ByteAddressBuffer frame_buf : register(t5);
RWTexture2D<uint> lit : register(u0);
RWTexture2D<uint> second_lit : register(u1);
#ifdef RR_COUNT_WORDS
RWBuffer<uint> word_counts : register(u2);
groupshared uint counts_by_row[16];
#endif

static const float3 LUMA = float3(0.2125, 0.7154, 0.0721);

groupshared float2 tile_yr[1024];
groupshared uint tile_n[1024];
groupshared float w2_tile[576];
groupshared float w1m_tile[256];
groupshared uint tile_has_traced;

uint hash_u32(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

float3 decode_normal(uint p) {
    float2 o = float2(p & 0xfffu, (p >> 12) & 0xfffu) * (2.0 / 4095.0) - 1.0;
    float z = 1.0 - abs(o.x) - abs(o.y);
    float t = saturate(-z);
    o.x += (o.x >= 0.0) ? -t : t;
    o.y += (o.y >= 0.0) ? -t : t;
    return normalize(float3(o.x, o.y, z));
}

uint pack_n10(float3 n) {
    int3 q = int3(round(clamp(n, -1.0, 1.0) * 511.0));
    return (uint(q.x) & 1023u) | ((uint(q.y) & 1023u) << 10) | ((uint(q.z) & 1023u) << 20);
}

int3 unpack_n10(uint p) {
    return int3(int(p << 22) >> 22, int(p << 12) >> 22, int(p << 2) >> 22);
}

static const int NORMAL_DOT_MIN = 235009;

#ifdef RR_BLEND_UNIT
float blend_factor(float factor) {
    return factor * (1.0 - unit_factor_blend) + unit_factor_blend;
}
#endif

void store_sample(uint2 p, float3 rgb) {
    rgb.r = (flags & 16u) != 0u ? rgb.r * tint_scale(flags) : rgb.r;
    uint word = pack_title_rgb9e5(rgb);
    lit[p] = word;
    if ((flags & 32u) != 0u) second_lit[p] = word;
}

[RootSignature(RS)]
[numthreads(16, 16, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID, uint3 dtid : SV_DispatchThreadID) {
    int2 dims = int2(width, height);
    int2 base = int2(gid.xy) * 16 - 8;

    float in_scale = (flags & 1u) != 0u ? asfloat(scales_buf.Load(0u)) : cpu_in_scale;
    float out_scale = (flags & 1u) != 0u ? asfloat(scales_buf.Load(4u)) : cpu_out_scale;
    float s1_const = (flags & 2u) != 0u ? asfloat(frame_buf.Load(0x190u)) : cpu_s1_const;
    float s2_const = (flags & 2u) != 0u ? asfloat(frame_buf.Load(0x90u)) : cpu_s2_const;
    float spatial_taps = (flags & 2u) != 0u ? asfloat(frame_buf.Load(0x74u)) : cpu_spatial_taps;

    float exp_v = exposure[uint2(0, 0)].r;
    bool valid_params = isfinite(exp_v) && exp_v > 0.0
        && isfinite(in_scale) && in_scale > 0.0
        && isfinite(out_scale) && out_scale > 0.0
        && isfinite(s1_const) && s1_const >= 0.0
        && isfinite(s2_const) && s2_const > 0.0;
    valid_params = valid_params && isfinite(in_scale * out_scale)
        && isfinite(s1_const * in_scale * exp_v) && isfinite(s2_const * in_scale * exp_v);
    float s1 = valid_params ? max(s1_const * in_scale * exp_v, 0.0) : 0.0;
    float s2 = valid_params ? max(s2_const * in_scale * exp_v, 0.0) : 0.0;
    float out_mul = valid_params ? (in_scale * out_scale) : 1.0;
    uint group_size = (isfinite(spatial_taps) && spatial_taps >= 1.0)
        ? (1u + min(uint(round(min(spatial_taps, 24.0))), 24u))
        : 3u;

    uint tid = gtid.y * 16u + gtid.x;
#ifdef RR_COUNT_WORDS
    if (gtid.x == 0u) counts_by_row[gtid.y] = 0u;
#endif
    if (tid == 0u) {
        tile_has_traced = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    uint own_word = 0xffffffffu;
    bool own_inside = all(dtid.xy < uint2(width, height));
    float3 own_rgb = own_inside ? samples[dtid.xy].rgb : 0.0;
    [unroll]
    for (uint oy = 0; oy < 32; oy += 16) {
        [unroll]
        for (uint ox = 0; ox < 32; ox += 16) {
            uint lx = (gtid.x + 8u + ox) & 31u;
            uint ly = (gtid.y + 8u + oy) & 31u;
            int2 coord = base + int2(lx, ly);
            bool inside = coord.x >= 0 && coord.y >= 0 && coord.x < dims.x && coord.y < dims.y;
            float2 yr = float2(0.0, -1.0);
            uint npack = 0u;
            if (inside) {
                uint word = rays[half_rays ? (uint2(coord) >> 1) : uint2(coord)];
                if (ox == 0u && oy == 0u) {
                    own_word = word;
                }
                if (word != 0xffffffffu && (word & 0x20000000u) == 0u) {
                    float4 mat = material[uint2(coord)];
                    if (isfinite(mat.a) && mat.a >= 0.0 && mat.a <= 1.0) {
                        bool own = ox == 0u && oy == 0u;
                        float3 c = own ? own_rgb : samples[uint2(coord)].rgb;
                        c = isfinite(c) ? max(c, 0.0) : 0.0;
                        if (own) {
                            InterlockedOr(tile_has_traced, 1u);
                        }
                        uint3 b = uint3(saturate(mat.rgb) * 255.0 + 0.5);
                        yr = float2(dot(c, LUMA), mat.a);
                        npack = pack_n10(decode_normal(b.r | (b.g << 8) | (b.b << 16)));
                    }
                }
            }
            tile_yr[ly * 32u + lx] = yr;
            tile_n[ly * 32u + lx] = npack;
        }
    }
#ifdef RR_COUNT_WORDS
    if (own_inside && (half_rays == 0u || all((dtid.xy & 1u) == 0u))) {
        uint subtotal = uint(own_word == 0xffffffffu)
            | (uint((own_word & 0x7fffffffu) == 0x7fc00000u) << 16u);
        if (subtotal != 0u) InterlockedAdd(counts_by_row[gtid.y], subtotal);
    }
#endif
    GroupMemoryBarrierWithGroupSync();
#ifdef RR_COUNT_WORDS
    if (tid == 0u) {
        uint subtotal = 0u;
        [unroll]
        for (uint row = 0u; row < 16u; ++row) subtotal += counts_by_row[row];
        word_counts[gid.y * ((width + 15u) / 16u) + gid.x] = subtotal;
    }
#endif

    bool filled = own_word != 0xffffffffu && (own_word & 0x20000000u) != 0u;
    bool valid_roughness = tile_yr[(gtid.y + 8u) * 32u + gtid.x + 8u].y >= 0.0;
    uint tag = (own_word >> 24u) & 3u;
    float rt_scale = (flags & 4u) != 0u
        ? exp2(float(4u - tag))
        : ((flags & 8u) != 0u ? (4.0 / float(tag + 1u)) : inv_rate);
    float rate_scale = (own_word & 0x80000000u) != 0u ? rt_scale : 1.0;
    bool force_unit_factor = (flags & 64u) != 0u;
    if (tile_has_traced == 0u || !valid_params || force_unit_factor) {
        if (own_inside) {
            float scale = !valid_params && valid_roughness && !force_unit_factor ? rate_scale : 1.0;
            float3 raw = own_rgb;
            if (scale != 1.0) {
#ifdef RR_BLEND_UNIT
                scale = blend_factor(scale);
#endif
                raw = (isfinite(raw) ? max(raw, 0.0) : 0.0) * scale;
            }
            store_sample(dtid.xy, filled ? 0.0 : raw);
        }
        return;
    }

    for (uint idx = tid; idx < 576u; idx += 256u) {
        uint wy = idx / 24u;
        uint wx = idx - wy * 24u;
        uint lx = wx + 4u;
        uint ly = wy + 4u;
        float2 yr0 = tile_yr[ly * 32u + lx];
        if (yr0.y < 0.0) {
            w2_tile[wy * 24u + wx] = -1.0;
            continue;
        }
        float y0 = yr0.x;
        float r0 = yr0.y;
        int3 n0 = unpack_n10(tile_n[ly * 32u + lx]);
        float w1_0 = 1.0 / (1.0 + s1 * y0);
        float sum_wy = w1_0 * y0;
        float sum_w1 = w1_0;
        uint cnt = 1u;

        int2 gpos = base + int2(lx, ly);
        uint h0 = hash_u32(uint(gpos.x) * 1973u ^ uint(gpos.y) * 9277u ^ 17u);
        uint start = h0 % 81u;
        uint stride = 11u + 3u * ((h0 >> 8) & 15u);

        for (uint step = 0u; step < 81u && cnt < group_size; ++step) {
            uint k = (start + step * stride) % 81u;
            if (k == 40u)
                continue;
            int dy = int(k / 9u) - 4;
            int dx = int(k % 9u) - 4;
            uint nx = uint(int(lx) + dx);
            uint ny = uint(int(ly) + dy);
            float2 yrn = tile_yr[ny * 32u + nx];
            if (yrn.y < 0.0 || abs(yrn.y - r0) > max_rough_diff)
                continue;
            if (dot(unpack_n10(tile_n[ny * 32u + nx]), n0) < NORMAL_DOT_MIN)
                continue;
            float w1n = 1.0 / (1.0 + s1 * yrn.x);
            sum_wy += w1n * yrn.x;
            sum_w1 += w1n;
            cnt += 1u;
        }
        float a = sum_wy / sum_w1;
        w2_tile[wy * 24u + wx] = 1.0 / (1.0 + s2 * a);
        if (wx >= 4u && wx < 20u && wy >= 4u && wy < 20u) {
            w1m_tile[(wy - 4u) * 16u + (wx - 4u)] = sum_w1 / float(cnt);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (dtid.x >= width || dtid.y >= height)
        return;
    uint lx = gtid.x + 8u;
    uint ly = gtid.y + 8u;
    uint wx = gtid.x + 4u;
    uint wy = gtid.y + 4u;
    float2 yr0 = tile_yr[ly * 32u + lx];
    if (!valid_roughness) {
        store_sample(dtid.xy, filled ? 0.0 : own_rgb);
        return;
    }

    float y0 = yr0.x;
    float r0 = yr0.y;
    int3 n0 = unpack_n10(tile_n[ly * 32u + lx]);
#ifdef RR_BLEND_UNIT
    int wr = 4;
#else
    int wr = int(min(win_radius, 4u));
#endif
    float sum_w2 = 0.0;
    float cnt_w2 = 0.0;
    for (int dy = -wr; dy <= wr; ++dy) {
        for (int dx = -wr; dx <= wr; ++dx) {
            float w2n = w2_tile[(uint(int(wy) + dy)) * 24u + (uint(int(wx) + dx))];
            if (w2n <= 0.0)
                continue;
            uint nx = uint(int(lx) + dx);
            uint ny = uint(int(ly) + dy);
            if (abs(tile_yr[ny * 32u + nx].y - r0) > max_rough_diff)
                continue;
            if (dot(unpack_n10(tile_n[ny * 32u + nx]), n0) < NORMAL_DOT_MIN)
                continue;
            sum_w2 += w2n;
            cnt_w2 += 1.0;
        }
    }
    float w1_0 = 1.0 / (1.0 + s1 * y0);
    float w1_m = w1m_tile[gtid.y * 16u + gtid.x];
    float w2_0 = w2_tile[wy * 24u + wx];
    float w2_m = cnt_w2 > 0.0 ? (sum_w2 / cnt_w2) : w2_0;
    float factor = (w1_0 / w1_m) * (w2_0 / w2_m) * out_mul * rate_scale;
#ifdef RR_BLEND_UNIT
    factor = blend_factor(factor);
#endif
    float3 weighted = isfinite(own_rgb) ? max(own_rgb, 0.0) : 0.0;
    store_sample(dtid.xy, weighted * factor);
}
"#;

#[cfg(test)]
pub(super) mod tests {
    use crate::host;
    use std::array;
    use std::iter;
    use std::mem;
    use std::ptr;
    use std::slice;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::core::Interface;

    use super::*;

    pub(in super::super) const READ: D3D12_RESOURCE_STATES =
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

    pub(in super::super) struct Fixture {
        pub device: ID3D12Device,
        pub list: ID3D12GraphicsCommandList,
        queue: ID3D12CommandQueue,
        _allocator: ID3D12CommandAllocator,
        ring: Arc<DescriptorRing>,
        slots: Vec<DescriptorSlot>,
        uploads: Vec<ID3D12Resource>,
    }

    pub(in super::super) struct Readback {
        resource: ID3D12Resource,
        size: [u32; 2],
        bpp: usize,
    }

    pub(in super::super) fn packed(resource: &ID3D12Resource) -> PackedTarget<'_> {
        PackedTarget {
            resource,
            format: DXGI_FORMAT_R32_UINT,
        }
    }

    pub(in super::super) fn bytes_u32(data_words: impl IntoIterator<Item = u32>) -> Vec<u8> {
        data_words.into_iter().flat_map(u32::to_le_bytes).collect()
    }

    pub(in super::super) fn bytes_u16(data_words: impl IntoIterator<Item = u16>) -> Vec<u8> {
        data_words.into_iter().flat_map(u16::to_le_bytes).collect()
    }

    impl Fixture {
        pub fn new() -> Self {
            let mut device = None;
            unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap() };
            Self::on_device(device.unwrap())
        }

        pub fn on_device(device: ID3D12Device) -> Self {
            let descriptor = D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            };
            let queue = unsafe { device.CreateCommandQueue(&descriptor).unwrap() };
            let allocator: ID3D12CommandAllocator = unsafe {
                device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .unwrap()
            };
            let list = unsafe {
                device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .unwrap()
            };
            let ring = DescriptorRing::new(&device).unwrap();
            Self {
                device,
                list,
                queue,
                _allocator: allocator,
                ring,
                slots: Vec::new(),
                uploads: Vec::new(),
            }
        }

        pub(in super::super) fn pass(
            &self,
            root: &str,
            helpers: &str,
            source: &str,
        ) -> ComputePass {
            ComputePass::new(&self.device, self.ring.clone(), root, helpers, source)
                .expect("raw RR PSO")
        }

        fn resource(
            &self,
            descriptor: D3D12_RESOURCE_DESC,
            heap: D3D12_HEAP_TYPE,
            current_state: D3D12_RESOURCE_STATES,
        ) -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            };
            let mut none = None;
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &descriptor,
                        current_state,
                        None,
                        &mut none,
                    )
                    .unwrap()
            };
            none.unwrap()
        }

        fn buffer(
            &self,
            heap: D3D12_HEAP_TYPE,
            raw_bytes: u64,
            current_state: D3D12_RESOURCE_STATES,
        ) -> ID3D12Resource {
            self.resource(
                D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: raw_bytes,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                },
                heap,
                current_state,
            )
        }

        pub fn texture(
            &mut self,
            size: [u32; 2],
            format: DXGI_FORMAT,
            bpp: usize,
            raw_bytes: &[u8],
            current_state: D3D12_RESOURCE_STATES,
            writable: bool,
        ) -> ID3D12Resource {
            let flag_bits = if writable {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            };
            let texture = self.resource(
                D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(size[0]),
                    Height: size[1],
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    Flags: flag_bits,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    ..Default::default()
                },
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let table_row = size[0] as usize * bpp;
            let pitch = table_row.next_multiple_of(256);
            let buffer = self.buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                (pitch * size[1] as usize) as u64,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            assert_eq!(raw_bytes.len(), table_row * size[1] as usize);
            unsafe {
                let mut pointer = ptr::null_mut();
                buffer.Map(0, None, Some(&mut pointer)).unwrap();
                for index in 0..size[1] as usize {
                    ptr::copy_nonoverlapping(
                        raw_bytes.as_ptr().add(index * table_row),
                        pointer.cast::<u8>().add(index * pitch),
                        table_row,
                    );
                }
                buffer.Unmap(0, None);
                self.list.CopyTextureRegion(
                    &subresource(&texture),
                    0,
                    0,
                    0,
                    &footprint(&buffer, size, format, pitch),
                    None,
                );
                self.list.ResourceBarrier(&[host::transition(
                    &texture,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    current_state,
                )]);
            }
            self.uploads.push(buffer);
            texture
        }

        pub(in super::super) fn dispatch(
            &mut self,
            pass: &ComputePass,
            reads: &[ReadView<'_>],
            writes: &[WriteView<'_>],
            data_words: &[u32],
            groups: [u32; 2],
            current_state: OutputState,
        ) {
            self.slots.push(
                pass.record_on(&self.list, reads, writes, data_words, groups, current_state)
                    .unwrap(),
            );
        }

        pub fn read(
            &self,
            texture: &ID3D12Resource,
            bpp: usize,
            current_state: D3D12_RESOURCE_STATES,
        ) -> Readback {
            let descriptor = unsafe { texture.GetDesc() };
            let size = [descriptor.Width as u32, descriptor.Height];
            let pitch = (size[0] as usize * bpp).next_multiple_of(256);
            let resource = self.buffer(
                D3D12_HEAP_TYPE_READBACK,
                (pitch * size[1] as usize) as u64,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let duplicate = D3D12_RESOURCE_STATE_COPY_SOURCE;
            unsafe {
                self.list
                    .ResourceBarrier(&[host::transition(texture, current_state, duplicate)]);
                self.list.CopyTextureRegion(
                    &footprint(&resource, size, descriptor.Format, pitch),
                    0,
                    0,
                    0,
                    &subresource(texture),
                    None,
                );
                self.list
                    .ResourceBarrier(&[host::transition(texture, duplicate, current_state)]);
            }
            Readback {
                resource,
                size,
                bpp,
            }
        }

        pub fn run(&self) {
            self.run_lists(&[&self.list]);
        }

        pub fn run_lists(&self, lists: &[&ID3D12GraphicsCommandList]) {
            unsafe {
                for list in lists {
                    list.Close().unwrap();
                    self.queue
                        .ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                }
                let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                self.queue.Signal(&fence, 1).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while fence.GetCompletedValue() == 0 {
                    assert!(Instant::now() < deadline, "raw RR test GPU fence timed out");
                    thread::yield_now();
                }
                self.device.GetDeviceRemovedReason().unwrap();
            }
        }
    }

    fn footprint(
        buffer: &ID3D12Resource,
        size: [u32; 2],
        format: DXGI_FORMAT,
        pitch: usize,
    ) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: size[0],
                        Height: size[1],
                        Depth: 1,
                        RowPitch: pitch as u32,
                    },
                },
            },
        }
    }

    fn subresource(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: unsafe { mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        }
    }

    impl Readback {
        fn bytes(&self) -> Vec<u8> {
            let table_row = self.size[0] as usize * self.bpp;
            let pitch = table_row.next_multiple_of(256);
            let mut result = Vec::with_capacity(table_row * self.size[1] as usize);
            unsafe {
                let mut pointer = ptr::null_mut();
                self.resource.Map(0, None, Some(&mut pointer)).unwrap();
                for index in 0..self.size[1] as usize {
                    result.extend_from_slice(slice::from_raw_parts(
                        pointer.cast::<u8>().add(index * pitch),
                        table_row,
                    ));
                }
                self.resource.Unmap(0, None);
            }
            result
        }

        pub fn u32_words(&self) -> Vec<u32> {
            self.bytes()
                .chunks_exact(4)
                .map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap()))
                .collect()
        }

        pub fn u16_words(&self) -> Vec<u16> {
            self.bytes()
                .chunks_exact(2)
                .map(|chunk| u16::from_le_bytes(chunk.try_into().unwrap()))
                .collect()
        }
    }

    pub(in super::super) fn r11g11b10_power(exponent: u32) -> u32 {
        ((exponent + 15) << 6) | ((exponent + 15) << 17) | ((exponent + 15) << 27)
    }

    struct EnergyTextures {
        samples: ID3D12Resource,
        rays: ID3D12Resource,
        material: ID3D12Resource,
        exposure: ID3D12Resource,
        targets: [ID3D12Resource; 2],
        extent: [u32; 2],
    }

    const SENTINEL: u32 = 0xdeadbeef;
    const UAV: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

    impl EnergyTextures {
        fn make(
            test_setup: &mut Fixture,
            exponents: &[u32],
            rays: &[u32],
            roughness: &[f32],
        ) -> Self {
            let extent = [exponents.len() as u32, 1];
            let samples = test_setup.texture(
                extent,
                DXGI_FORMAT_R11G11B10_FLOAT,
                4,
                &bytes_u32(exponents.iter().copied().map(r11g11b10_power)),
                READ,
                false,
            );
            let ray_texture = test_setup.texture(
                extent,
                DXGI_FORMAT_R32_UINT,
                4,
                &bytes_u32(rays.iter().copied()),
                READ,
                false,
            );
            let material = test_setup.texture(
                extent,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                16,
                &bytes_u32(roughness.iter().flat_map(|&this_roughness| {
                    [1.0f32, 251.0 / 255.0, 127.0 / 255.0, this_roughness].map(f32::to_bits)
                })),
                READ,
                false,
            );
            let exposure = test_setup.texture(
                [1, 1],
                DXGI_FORMAT_R32_FLOAT,
                4,
                &1.0f32.to_le_bytes(),
                READ,
                false,
            );
            let targets = array::from_fn(|_| {
                test_setup.texture(
                    extent,
                    DXGI_FORMAT_R32_UINT,
                    4,
                    &bytes_u32(iter::repeat_n(SENTINEL, exponents.len())),
                    UAV,
                    true,
                )
            });
            Self {
                samples,
                rays: ray_texture,
                material,
                exposure,
                targets,
                extent,
            }
        }

        fn dispatch(
            &self,
            test_setup: &mut Fixture,
            pass: &ComputePass,
            frame: [f32; 3],
            force_unit_factor: f32,
        ) {
            self.dispatch_with(
                test_setup,
                pass,
                Params {
                    scales: Constants::Cpu([1.0, 1.0]),
                    frame: Constants::Cpu(frame),
                    keep_mask: 0x444,
                    force_unit_factor,
                    tint: 1.0,
                },
            );
        }

        fn inputs(&self) -> Inputs<'_> {
            Inputs {
                samples: &self.samples,
                rays: &self.rays,
                ray_grid: self.extent,
                material: &self.material,
                material_srv: None,
                exposure: &self.exposure,
                exposure_srv: None,
            }
        }

        fn dispatch_with(
            &self,
            test_setup: &mut Fixture,
            pass: &ComputePass,
            parameters: Params<'_>,
        ) {
            let target_views = self.targets.each_ref().map(packed);
            let (reads, writes, data_words) =
                bindings(self.inputs(), target_views, self.extent, parameters).unwrap();
            test_setup.dispatch(
                pass,
                &reads,
                &writes,
                &data_words,
                groups(self.extent, 16),
                OutputState::Uav,
            );
        }

        fn read(&self, test_setup: &Fixture) -> [Readback; 2] {
            self.targets
                .each_ref()
                .map(|target| test_setup.read(target, 4, UAV))
        }
    }

    fn red(data_word: u32) -> f32 {
        (data_word & 0x1ff) as f32 * 2.0f32.powi((data_word >> 27) as i32 - 24)
    }

    fn shuffle(mut x: u32) -> u32 {
        x = (x ^ (x >> 16)).wrapping_mul(0x7feb352d);
        x = (x ^ (x >> 15)).wrapping_mul(0x846ca68b);
        x ^ (x >> 16)
    }

    fn two_stage(values: &[f32], s1: f32, s2: f32, samples: usize) -> Vec<f32> {
        let w1 = |x: f32| 1.0 / (1.0 + s1 * x);
        let mut mean_w1 = Vec::new();
        let mut w2 = Vec::new();
        for (index, &center) in values.iter().enumerate() {
            let random_seed = shuffle((index as u32 * 1973) ^ 17);
            let begin = random_seed % 81;
            let stride = 11 + 3 * ((random_seed >> 8) & 15);
            let neighbors = (0..81)
                .map(|step| (begin + step * stride) % 81)
                .filter(|&tap| (36..45).contains(&tap) && tap != 40)
                .filter_map(|tap| values.get((index as isize + tap as isize - 40) as usize))
                .copied()
                .take(samples - 1);
            let window: Vec<_> = iter::once(center).chain(neighbors).collect();
            let total_w1: f32 = window.iter().map(|&this_window| w1(this_window)).sum();
            let weighted = window
                .iter()
                .map(|&this_window| this_window * w1(this_window))
                .sum::<f32>()
                / total_w1;
            mean_w1.push(total_w1 / window.len() as f32);
            w2.push(1.0 / (1.0 + s2 * weighted));
        }
        values
            .iter()
            .enumerate()
            .map(|(index, &luma)| {
                let window = &w2[index.saturating_sub(4)..(index + 5).min(w2.len())];
                let mean_w2 = window.iter().sum::<f32>() / window.len() as f32;
                luma * (w1(luma) / mean_w1[index]) * (w2[index] / mean_w2)
            })
            .collect()
    }

    #[test]
    fn rrraw_energy_two_stage_numerics_and_unit_factor_control() {
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, PACKING, SOURCE);
        let powers = [0, 0, 3, 0, 1, 2, 0, 3, 0];
        let frame = [0.7, 0.2, 2.0];
        let rays = [0x80000000; 9];
        let roughness = [0.5; 9];
        let test_setup = EnergyTextures::make(&mut this_fixture, &powers, &rays, &roughness);
        test_setup.dispatch(&mut this_fixture, &pass, frame, 0.0);
        let got = test_setup.read(&this_fixture);
        test_setup.dispatch(&mut this_fixture, &pass, frame, 1.0);
        let control = test_setup.read(&this_fixture);
        let flat = EnergyTextures::make(&mut this_fixture, &[3; 9], &rays, &roughness);
        flat.dispatch(&mut this_fixture, &pass, frame, 0.0);
        let uniform = flat.read(&this_fixture);
        this_fixture.run();

        let initial = powers.map(|power| (1u32 << power) as f32);
        let oracle = two_stage(&initial, frame[0], frame[1], 3);
        let mean = |pixels: &[f32]| pixels.iter().sum::<f32>() / pixels.len() as f32;
        let check = |data_words: &[u32]| {
            let pixels: Vec<_> = data_words.iter().copied().map(red).collect();
            (mean(&pixels) - mean(&oracle)).abs() < 0.01
                && data_words.iter().zip(pixels).zip(&oracle).all(
                    |((&data_word, actual), expected)| {
                        let unit = 2.0f32.powi((data_word >> 27) as i32 - 24);
                        (actual - expected).abs() <= unit
                    },
                )
        };
        let data_words = got[0].u32_words();
        assert!(
            check(&data_words),
            "GPU {:?}, oracle {oracle:?}",
            data_words.iter().copied().map(red).collect::<Vec<_>>()
        );
        assert_eq!(got[1].u32_words(), data_words);
        let unweighted = control[0].u32_words();
        assert_eq!(
            unweighted.iter().copied().map(red).collect::<Vec<_>>(),
            initial
        );
        assert!(!check(&unweighted));
        assert!(!check(&control[1].u32_words()));
        assert!(uniform.iter().all(|read| {
            read.u32_words()
                .into_iter()
                .all(|data_word| red(data_word) == 8.0)
        }));
        assert!((mean(&oracle) - mean(&two_stage(&initial, frame[0], 0.0, 3))).abs() > 0.01);
    }

    #[test]
    fn rrraw_energy_blends_toward_unit_factor() {
        let host = host::host().unwrap();
        let list = host.new_list().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let helpers = format!("#define RR_BLEND_UNIT 1\n{PACKING}");
        let control_source = SOURCE.replace(
            "return factor * (1.0 - unit_factor_blend) + unit_factor_blend;",
            "return factor;",
        );
        assert_ne!(SOURCE, control_source);
        let control = on_device_result.pass(ROOT, &helpers, &control_source);
        let test_setup = EnergyTextures::make(&mut on_device_result, &[0], &[0x80000000], &[0.5]);
        let parameters = |force_unit_factor, fallback| Params {
            scales: Constants::Cpu([1.0, 2.0]),
            frame: Constants::Cpu([0.7, if fallback { 0.0 } else { 0.2 }, 2.0]),
            keep_mask: if fallback { 0x442 } else { 0x444 },
            force_unit_factor,
            tint: 1.0,
        };
        for invalid in [f32::NAN, f32::INFINITY, -0.25, 1.25] {
            assert_eq!(
                plan(
                    test_setup.inputs(),
                    test_setup.targets.each_ref().map(packed),
                    test_setup.extent,
                    parameters(invalid, false),
                    None
                )
                .err(),
                Some("raw reflection unit-factor blend must be finite and in 0.0..=1.0"),
            );
        }
        let upload = mem::replace(&mut on_device_result.list, list.list.clone());
        let mut results = Vec::new();
        for fallback in [false, true] {
            for (blend, expected) in [(0.0, 0x8c020100), (0.25, 0x870381c0), (1.0, 0x84020100)] {
                plan(
                    test_setup.inputs(),
                    test_setup.targets.each_ref().map(packed),
                    test_setup.extent,
                    parameters(blend, fallback),
                    None,
                )
                .unwrap()
                .record(&list);
                results.push((test_setup.read(&on_device_result), expected));
            }
        }
        test_setup.dispatch_with(&mut on_device_result, &control, parameters(0.25, false));
        let ignored_blend = test_setup.read(&on_device_result);
        on_device_result.run_lists(&[&upload, &on_device_result.list]);
        for (reads, expected) in results {
            assert!(reads.iter().all(|read| read.u32_words() == [expected]));
        }
        assert!(
            ignored_blend
                .iter()
                .all(|read| read.u32_words() == [0x8c020100])
        );
    }

    #[test]
    fn rrraw_energy_tints_red_at_the_requested_scale() {
        let mut this_fixture = Fixture::new();
        let pass = this_fixture.pass(ROOT, PACKING, SOURCE);
        let legacy_source = SOURCE.replace("rgb.r * tint_scale(flags)", "rgb.r * 1.3");
        assert_ne!(SOURCE, legacy_source);
        let legacy = this_fixture.pass(ROOT, PACKING, &legacy_source);
        let test_setup = EnergyTextures::make(&mut this_fixture, &[0], &[0x80000000], &[0.5]);
        let parameters = |tint| Params {
            scales: Constants::Cpu([1.0, 1.0]),
            frame: Constants::Cpu([0.7, 0.2, 2.0]),
            keep_mask: 0x444,
            force_unit_factor: 0.0,
            tint,
        };
        for invalid in [f32::NAN, f32::NEG_INFINITY, 0.99, 1.31] {
            assert_eq!(
                plan(
                    test_setup.inputs(),
                    test_setup.targets.each_ref().map(packed),
                    test_setup.extent,
                    parameters(invalid),
                    None
                )
                .err(),
                Some("raw reflection tint must be finite and in 1.0..=1.3"),
            );
        }
        let mut results = Vec::new();
        for (pass, factor, expected) in [
            (&pass, 1.0, 0x84020100),
            (&pass, 1.125, 0x84020120),
            (&pass, 1.3, 0x8402014d),
            (&legacy, 1.0, 0x84020100),
            (&legacy, 1.125, 0x8402014d),
        ] {
            test_setup.dispatch_with(&mut this_fixture, pass, parameters(factor));
            results.push((test_setup.read(&this_fixture), expected));
        }
        this_fixture.run();
        for (reads, expected) in results {
            assert!(reads.iter().all(|read| read.u32_words() == [expected]));
        }
    }

    #[test]
    fn rrraw_energy_store_coverage_and_early_return_control() {
        let mut test_setup = Fixture::new();
        let pass = test_setup.pass(ROOT, PACKING, SOURCE);
        let original_early_return = SOURCE.replacen(
            "if (tile_has_traced == 0u || !valid_params || force_unit_factor) {",
            "if (tile_has_traced == 0u) return;\n    if (!valid_params || force_unit_factor) {",
            1,
        );
        assert_ne!(original_early_return, SOURCE);
        let control = test_setup.pass(ROOT, PACKING, &original_early_return);
        let mut rays = [u32::MAX; 34];
        rays[0] = 0x80000000;
        rays[1] = 0x80000000;
        rays[2] = 0xa0000000;
        let mut roughness = [0.5; 34];
        roughness[1] = f32::NAN;
        let mut samples = [1; 34];
        samples[17] = 16;
        let active = EnergyTextures::make(&mut test_setup, &samples, &rays, &roughness);
        active.dispatch(&mut test_setup, &pass, [0.7, 0.2, 2.0], 0.0);
        let active_result = active.read(&test_setup);
        let invalid = EnergyTextures::make(&mut test_setup, &samples, &rays, &roughness);
        invalid.dispatch(&mut test_setup, &pass, [0.7, 0.0, 2.0], 0.0);
        let invalid_result = invalid.read(&test_setup);
        let missing = EnergyTextures::make(&mut test_setup, &[1; 34], &rays, &roughness);
        missing.dispatch(&mut test_setup, &control, [0.7, 0.2, 2.0], 0.0);
        let missing_result = missing.read(&test_setup);
        test_setup.run();
        for read in active_result.into_iter().chain(invalid_result) {
            let data_words = read.u32_words();
            assert!(!data_words.contains(&SENTINEL));
            assert_eq!(red(data_words[1]), 2.0);
            assert_eq!(red(data_words[2]), 0.0);
            assert_eq!(red(data_words[16]), 2.0);
            assert_eq!(data_words[17], u32::MAX);
        }
        for read in missing_result {
            let data_words = read.u32_words();
            assert_eq!(data_words[16..], [SENTINEL; 18]);
        }
    }

    #[test]
    fn rrraw_rgb9e5_title_words_round_trip_and_carry_control() {
        const SHADER: &str = r#"
Texture2D<float4> colors : register(t0);
RWTexture2D<uint> packed : register(u0);
RWTexture2D<uint> round_trip : register(u1);
[RootSignature(RS)]
[numthreads(8, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint width, height;
    colors.GetDimensions(width, height);
    if (id.x >= width) return;
    uint word = pack_title_rgb9e5(colors[id.xy].rgb);
    packed[id.xy] = word;
    uint3 mantissas = (word >> uint3(0, 9, 18)) & 511u;
    float scale = asfloat((103u + (word >> 27u)) << 23u);
    round_trip[id.xy] = pack_title_rgb9e5(float3(mantissas) * scale);
}
"#;
        let vectors: [([f32; 4], u32); 8] = [
            ([0.0, -0.0, -1.0, 0.0], 0),
            ([2.0f32.powi(-25), 3.0 * 2.0f32.powi(-25), 0.0, 0.0], 0x400),
            ([1.0, 0.5, 0.25, 0.0], 0x81010100),
            ([1.0 + 0.5 / 256.0, 0.5, 0.25, 0.0], 0x81010100),
            ([511.5 / 256.0, 0.5, 0.25, 0.0], 0x88808100),
            ([65408.0, 32768.0, 16384.0, 0.0], 0xfa0201ff),
            ([f32::INFINITY, 65536.0, 65408.0, 0.0], u32::MAX),
            ([f32::NAN, 0.0, f32::NEG_INFINITY, 0.0], 0),
        ];
        let size = [vectors.len() as u32, 1];
        let mut test_setup = Fixture::new();
        let root = "RootConstants(num32BitConstants=1, b0), DescriptorTable(SRV(t0), UAV(u0, numDescriptors=2))";
        let pass = test_setup.pass(root, PACKING, SHADER);
        let no_carry =
            test_setup.pass(root, &PACKING.replace("0x07804000u", "0x07800000u"), SHADER);
        let input = test_setup.texture(
            size,
            DXGI_FORMAT_R32G32B32A32_FLOAT,
            16,
            &bytes_u32(
                vectors
                    .into_iter()
                    .flat_map(|(rgba, _)| rgba.map(f32::to_bits)),
            ),
            READ,
            false,
        );
        let outputs = array::from_fn(|_| {
            test_setup.texture(
                size,
                DXGI_FORMAT_R32_UINT,
                4,
                &bytes_u32([SENTINEL; 8]),
                UAV,
                true,
            )
        });
        let writes = packed_outputs(outputs.each_ref().map(packed), size).unwrap();
        let reads = [ReadView::texture(&input, DXGI_FORMAT_R32G32B32A32_FLOAT)];
        test_setup.dispatch(
            &pass,
            &reads,
            &writes,
            &[0],
            groups(size, 8),
            OutputState::Uav,
        );
        let result = outputs.each_ref().map(|item| test_setup.read(item, 4, UAV));
        test_setup.dispatch(
            &no_carry,
            &reads,
            &writes,
            &[0],
            groups(size, 8),
            OutputState::Uav,
        );
        let control = test_setup.read(&outputs[0], 4, UAV);
        test_setup.run();
        let title_words = vectors.map(|(_, data_word)| data_word);
        assert!(
            result
                .iter()
                .all(|this_result| this_result.u32_words() == title_words)
        );
        assert_ne!(control.u32_words()[4], title_words[4]);
    }

    #[test]
    fn rrraw_energy_word_counts_both_nan_signs_and_rejects_non_uint_host_view() {
        let mut test_setup = Fixture::new();
        let helpers = format!("#define RR_COUNT_WORDS 1\n{PACKING}");
        let pass = test_setup.pass(COUNTS_ROOT, &helpers, SOURCE);
        let control_source = SOURCE.replace("own_word & 0x7fffffffu", "own_word & 0xffffffffu");
        assert_ne!(control_source, SOURCE);
        let control = test_setup.pass(COUNTS_ROOT, &helpers, &control_source);
        let mut rays = [0x80000000; 18];
        rays[0] = 0xffffffff;
        rays[1] = 0x7fc00000;
        rays[15] = 0xffc00000;
        rays[16] = 0xffffffff;
        rays[17] = 0xffc00001;
        let textures = EnergyTextures::make(&mut test_setup, &[0; 18], &rays, &[0.5; 18]);
        let targets = textures.targets.each_ref().map(packed);
        let invalid = PackedTarget {
            resource: targets[0].resource,
            format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        };
        assert!(packed_outputs([invalid, targets[1]], textures.extent).is_err());
        let settings = Params {
            scales: Constants::Cpu([1.0, 1.0]),
            frame: Constants::Cpu([0.7, 0.2, 2.0]),
            keep_mask: 0x444,
            force_unit_factor: 0.0,
            tint: 1.0,
        };
        let inputs = Inputs {
            samples: &textures.samples,
            rays: &textures.rays,
            ray_grid: textures.extent,
            material: &textures.material,
            material_srv: None,
            exposure: &textures.exposure,
            exposure_srv: None,
        };
        let (reads, [first, second], data_words) =
            bindings(inputs, targets, textures.extent, settings).unwrap();
        let groups = groups(textures.extent, 16);
        let counters = WordBuffers::new(&test_setup.device, groups).unwrap();
        test_setup.dispatch(
            &pass,
            &reads,
            &[first, second, counters.view()],
            &data_words,
            groups,
            OutputState::Uav,
        );
        counters.copy(&test_setup.list);
        let [first, second] = packed_outputs(targets, textures.extent).unwrap();
        let control_counters = WordBuffers::new(&test_setup.device, groups).unwrap();
        test_setup.dispatch(
            &control,
            &reads,
            &[first, second, control_counters.view()],
            &data_words,
            groups,
            OutputState::Uav,
        );
        control_counters.copy(&test_setup.list);
        test_setup.run();
        let counts = read_counts(&counters.readback, counters.count, 47).unwrap();
        assert_eq!(
            (counts.serial, counts.sentinel, counts.canon_nan),
            (47, 2, 2)
        );
        let broken = read_counts(&control_counters.readback, control_counters.count, 47).unwrap();
        assert_eq!((broken.sentinel, broken.canon_nan), (2, 1));
    }

    #[test]
    fn rrraw_energy_half_grid_uses_active_extent_and_derived_rate() {
        let mut test_setup = Fixture::new();
        let pass = test_setup.pass(ROOT, PACKING, SOURCE);
        let textures = EnergyTextures::make(&mut test_setup, &[0; 5], &[0x80000000; 5], &[0.5; 5]);
        let owners = test_setup.texture(
            [5, 1],
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0x80000000, 0xa0000000, 0x80000000, 0xa0000000, 0xa0000000]),
            READ,
            false,
        );
        let inputs = |ray_grid| Inputs {
            samples: &textures.samples,
            rays: &owners,
            ray_grid,
            material: &textures.material,
            material_srv: None,
            exposure: &textures.exposure,
            exposure_srv: None,
        };
        let parameters = || Params {
            scales: Constants::Cpu([1.0, 1.0]),
            frame: Constants::Cpu([0.7, 0.0, 2.0]),
            keep_mask: 1,
            force_unit_factor: 0.0,
            tint: 1.0,
        };
        let targets = textures.targets.each_ref().map(packed);
        let run = |test_setup: &mut Fixture, grid| {
            let (reads, writes, data_words) =
                bindings(inputs(grid), targets, textures.extent, parameters()).unwrap();
            test_setup.dispatch(
                &pass,
                &reads,
                &writes,
                &data_words,
                [1, 1],
                OutputState::Uav,
            );
            test_setup.read(&textures.targets[0], 4, UAV)
        };
        assert!(bindings(inputs([4, 1]), targets, textures.extent, parameters()).is_err());
        let half = run(&mut test_setup, [3, 1]);
        let wrong = run(&mut test_setup, [5, 1]);
        test_setup.run();
        assert_eq!(
            half.u32_words().into_iter().map(red).collect::<Vec<_>>(),
            [4.0, 4.0, 0.0, 0.0, 4.0]
        );
        assert_eq!(
            wrong.u32_words().into_iter().map(red).collect::<Vec<_>>(),
            [4.0, 0.0, 4.0, 0.0, 0.0]
        );
    }

    #[test]
    fn rrraw_opaque_material_uses_title_low_x() {
        let mut test_setup = Fixture::new();
        let helpers = SOURCE.split("[RootSignature(RS)]").next().unwrap();
        let source = r#"
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint3 b = uint3(saturate(material[id.xy].rgb) * 255.0 + 0.5);
    uint word = b.r | (b.g << 8u) | (b.b << 16u);
    lit[id.xy] = pack_n10(decode_normal(word));
}
"#;
        let prefix = format!("{PACKING}\n{helpers}");
        let correct = test_setup.pass(ROOT, &prefix, source);
        let wrong_source = source.replace("decode_normal(word)", "decode_normal(word).yxz");
        let swapped = test_setup.pass(ROOT, &prefix, &wrong_source);
        let textures = EnergyTextures::make(&mut test_setup, &[0], &[0x80000000], &[0.5]);
        let reads = [
            ReadView::texture(&textures.samples, DXGI_FORMAT_R11G11B10_FLOAT),
            ReadView::texture(&textures.rays, DXGI_FORMAT_R32_UINT),
            ReadView::texture(&textures.material, DXGI_FORMAT_R32G32B32A32_FLOAT),
            ReadView::texture(&textures.exposure, DXGI_FORMAT_R32_FLOAT),
            ReadView::Raw(None),
            ReadView::Raw(None),
        ];
        let writes = packed_outputs(textures.targets.each_ref().map(packed), [1, 1]).unwrap();
        test_setup.dispatch(
            &correct,
            &reads,
            &writes,
            &[0; 12],
            [1, 1],
            OutputState::Uav,
        );
        let a = test_setup.read(&textures.targets[0], 4, UAV);
        test_setup.dispatch(
            &swapped,
            &reads,
            &writes,
            &[0; 12],
            [1, 1],
            OutputState::Uav,
        );
        let b = test_setup.read(&textures.targets[0], 4, UAV);
        test_setup.run();
        let signed = |w: u32| ((w << 22) as i32) >> 22;
        let decode = |w| [signed(w), signed(w >> 10)];
        let [x, y] = decode(a.u32_words()[0]);
        assert!(x > 350 && y.abs() < 2);
        assert_eq!(decode(b.u32_words()[0]), [y, x]);
    }

    #[test]
    fn rrraw_dispatch_preflight_refuses_aliases_and_releases_unrecorded_reservations() {
        let mut test_setup = Fixture::new();
        let pass = test_setup.pass(ROOT, PACKING, SOURCE);
        let tex = test_setup.texture(
            [1, 1],
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([SENTINEL]),
            UAV,
            true,
        );
        let prepared = [WriteView::texture(&tex, [1, 1], DXGI_FORMAT_R32_UINT).unwrap()];
        let consumed = || {
            test_setup
                .ring
                .free
                .lock()
                .unwrap()
                .1
                .iter()
                .filter(|&&free| !free)
                .count()
        };
        let reserved = pass.reserve(&[], &prepared).unwrap();
        assert_eq!(consumed(), 1);
        assert!(
            pass.reserve(&[ReadView::texture(&tex, DXGI_FORMAT_R32_UINT)], &prepared)
                .is_err()
        );
        assert_eq!(consumed(), 1);
        drop(reserved);
        assert_eq!(consumed(), 0);
    }
}
