use super::cs_canon;
use crate::perf_flags;
use std::env;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use velo_shader::emit::SAMPLER_SPACE;

use velo_shader::emit::{
    FLAT_TABLE_SPACE, HostShader, MAX_STATIC_SRVS_PS, MAX_STATIC_UAVS, PROMO_CBV_SPACE, PromoCbv,
    ROOT_CBV_SPACE, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES, STATIC_VIEW_SPACE, StaticView,
    USER_DATA_SPACE,
};
use windows::Win32::Graphics::Direct3D12::*;

use super::host::{
    MAX_ROOT_SIGNATURE_DWORDS, RootDataStatic, descriptor_range_flags, root_descriptor_flags,
    root_signature_dwords,
};

pub(crate) const GFX_UNIFIED_ROOT_ENV: &str = "VELO_GFX_UNIFIED_ROOT";

pub(crate) const MS_USER_DATA_MAX: u32 = 4;
pub(crate) const VS_USER_DATA_MAX: u32 = 8;
pub(crate) const PS_USER_DATA_MAX: u32 = 8;

pub(crate) const PARAM_UP_USER_DATA: u32 = 0;
pub(crate) const PARAM_PS_USER_DATA: u32 = 1;
pub(crate) const PARAM_UP_TABLES: u32 = 2;
pub(crate) const PARAM_PS_TABLES: u32 = 3;
pub(crate) const PARAM_SHIFTS: u32 = 4;
pub(crate) const PARAM_STRIDES: u32 = 5;
pub(crate) const PARAM_UP_VIEWS: u32 = 6;

pub(crate) const MS_TITLE_VIEWS: [u8; 2] = [2, 3];
pub(crate) const VS_TITLE_VIEWS: [u8; 3] = [0, 2, 3];

const ROOT_VIEW_DWORDS: u32 = 2;
const TABLE_DWORDS: u32 = 1;

pub(crate) const MS_DWORDS: u32 = MS_USER_DATA_MAX
    + PS_USER_DATA_MAX
    + 2 * TABLE_DWORDS
    + 2 * ROOT_VIEW_DWORDS
    + MS_TITLE_VIEWS.len() as u32 * ROOT_VIEW_DWORDS;
pub(crate) const VS_DWORDS: u32 = VS_USER_DATA_MAX
    + PS_USER_DATA_MAX
    + 2 * TABLE_DWORDS
    + 2 * ROOT_VIEW_DWORDS
    + VS_TITLE_VIEWS.len() as u32 * ROOT_VIEW_DWORDS;
pub(crate) const MS_PARAMS: u32 = PARAM_UP_VIEWS + MS_TITLE_VIEWS.len() as u32;
pub(crate) const VS_PARAMS: u32 = PARAM_UP_VIEWS + VS_TITLE_VIEWS.len() as u32;

const _: () = assert!(MS_DWORDS == 22 && MS_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS);
const _: () = assert!(VS_DWORDS == 28 && VS_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS);
const _: () = assert!(MS_PARAMS == 8 && VS_PARAMS == 9);

pub(crate) const PS_S23_USER_DATA_MAX: u32 = 4;
pub(crate) const PS_S23_PROMO_SLOTS: u32 = 4;
pub(crate) const MS_S23_FLAT_SLOTS: u32 = 3;
pub(crate) const VS_S23_FLAT_SLOTS: u32 = 2;

pub(crate) const MS_S23_DWORDS: u32 = MS_USER_DATA_MAX
    + PS_S23_USER_DATA_MAX
    + 2 * TABLE_DWORDS
    + 2 * ROOT_VIEW_DWORDS
    + MS_TITLE_VIEWS.len() as u32 * ROOT_VIEW_DWORDS
    + (MS_S23_FLAT_SLOTS + PS_S23_PROMO_SLOTS) * ROOT_VIEW_DWORDS
    + TABLE_DWORDS;
pub(crate) const VS_S23_DWORDS: u32 = VS_USER_DATA_MAX
    + PS_S23_USER_DATA_MAX
    + 2 * TABLE_DWORDS
    + 2 * ROOT_VIEW_DWORDS
    + VS_TITLE_VIEWS.len() as u32 * ROOT_VIEW_DWORDS
    + (VS_S23_FLAT_SLOTS + PS_S23_PROMO_SLOTS) * ROOT_VIEW_DWORDS
    + TABLE_DWORDS;
pub(crate) const MS_S23_PARAMS: u32 = MS_PARAMS + MS_S23_FLAT_SLOTS + PS_S23_PROMO_SLOTS + 1;
pub(crate) const VS_S23_PARAMS: u32 = VS_PARAMS + VS_S23_FLAT_SLOTS + PS_S23_PROMO_SLOTS + 1;

const _: () = assert!(MS_S23_DWORDS == 33 && MS_S23_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS);
const _: () = assert!(VS_S23_DWORDS == 37 && VS_S23_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS);
const _: () = assert!(MS_S23_PARAMS == 16 && VS_S23_PARAMS == 16);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GfxCanonKind {
    Mesh,
    Vertex,
    MeshS23,
    VertexS23,
}

impl GfxCanonKind {
    pub(crate) const fn mesh(self) -> bool {
        match self {
            GfxCanonKind::Mesh | GfxCanonKind::MeshS23 => true,
            GfxCanonKind::Vertex | GfxCanonKind::VertexS23 => false,
        }
    }

    pub(crate) const fn s23(self) -> bool {
        match self {
            GfxCanonKind::MeshS23 | GfxCanonKind::VertexS23 => true,
            GfxCanonKind::Mesh | GfxCanonKind::Vertex => false,
        }
    }

    pub(crate) const fn with_ps_s23(self, ps_s23_active: bool) -> Self {
        match (self.mesh(), ps_s23_active) {
            (true, false) => GfxCanonKind::Mesh,
            (false, false) => GfxCanonKind::Vertex,
            (true, true) => GfxCanonKind::MeshS23,
            (false, true) => GfxCanonKind::VertexS23,
        }
    }

    const fn upstream(self) -> D3D12_SHADER_VISIBILITY {
        if self.mesh() {
            D3D12_SHADER_VISIBILITY_MESH
        } else {
            D3D12_SHADER_VISIBILITY_VERTEX
        }
    }

    pub(crate) const fn user_data_max(self) -> u32 {
        if self.mesh() {
            MS_USER_DATA_MAX
        } else {
            VS_USER_DATA_MAX
        }
    }

    pub(crate) const fn ps_user_data_max(self) -> u32 {
        if self.s23() {
            PS_S23_USER_DATA_MAX
        } else {
            PS_USER_DATA_MAX
        }
    }

    pub(crate) const fn title_views(self) -> &'static [u8] {
        if self.mesh() {
            &MS_TITLE_VIEWS
        } else {
            &VS_TITLE_VIEWS
        }
    }

    pub(crate) const fn ps_flat_slots(self) -> u32 {
        match self {
            GfxCanonKind::MeshS23 => MS_S23_FLAT_SLOTS,
            GfxCanonKind::VertexS23 => VS_S23_FLAT_SLOTS,
            GfxCanonKind::Mesh | GfxCanonKind::Vertex => 0,
        }
    }

    pub(crate) const fn ps_promo_slots(self) -> u32 {
        if self.s23() { PS_S23_PROMO_SLOTS } else { 0 }
    }

    pub(crate) const fn ps_flat_base(self) -> u32 {
        PARAM_UP_VIEWS + self.title_views().len() as u32
    }

    pub(crate) const fn ps_promo_base(self) -> u32 {
        self.ps_flat_base() + self.ps_flat_slots()
    }

    pub(crate) const fn ps_cbv_params(self) -> Range<u32> {
        self.ps_flat_base()..self.ps_promo_base() + self.ps_promo_slots()
    }

    pub(crate) const fn ps_static_views_param(self) -> Option<u32> {
        if self.s23() {
            Some(self.ps_promo_base() + self.ps_promo_slots())
        } else {
            None
        }
    }

    pub(crate) const fn params(self) -> u32 {
        self.ps_promo_base() + self.ps_promo_slots() + if self.s23() { 1 } else { 0 }
    }

    pub(crate) const fn dwords(self) -> u32 {
        match self {
            GfxCanonKind::Mesh => MS_DWORDS,
            GfxCanonKind::Vertex => VS_DWORDS,
            GfxCanonKind::MeshS23 => MS_S23_DWORDS,
            GfxCanonKind::VertexS23 => VS_S23_DWORDS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum GfxCanonRefusal {
    Stages,
    LocalSamplers,
    RootCbv,
    FlatCbv,
    PromoCbv,
    StaticViews,
    RootUav,
    UserData,
    RootSrv,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MappedStage {
    pub(crate) user_data: Option<(u32, u32)>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    pub(crate) flat_tables: Vec<(u8, u32)>,
    pub(crate) promo_cbvs: Vec<(PromoCbv, u32)>,
    pub(crate) static_views: Vec<StaticView>,
    pub(crate) static_views_param: Option<u32>,
    pub(crate) unused_cbv_params: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MappedGfxCanon {
    pub(crate) kind: GfxCanonKind,
    pub(crate) stages: Vec<MappedStage>,
}

pub(crate) fn unified_root() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = unified_root_from(env::var(GFX_UNIFIED_ROOT_ENV).ok().as_deref());
        tracing::info!(on, "perf: canonical graphics root ({GFX_UNIFIED_ROOT_ENV})");
        on
    })
}

fn unified_root_from(contents: Option<&str>) -> bool {
    !contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

fn stats() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    perf_flags::env_bool_default_off(
        &ENABLED,
        "VELO_GFX_ROOT_STATS",
        "graphics root argument counters",
    )
}

static COUNTERS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub(crate) fn root_set(previous: usize, heaps_reset: bool, canonical: bool) {
    if stats() {
        let reason = if heaps_reset {
            0
        } else if previous == 0 {
            1
        } else {
            2
        };
        COUNTERS[reason].fetch_add(1, Relaxed);
        if canonical {
            COUNTERS[3].fetch_add(1, Relaxed);
        }
    }
}

pub(crate) fn cbv_sent() {
    if stats() {
        COUNTERS[4].fetch_add(1, Relaxed);
    }
}

pub(crate) fn unused_skipped(total: usize) {
    if stats() {
        COUNTERS[5].fetch_add(total as u64, Relaxed);
    }
}

pub(crate) fn report() {
    if stats() {
        let [
            heaps_reset,
            first,
            transitions,
            canonical,
            cbv_sends,
            unused_skips,
        ] = COUNTERS.each_ref().map(|item| item.swap(0, Relaxed));
        tracing::info!(
            heaps_reset,
            first,
            transitions,
            canonical,
            cbv_sends,
            unused_skips,
            "graphics root argument edges"
        );
    }
}

fn kind_of(stages: &[(&HostShader, D3D12_SHADER_VISIBILITY, bool)]) -> Option<GfxCanonKind> {
    let category = match stages.first()?.1 {
        D3D12_SHADER_VISIBILITY_MESH => GfxCanonKind::Mesh,
        D3D12_SHADER_VISIBILITY_VERTEX => GfxCanonKind::Vertex,
        _ => return None,
    };
    match stages {
        [_] => Some(category),
        [_, (_, D3D12_SHADER_VISIBILITY_PIXEL, _)] => Some(category),
        _ => None,
    }
}

pub(crate) fn try_map(
    stages: &[(&HostShader, D3D12_SHADER_VISIBILITY, bool)],
    ps_s23_active: bool,
) -> Result<MappedGfxCanon, GfxCanonRefusal> {
    let category = kind_of(stages)
        .ok_or(GfxCanonRefusal::Stages)?
        .with_ps_s23(ps_s23_active);
    let mut mapped = stages
        .iter()
        .map(|&(item, visibility, replaced)| map_stage(category, visibility, item, replaced))
        .collect::<Result<Vec<_>, _>>()?;
    let unused = unused_cbv_params(category, &mapped);
    if let Some(latest) = mapped.last_mut() {
        latest.unused_cbv_params = unused;
    }
    Ok(MappedGfxCanon {
        kind: category,
        stages: mapped,
    })
}

fn unused_cbv_params(category: GfxCanonKind, stages: &[MappedStage]) -> Vec<u32> {
    category
        .ps_cbv_params()
        .filter(|&parameter| {
            !stages.iter().any(|stage| {
                stage.flat_tables.iter().any(|&(_, item)| item == parameter)
                    || stage.promo_cbvs.iter().any(|&(_, item)| item == parameter)
            })
        })
        .collect()
}

fn map_stage(
    category: GfxCanonKind,
    visibility: D3D12_SHADER_VISIBILITY,
    host_shader: &HostShader,
    replaced: bool,
) -> Result<MappedStage, GfxCanonRefusal> {
    let pixel = visibility == D3D12_SHADER_VISIBILITY_PIXEL;
    if !cs_canon::global_title_eligible(host_shader, replaced) {
        return Err(GfxCanonRefusal::LocalSamplers);
    }
    if !host_shader.root_cbvs.is_empty() {
        return Err(GfxCanonRefusal::RootCbv);
    }
    let (flat_slots, promo_slots) = if pixel {
        (category.ps_flat_slots(), category.ps_promo_slots())
    } else {
        (0, 0)
    };
    if host_shader
        .flat_tables
        .iter()
        .any(|&(slot, _)| u32::from(slot) >= flat_slots)
    {
        return Err(GfxCanonRefusal::FlatCbv);
    }
    let (static_views, static_views_parameter) = if !host_shader.static_views.is_empty() {
        let Some(parameter) = pixel.then(|| category.ps_static_views_param()).flatten() else {
            return Err(GfxCanonRefusal::StaticViews);
        };
        if host_shader.static_views.iter().any(|static_view| {
            usize::from(static_view.reg)
                >= if static_view.uav {
                    MAX_STATIC_UAVS
                } else {
                    MAX_STATIC_SRVS_PS
                }
        }) {
            return Err(GfxCanonRefusal::StaticViews);
        }
        (host_shader.static_views.clone(), Some(parameter))
    } else {
        (Vec::new(), None)
    };
    if host_shader.promo_cbvs.len() > promo_slots as usize
        || host_shader
            .promo_cbvs
            .iter()
            .any(|promo_cbv| u32::from(promo_cbv.reg) >= promo_slots)
    {
        return Err(GfxCanonRefusal::PromoCbv);
    }
    if !host_shader.root_uavs.is_empty() {
        return Err(GfxCanonRefusal::RootUav);
    }
    let dwords = host_shader.user_data_dwords();
    let dwords_maximum = if pixel {
        category.ps_user_data_max()
    } else {
        category.user_data_max()
    };
    if dwords > dwords_maximum {
        return Err(GfxCanonRefusal::UserData);
    }
    let root_srvs = host_shader
        .root_srvs
        .iter()
        .map(|&slot| {
            srv_param(category, pixel, slot)
                .map(|parameter| (slot, parameter))
                .ok_or(GfxCanonRefusal::RootSrv)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let user_data = (dwords > 0).then_some((
        if pixel {
            PARAM_PS_USER_DATA
        } else {
            PARAM_UP_USER_DATA
        },
        dwords,
    ));
    let flat_tables = host_shader
        .flat_tables
        .iter()
        .map(|&(slot, _)| (slot, category.ps_flat_base() + u32::from(slot)))
        .collect();
    let promo_cbvs = host_shader
        .promo_cbvs
        .iter()
        .map(|&cbv| (cbv, category.ps_promo_base() + u32::from(cbv.reg)))
        .collect();
    Ok(MappedStage {
        user_data,
        root_srvs,
        flat_tables,
        promo_cbvs,
        static_views,
        static_views_param: static_views_parameter,
        unused_cbv_params: Vec::new(),
    })
}

fn srv_param(category: GfxCanonKind, pixel: bool, slot: u8) -> Option<u32> {
    match slot {
        SLOT_TABLES if pixel => Some(PARAM_PS_TABLES),
        SLOT_TABLES => Some(PARAM_UP_TABLES),
        SLOT_SHIFTS => Some(PARAM_SHIFTS),
        SLOT_STRIDES => Some(PARAM_STRIDES),
        _ if pixel => None,
        _ => category
            .title_views()
            .iter()
            .position(|&item| item == slot)
            .map(|item| PARAM_UP_VIEWS + item as u32),
    }
}

fn push_constants(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    dwords: u32,
    visibility: D3D12_SHADER_VISIBILITY,
) {
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: USER_DATA_SPACE,
                Num32BitValues: dwords,
            },
        },
        ShaderVisibility: visibility,
    });
}

fn push_tables(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    spans: &mut Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    visibility: D3D12_SHADER_VISIBILITY,
    root_mode: RootDataStatic,
) {
    spans.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: u32::from(SLOT_TABLES),
        RegisterSpace: ROOT_CBV_SPACE,
        Flags: descriptor_range_flags(false, SLOT_TABLES, root_mode),
        OffsetInDescriptorsFromTableStart: 0,
    }));
    let span: *const D3D12_DESCRIPTOR_RANGE1 = &**spans.last().expect("just pushed");
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: 1,
                pDescriptorRanges: span,
            },
        },
        ShaderVisibility: visibility,
    });
}

fn push_root_srv(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    slot: u8,
    visibility: D3D12_SHADER_VISIBILITY,
    root_mode: RootDataStatic,
) {
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: u32::from(slot),
                RegisterSpace: ROOT_CBV_SPACE,
                Flags: root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, slot, root_mode),
            },
        },
        ShaderVisibility: visibility,
    });
}

pub(crate) fn desc(
    category: GfxCanonKind,
    root_mode: RootDataStatic,
) -> (
    Vec<D3D12_ROOT_PARAMETER1>,
    Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
) {
    let (mut parameters, mut spans) = (Vec::new(), Vec::new());
    push_constants(
        &mut parameters,
        category.user_data_max(),
        category.upstream(),
    );
    push_constants(
        &mut parameters,
        category.ps_user_data_max(),
        D3D12_SHADER_VISIBILITY_PIXEL,
    );
    push_tables(&mut parameters, &mut spans, category.upstream(), root_mode);
    push_tables(
        &mut parameters,
        &mut spans,
        D3D12_SHADER_VISIBILITY_PIXEL,
        root_mode,
    );
    push_root_srv(
        &mut parameters,
        SLOT_SHIFTS,
        D3D12_SHADER_VISIBILITY_ALL,
        root_mode,
    );
    push_root_srv(
        &mut parameters,
        SLOT_STRIDES,
        D3D12_SHADER_VISIBILITY_ALL,
        root_mode,
    );
    for &slot in category.title_views() {
        push_root_srv(&mut parameters, slot, category.upstream(), root_mode);
    }
    for slot in 0..category.ps_flat_slots() {
        push_root_cbv(
            &mut parameters,
            slot,
            FLAT_TABLE_SPACE,
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
        );
    }
    for register in 0..category.ps_promo_slots() {
        push_root_cbv(
            &mut parameters,
            register,
            PROMO_CBV_SPACE,
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
        );
    }
    if category.ps_static_views_param().is_some() {
        push_ps_static_views_table(&mut parameters);
    }
    debug_assert_eq!(parameters.len() as u32, category.params());
    debug_assert_eq!(root_signature_dwords(&parameters), category.dwords());
    (parameters, spans)
}

static PS_STATIC_VIEWS_RANGES: [D3D12_DESCRIPTOR_RANGE1; 2] = [
    D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: MAX_STATIC_SRVS_PS as u32,
        BaseShaderRegister: 0,
        RegisterSpace: STATIC_VIEW_SPACE,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAGS(
            D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE.0
                | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE.0,
        ),
        OffsetInDescriptorsFromTableStart: 0,
    },
    D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: MAX_STATIC_UAVS as u32,
        BaseShaderRegister: 0,
        RegisterSpace: STATIC_VIEW_SPACE,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAGS(
            D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE.0
                | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE.0,
        ),
        OffsetInDescriptorsFromTableStart: MAX_STATIC_SRVS_PS as u32,
    },
];

/// Appends the 1-DW Pixel Shader `space4` static-views descriptor table
/// (`t0..t63` SRVs at offset `0..64`, `u0..u15` UAVs at offset `64..80`).
pub(crate) fn push_ps_static_views_table(parameters: &mut Vec<D3D12_ROOT_PARAMETER1>) {
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: PS_STATIC_VIEWS_RANGES.len() as u32,
                pDescriptorRanges: PS_STATIC_VIEWS_RANGES.as_ptr(),
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
    });
}

fn push_root_cbv(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    register: u32,
    space: u32,
    flag_bits: D3D12_ROOT_DESCRIPTOR_FLAGS,
) {
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: register,
                RegisterSpace: space,
                Flags: flag_bits,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
    });
}

pub(crate) fn shared_samplers(aniso16: bool) -> Vec<D3D12_STATIC_SAMPLER_DESC> {
    cs_canon::title_static_samplers(aniso16)
        .into_iter()
        .enumerate()
        .map(|(register, s)| D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(s.filter as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
            MipLODBias: s.mip_lod_bias,
            MaxAnisotropy: s.max_anisotropy,
            ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
            BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
            MinLOD: s.min_lod,
            MaxLOD: s.max_lod,
            ShaderRegister: register as u32,
            RegisterSpace: SAMPLER_SPACE,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_shader::emit::UserData;
    use velo_shader::{HwStage, RootType};

    fn reading(stage: HwStage, places: &[(u32, u32)]) -> HostShader {
        HostShader {
            stage,
            dxil: Vec::new(),
            user_data: places
                .iter()
                .enumerate()
                .map(|(this_index, &(index, sparse))| UserData {
                    index,
                    slot: this_index as u8,
                    root: RootType::Table,
                    dword: 0,
                    sparse,
                })
                .collect(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            global_sampler_regs: false,
            root_cbvs: Vec::new(),
            root_srvs: vec![SLOT_TABLES],
            root_uavs: Vec::new(),
            store_provenance: Default::default(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            flat_tables: Vec::new(),
            promo_cbvs: Vec::new(),
            static_views: Vec::new(),
        }
    }

    #[test]
    fn dense_mesh_and_pixel_stages_share_the_33_dword_root() {
        let millis = reading(HwStage::Ms, &[(0, 8), (1, 9), (2, 16), (3, 17)]);
        let ps = reading(HwStage::Ps, &[(0, 9), (1, 17), (2, 12)]);
        let mapped = try_map(
            &[
                (&millis, D3D12_SHADER_VISIBILITY_MESH, false),
                (&ps, D3D12_SHADER_VISIBILITY_PIXEL, false),
            ],
            true,
        )
        .expect("dense stages map onto the canonical root");
        assert_eq!(mapped.kind, GfxCanonKind::MeshS23);
        assert_eq!(mapped.kind.dwords(), MS_S23_DWORDS);
        assert_eq!(mapped.stages[0].user_data, Some((PARAM_UP_USER_DATA, 4)));
        assert_eq!(mapped.stages[1].user_data, Some((PARAM_PS_USER_DATA, 4)));
        assert_eq!(mapped.stages[1].static_views_param, None);
    }

    #[test]
    fn pixel_space4_and_4_promo_cbvs_map_onto_canonical_roots_and_non_pixel_refuses() {
        let millis = reading(HwStage::Ms, &[(0, 8), (1, 9)]);
        let vs = reading(HwStage::Vs, &[(0, 9), (1, 10), (2, 11)]);
        let mut ps = reading(HwStage::Ps, &[(0, 9), (1, 17)]);
        ps.promo_cbvs = (0..4)
            .map(|register| PromoCbv {
                table_slot: 0,
                entry_idx: u16::from(register),
                reg: register,
                max_bytes: 256,
            })
            .collect();
        ps.static_views = (0..64u8)
            .map(|register| StaticView {
                reg: register,
                table_slot: 0,
                entry_idx: u16::from(register) + 8,
                uav: false,
                shape: 2,
                comp_ty: 9,
                comp_count: 4,
            })
            .collect();
        for (up, vis, expected_kind) in [
            (&millis, D3D12_SHADER_VISIBILITY_MESH, GfxCanonKind::MeshS23),
            (&vs, D3D12_SHADER_VISIBILITY_VERTEX, GfxCanonKind::VertexS23),
        ] {
            let mapped = try_map(
                &[
                    (up, vis, false),
                    (&ps, D3D12_SHADER_VISIBILITY_PIXEL, false),
                ],
                true,
            )
            .expect("PS with 64 space4 SRVs + 4 PS_S2 CBVs must fit canonical root");
            assert_eq!(mapped.kind, expected_kind);
            assert_eq!(mapped.stages[1].static_views.len(), 64);
            assert_eq!(
                mapped.stages[1].static_views_param,
                expected_kind.ps_static_views_param()
            );
            assert_eq!(mapped.stages[1].promo_cbvs.len(), 4);
        }
        // Non-pixel stage with static_views must refuse cleanly with StaticViews (not FlatCbv).
        let mut bad_vs = vs.clone();
        bad_vs.static_views.push(ps.static_views[0]);
        assert_eq!(
            try_map(&[(&bad_vs, D3D12_SHADER_VISIBILITY_VERTEX, false)], true),
            Err(GfxCanonRefusal::StaticViews)
        );
    }

    #[test]
    fn a_replacement_on_the_uncompacted_layout_keeps_its_own_root() {
        let millis = reading(HwStage::Ms, &[(0, 8), (1, 9)]);
        let mut ps = reading(HwStage::Ps, &[(0, 9), (1, 17), (2, 12)]);
        ps.sparse_user_data();
        assert_eq!(ps.user_data_dwords(), 20);
        assert_eq!(
            try_map(
                &[
                    (&millis, D3D12_SHADER_VISIBILITY_MESH, false),
                    (&ps, D3D12_SHADER_VISIBILITY_PIXEL, true)
                ],
                true
            ),
            Err(GfxCanonRefusal::UserData)
        );
    }

    #[test]
    fn dense_vertex_stages_fit_the_37_dword_root() {
        let vs = reading(
            HwStage::Vs,
            &[(0, 9), (1, 10), (2, 11), (3, 12), (4, 16), (5, 17)],
        );
        let ps = reading(HwStage::Ps, &[(0, 9), (1, 17)]);
        let mapped = try_map(
            &[
                (&vs, D3D12_SHADER_VISIBILITY_VERTEX, false),
                (&ps, D3D12_SHADER_VISIBILITY_PIXEL, false),
            ],
            true,
        )
        .expect("dense stages map onto the canonical root");
        assert_eq!(mapped.kind, GfxCanonKind::VertexS23);
        assert_eq!(mapped.kind.dwords(), VS_S23_DWORDS);
        assert_eq!(mapped.stages[0].user_data, Some((PARAM_UP_USER_DATA, 8)));
    }

    #[test]
    fn unified_root_is_on_unless_turned_off() {
        for enabled in [None, Some(""), Some("1"), Some("on"), Some("yes")] {
            assert!(unified_root_from(enabled), "{enabled:?}");
        }
        for off in ["0", "off", "OFF", " false ", "No"] {
            assert!(!unified_root_from(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn both_shapes_serialize_with_the_shared_title_samplers() {
        for category in [GfxCanonKind::MeshS23, GfxCanonKind::VertexS23] {
            let (parameters, spans) = desc(category, RootDataStatic::Off);
            let samplers = shared_samplers(false);
            let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
                Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
                Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                    Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                        NumParameters: parameters.len() as u32,
                        pParameters: parameters.as_ptr(),
                        NumStaticSamplers: samplers.len() as u32,
                        pStaticSamplers: samplers.as_ptr(),
                        Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                            | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                    },
                },
            };
            let mut blob = None;
            // SAFETY: all descriptor arrays outlive serialization.
            unsafe { D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, None) }
                .expect("canonical root serializes");
            assert!(blob.is_some());
            assert_eq!(spans.len(), 2);
        }
    }

    #[test]
    fn canonical_s23_roots_fit_the_budget_with_one_shared_sampler_array() {
        for (category, maximum, unused) in [
            (GfxCanonKind::MeshS23, MS_S23_DWORDS, 7),
            (GfxCanonKind::VertexS23, VS_S23_DWORDS, 6),
        ] {
            let (parameters, spans) = desc(category, RootDataStatic::Off);
            assert_eq!(root_signature_dwords(&parameters), maximum);
            assert_eq!(spans.len(), 2);
            let samplers = shared_samplers(false);
            assert_eq!(samplers.len(), velo_shader::emit::TITLE_SAMPLERS.len());
            assert!(
                samplers
                    .iter()
                    .enumerate()
                    .all(|(index, sampler)| sampler.ShaderRegister == index as u32
                        && sampler.ShaderVisibility == D3D12_SHADER_VISIBILITY_ALL)
            );
            let promoted = shared_samplers(true);
            for index in [10, 14, 16, 17, 18] {
                assert_eq!(promoted[index].MaxAnisotropy, 16);
                assert!(samplers[index].MaxAnisotropy < 16);
            }
            assert_eq!(unused_cbv_params(category, &[]).len(), unused);
        }
    }
}
