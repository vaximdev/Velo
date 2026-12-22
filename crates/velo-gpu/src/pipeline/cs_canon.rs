use crate::nvapi::NVAPI_EXTN_REGISTER;
use crate::nvapi::NVAPI_EXTN_SPACE;
use std::collections::HashMap;
use std::env;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use velo_shader::emit;
use velo_shader::emit::CsBank0;

use velo_shader::emit::{
    FLAT_TABLE_SPACE, MAX_STATIC_SRVS, MAX_STATIC_UAVS, PROMO_CBV_SPACE, PromoCbv, ROOT_CBV_SPACE,
    SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES,
    STATIC_VIEW_SPACE, StaticSampler, StaticView, USER_DATA_SPACE, sites,
};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::host::{
    MAX_ROOT_SIGNATURE_DWORDS, RootDataStatic, descriptor_range_flags, hash_root_blob,
    root_descriptor_flags, root_signature_dwords,
};
fn parse_bool_env(contents: Option<&str>, default: bool) -> bool {
    match contents
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "true" | "yes" | "on") => true,
        Some("0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

pub(crate) const CS_CANON_ROOT_ENV: &str = "VELO_CS_CANON_ROOT";
pub(crate) const CS_CANON_ROOT_OPT: &str = "W11-CS-CANON-ROOT";
pub(crate) const CS_SINGLE_ROOT_ENV: &str = "VELO_CS_SINGLE_ROOT";
pub(crate) const CS_S23_SINGLE_BANK_ENV: &str = "VELO_CS_S23_SINGLE_BANK";

pub(crate) const CS_ROOT_STD: u8 = 1;
pub(crate) const CS_ROOT_RT: u8 = 2;
pub(crate) const CS_ROOT_KINDS: u8 = CS_ROOT_STD | CS_ROOT_RT;
pub(crate) const CS_ROOT_REPLACED: u8 = 4;

pub(crate) const CS_CANON_FLAT_SLOTS: [u8; 2] = [0, 1];
pub(crate) const CS_CANON_STD_PROMO_CAP: usize = 8;
pub(crate) const CS_CANON_RT_PROMO_CAP: usize = 6;
pub(crate) const CS_CANON_STD_USER_DATA_MAX: u32 = 20;
pub(crate) const CS_CANON_RT_USER_DATA_MAX: u32 = 28;
pub(crate) const CS_CANON_STATIC_SAMPLER_CAP: usize = 2032;

pub(crate) const STD_PARAM_USER_DATA: u32 = 0;
pub(crate) const STD_PARAM_SLOT_TABLES: u32 = 1;
pub(crate) const STD_PARAM_SLOT_SHIFTS: u32 = 2;
pub(crate) const STD_PARAM_SLOT_STRIDES: u32 = 3;
pub(crate) const STD_PARAM_FLAT_0: u32 = 4;
pub(crate) const STD_PARAM_FLAT_1: u32 = 5;
pub(crate) const STD_PARAM_PROMO_BASE: u32 = 6;
pub(crate) const STD_PARAM_STATIC_VIEWS: u32 = STD_PARAM_PROMO_BASE + CS_CANON_STD_PROMO_CAP as u32;

pub(crate) const RT_PARAM_USER_DATA: u32 = 0;
pub(crate) const RT_PARAM_SLOT_TABLES: u32 = 1;
pub(crate) const RT_PARAM_SLOT_SHIFTS: u32 = 2;
pub(crate) const RT_PARAM_SLOT_STRIDES: u32 = 3;
pub(crate) const RT_PARAM_SLOT_MEMORY: u32 = 4;
pub(crate) const RT_PARAM_SLOT_FAULTS: u32 = 5;
pub(crate) const RT_PARAM_RTAS_0: u32 = 6;
pub(crate) const RT_PARAM_FLAT_0: u32 = 10;
pub(crate) const RT_PARAM_FLAT_1: u32 = 11;
pub(crate) const RT_PARAM_PROMO_BASE: u32 = 12;
pub(crate) const RT_PARAM_STATIC_VIEWS: u32 = RT_PARAM_PROMO_BASE + CS_CANON_RT_PROMO_CAP as u32;
pub(crate) const RT_PARAM_NVAPI_EXTN: u32 = RT_PARAM_STATIC_VIEWS + 1;

pub(crate) const CS_CANON_STD_DWORDS: u32 = CS_CANON_STD_USER_DATA_MAX
    + 1
    + 2 * 2
    + (CS_CANON_FLAT_SLOTS.len() as u32) * 2
    + (CS_CANON_STD_PROMO_CAP as u32) * 2
    + 1;
pub(crate) const CS_CANON_RT_DWORDS: u32 = CS_CANON_RT_USER_DATA_MAX
    + 1
    + 8 * 2
    + (CS_CANON_FLAT_SLOTS.len() as u32) * 2
    + (CS_CANON_RT_PROMO_CAP as u32) * 2
    + 1;
pub(crate) const CS_CANON_RT_NVAPI_DWORDS: u32 = CS_CANON_RT_DWORDS + 1;

const _: () =
    assert!(CS_CANON_STD_DWORDS == 46 && CS_CANON_STD_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS);
const _: () = assert!(CS_CANON_RT_DWORDS == 62 && CS_CANON_RT_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS);
const _: () = assert!(
    CS_CANON_RT_NVAPI_DWORDS == 63 && CS_CANON_RT_NVAPI_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS
);
const _: () = assert!(STD_PARAM_STATIC_VIEWS == 14);
const _: () = assert!(RT_PARAM_STATIC_VIEWS == 18);
const _: () = assert!(RT_PARAM_NVAPI_EXTN == 19);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CsCanonKind {
    Standard,
    ExtendedRt,
}

impl CsCanonKind {
    pub(crate) const fn dword_budget(self) -> u32 {
        match self {
            CsCanonKind::Standard => CS_CANON_STD_DWORDS,
            CsCanonKind::ExtendedRt => CS_CANON_RT_DWORDS,
        }
    }

    pub(crate) const fn dword_budget_with(self, nvapi_extn: bool) -> u32 {
        match (self, nvapi_extn) {
            (CsCanonKind::ExtendedRt, true) => CS_CANON_RT_NVAPI_DWORDS,
            _ => self.dword_budget(),
        }
    }
}

#[inline]
fn canon_f32_bits(amount: f32) -> u32 {
    if amount == 0.0 { 0 } else { amount.to_bits() }
}

#[inline]
fn unsigned_zero(amount: f32) -> f32 {
    if amount == 0.0 { 0.0 } else { amount }
}

const PLAIN_ANISOTROPIC: u32 = 0x55;

pub(crate) fn promote_static_sampler(
    mut static_sampler: StaticSampler,
    promote_aniso_16: bool,
) -> StaticSampler {
    if promote_aniso_16
        && static_sampler.filter == PLAIN_ANISOTROPIC
        && static_sampler.max_anisotropy < 16
    {
        static_sampler.max_anisotropy = 16;
    }
    static_sampler
}

pub(crate) fn canonical_static_samplers(
    samplers: &[StaticSampler],
    promote_aniso_16: bool,
) -> Vec<StaticSampler> {
    samplers
        .iter()
        .map(|sampler| {
            let mut call_result = promote_static_sampler(*sampler, promote_aniso_16);
            call_result.mip_lod_bias = unsigned_zero(call_result.mip_lod_bias);
            call_result.min_lod = unsigned_zero(call_result.min_lod);
            call_result.max_lod = unsigned_zero(call_result.max_lod);
            call_result
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct CanonStaticSampler {
    pub(crate) shader_register: u32,
    pub(crate) register_space: u32,
    pub(crate) words: [u32; 10],
}

impl CanonStaticSampler {
    pub(crate) fn from_binding(
        shader_register: u32,
        register_space: u32,
        static_sampler: &StaticSampler,
    ) -> Self {
        Self {
            shader_register,
            register_space,
            words: [
                static_sampler.filter,
                static_sampler.address[0],
                static_sampler.address[1],
                static_sampler.address[2],
                canon_f32_bits(static_sampler.mip_lod_bias),
                static_sampler.max_anisotropy,
                static_sampler.comparison,
                static_sampler.border,
                canon_f32_bits(static_sampler.min_lod),
                canon_f32_bits(static_sampler.max_lod),
            ],
        }
    }

    pub(crate) fn to_d3d12_desc(&self) -> D3D12_STATIC_SAMPLER_DESC {
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(self.words[0] as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.words[1] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.words[2] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.words[3] as i32),
            MipLODBias: f32::from_bits(self.words[4]),
            MaxAnisotropy: self.words[5],
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.words[6] as i32),
            BorderColor: D3D12_STATIC_BORDER_COLOR(self.words[7] as i32),
            MinLOD: f32::from_bits(self.words[8]),
            MaxLOD: f32::from_bits(self.words[9]),
            ShaderRegister: self.shader_register,
            RegisterSpace: self.register_space,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CsCanonKey {
    pub(crate) kind: CsCanonKind,
    pub(crate) samplers: Vec<CanonStaticSampler>,
    pub(crate) nvapi_extn: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CsCanonRootKey {
    Keyed(CsCanonKey, RootDataStatic),
    GlobalTitle {
        kind: CsCanonKind,
        root_data: RootDataStatic,
        aniso16: bool,
        nvapi_extn: bool,
    },
}

impl CsCanonRootKey {
    pub(crate) fn kind(&self) -> CsCanonKind {
        match self {
            CsCanonRootKey::Keyed(lookup_key, _) => lookup_key.kind,
            CsCanonRootKey::GlobalTitle { kind: category, .. } => *category,
        }
    }

    fn root_data(&self) -> RootDataStatic {
        match self {
            CsCanonRootKey::Keyed(_, root_data) | CsCanonRootKey::GlobalTitle { root_data, .. } => {
                *root_data
            }
        }
    }

    pub(crate) fn sampler_key(&self) -> CsCanonKey {
        match self {
            CsCanonRootKey::Keyed(lookup_key, _) => lookup_key.clone(),
            CsCanonRootKey::GlobalTitle {
                kind: category,
                aniso16,
                nvapi_extn,
                ..
            } => CsCanonKey {
                kind: *category,
                samplers: title_static_samplers(*aniso16)
                    .iter()
                    .enumerate()
                    .map(|(index, s)| {
                        CanonStaticSampler::from_binding(index as u32, SAMPLER_SPACE, s)
                    })
                    .collect(),
                nvapi_extn: *category == CsCanonKind::ExtendedRt && *nvapi_extn,
            },
        }
    }

    pub(crate) fn blob(&self) -> windows::core::Result<(Vec<u8>, [u64; 2])> {
        serialized_cs_canon_blob(&self.sampler_key(), self.root_data())
    }

    pub(crate) fn root(
        &self,
        device: &ID3D12Device,
        raw_blob: &[u8],
    ) -> windows::core::Result<ID3D12RootSignature> {
        cached_cs_canon_root(device, &self.sampler_key(), self.root_data(), raw_blob)
    }
}

pub(crate) fn title_static_samplers(promote_aniso_16: bool) -> Vec<StaticSampler> {
    canonical_static_samplers(
        &StaticSampler::title().collect::<Vec<_>>(),
        promote_aniso_16,
    )
}

pub(crate) fn declared_static_samplers(
    host_shader: &velo_shader::emit::HostShader,
    promote_aniso_16: bool,
) -> (Vec<u32>, Vec<StaticSampler>) {
    let (registers, samplers): (Vec<u32>, Vec<StaticSampler>) =
        host_shader.declared_samplers().into_iter().unzip();
    (
        registers,
        canonical_static_samplers(&samplers, promote_aniso_16),
    )
}

pub(crate) fn global_title_eligible(
    host_shader: &velo_shader::emit::HostShader,
    replaced: bool,
) -> bool {
    host_shader.static_samplers.is_empty()
        || (host_shader.global_sampler_regs
            && !replaced
            && host_shader
                .static_samplers
                .iter()
                .enumerate()
                .all(|(index, static_sampler)| {
                    static_sampler.title_index() == Some(host_shader.sampler_register(index))
                }))
}

pub(crate) fn cs_root_class(root: Option<&CsCanonRootKey>, replaced: bool) -> u8 {
    let category = match root.map(CsCanonRootKey::kind) {
        Some(CsCanonKind::Standard) => CS_ROOT_STD,
        Some(CsCanonKind::ExtendedRt) => CS_ROOT_RT,
        None => 0,
    };
    category | if replaced { CS_ROOT_REPLACED } else { 0 }
}

pub(crate) fn cs_bank0() -> CsBank0 {
    static LATCHED: OnceLock<()> = OnceLock::new();
    LATCHED.get_or_init(latch_cs_bank0);
    emit::cs_bank0()
}

fn latch_cs_bank0() {
    let flag = |name: &str| parse_bool_env(env::var(name).ok().as_deref(), true);
    let (single_bank, single_root) = (flag(CS_S23_SINGLE_BANK_ENV), flag(CS_SINGLE_ROOT_ENV));
    let bank0 = emit::set_cs_bank0(CsBank0::resolve(single_bank, single_root));
    tracing::info!(
        cs_single_root_env = single_root,
        "{CS_S23_SINGLE_BANK_ENV}={} {CS_SINGLE_ROOT_ENV}={} VELO_PROMO_FAST_USE_AT={}",
        u8::from(bank0.s23()),
        u8::from(bank0.single_root()),
        u8::from(crate::draw::promo_fast_use_at_enabled())
    );
    if single_root && !bank0.single_root() {
        tracing::info!(
            "{CS_SINGLE_ROOT_ENV}=1 leaves bank 0 as it is without {CS_S23_SINGLE_BANK_ENV}=1; bank 1 takes W11-CS-SINGLE-ROOT=1"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CsCanonFallback {
    RootCbv,
    StaticSamplers,
    FlatSlot,
    PromoCap,
    UserDataCap,
    RootSrvSlot,
    RootUavSlot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MappedCsCanon {
    pub(crate) key: CsCanonKey,
    pub(crate) user_data: Option<(u32, u32)>,
    pub(crate) flat_tables: Vec<(u8, u32)>,
    pub(crate) promo_cbvs: Vec<(PromoCbv, u32)>,
    pub(crate) static_views: Vec<StaticView>,
    pub(crate) static_views_param: Option<u32>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    pub(crate) root_uavs: Vec<(u8, u32)>,
    pub(crate) unused_cbv_params: Vec<u32>,
    pub(crate) nvapi_extn_param: Option<u32>,
}

pub(crate) fn cs_canon_root_env_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let environment_value = env::var(CS_CANON_ROOT_ENV).ok();
        let bool_environment = parse_bool_env(environment_value.as_deref(), false);
        if bool_environment {
            tracing::info!(
                std_dwords = CS_CANON_STD_DWORDS,
                rt_dwords = CS_CANON_RT_DWORDS,
                "canonical Bank-1 compute root signatures: ON via {CS_CANON_ROOT_ENV} (STD={CS_CANON_STD_DWORDS}/64, RT={CS_CANON_RT_DWORDS}/64 DW)"
            );
        }
        bool_environment
    })
}

pub(crate) fn canonicalize_static_samplers(
    bindings: &[(u32, u32, StaticSampler)],
) -> Result<Vec<CanonStaticSampler>, CsCanonFallback> {
    if bindings.len() > CS_CANON_STATIC_SAMPLER_CAP {
        return Err(CsCanonFallback::StaticSamplers);
    }
    let mut samplers: Vec<CanonStaticSampler> = bindings
        .iter()
        .map(|&(register, space, ref item)| CanonStaticSampler::from_binding(register, space, item))
        .collect();
    samplers.sort_unstable_by_key(|sampler| (sampler.shader_register, sampler.register_space));
    for pair in samplers.windows(2) {
        if pair[0].shader_register == pair[1].shader_register
            && pair[0].register_space == pair[1].register_space
        {
            return Err(CsCanonFallback::StaticSamplers);
        }
    }
    Ok(samplers)
}

pub(crate) fn canonical_stage_static_samplers(
    registers: &[u32],
    samplers: &[StaticSampler],
) -> Result<Vec<CanonStaticSampler>, CsCanonFallback> {
    if samplers.is_empty() {
        return Ok(Vec::new());
    }
    let bindings: Vec<(u32, u32, StaticSampler)> = registers
        .iter()
        .zip(samplers)
        .map(|(&register, &sampler)| (register, SAMPLER_SPACE, sampler))
        .collect();
    canonicalize_static_samplers(&bindings)
}

pub(crate) fn map_compute_stage_with_samplers(
    host_shader: &velo_shader::emit::HostShader,
    registers: &[u32],
    samplers: &[StaticSampler],
    nvapi_extn: bool,
) -> Result<MappedCsCanon, CsCanonFallback> {
    if !host_shader.root_cbvs.is_empty() {
        return Err(CsCanonFallback::RootCbv);
    }
    map_compute_stage_keyed(
        host_shader,
        canonical_stage_static_samplers(registers, samplers)?,
        nvapi_extn,
    )
}

pub(crate) fn map_compute_stage_global(
    host_shader: &velo_shader::emit::HostShader,
    nvapi_extn: bool,
) -> Result<MappedCsCanon, CsCanonFallback> {
    if !host_shader.root_cbvs.is_empty() {
        return Err(CsCanonFallback::RootCbv);
    }
    map_compute_stage_keyed(host_shader, Vec::new(), nvapi_extn)
}

fn map_compute_stage_keyed(
    host_shader: &velo_shader::emit::HostShader,
    canon_samplers: Vec<CanonStaticSampler>,
    nvapi_extn: bool,
) -> Result<MappedCsCanon, CsCanonFallback> {
    for &(slot, _) in &host_shader.flat_tables {
        if !CS_CANON_FLAT_SLOTS.contains(&slot) {
            return Err(CsCanonFallback::FlatSlot);
        }
    }
    let ud = host_shader.user_data_dwords();
    let needs_rt_slots = nvapi_extn
        || !host_shader.root_uavs.is_empty()
        || host_shader
            .root_srvs
            .iter()
            .any(|&s| !matches!(s, SLOT_TABLES | SLOT_SHIFTS | SLOT_STRIDES));

    let category = if !needs_rt_slots && ud <= CS_CANON_STD_USER_DATA_MAX {
        CsCanonKind::Standard
    } else if ud <= CS_CANON_RT_USER_DATA_MAX {
        CsCanonKind::ExtendedRt
    } else {
        return Err(CsCanonFallback::UserDataCap);
    };

    let (ud_parameter, tables_parameter, flat_base, promo_base, promo_cap) = match category {
        CsCanonKind::Standard => (
            STD_PARAM_USER_DATA,
            STD_PARAM_SLOT_TABLES,
            STD_PARAM_FLAT_0,
            STD_PARAM_PROMO_BASE,
            CS_CANON_STD_PROMO_CAP,
        ),
        CsCanonKind::ExtendedRt => (
            RT_PARAM_USER_DATA,
            RT_PARAM_SLOT_TABLES,
            RT_PARAM_FLAT_0,
            RT_PARAM_PROMO_BASE,
            CS_CANON_RT_PROMO_CAP,
        ),
    };

    let mut root_srvs = Vec::with_capacity(host_shader.root_srvs.len());
    for &slot in &host_shader.root_srvs {
        let parameter = match (category, slot) {
            (_, SLOT_TABLES) => tables_parameter,
            (CsCanonKind::Standard, SLOT_SHIFTS) => STD_PARAM_SLOT_SHIFTS,
            (CsCanonKind::Standard, SLOT_STRIDES) => STD_PARAM_SLOT_STRIDES,
            (CsCanonKind::ExtendedRt, SLOT_SHIFTS) => RT_PARAM_SLOT_SHIFTS,
            (CsCanonKind::ExtendedRt, SLOT_STRIDES) => RT_PARAM_SLOT_STRIDES,
            (CsCanonKind::ExtendedRt, SLOT_MEMORY) => RT_PARAM_SLOT_MEMORY,
            (CsCanonKind::ExtendedRt, s) if sites::is_rtas_slot(s) => {
                RT_PARAM_RTAS_0 + u32::from(s - sites::SLOT_RTAS)
            }
            _ => return Err(CsCanonFallback::RootSrvSlot),
        };
        root_srvs.push((slot, parameter));
    }

    let mut root_uavs = Vec::with_capacity(host_shader.root_uavs.len());
    for &slot in &host_shader.root_uavs {
        let parameter = match (category, slot) {
            (CsCanonKind::ExtendedRt, SLOT_FAULTS) => RT_PARAM_SLOT_FAULTS,
            _ => return Err(CsCanonFallback::RootUavSlot),
        };
        root_uavs.push((slot, parameter));
    }

    let mut flat_used = [false; CS_CANON_FLAT_SLOTS.len()];
    let mut flat_tables = Vec::with_capacity(host_shader.flat_tables.len());
    for &(slot, _) in &host_shader.flat_tables {
        let index = CS_CANON_FLAT_SLOTS
            .iter()
            .position(|&cs_canon_flat_slot| cs_canon_flat_slot == slot)
            .ok_or(CsCanonFallback::FlatSlot)?;
        flat_used[index] = true;
        flat_tables.push((slot, flat_base + index as u32));
    }

    let mut promo_used = [false; CS_CANON_STD_PROMO_CAP];
    let mut promo_cbvs = Vec::with_capacity(host_shader.promo_cbvs.len());
    for &cbv in &host_shader.promo_cbvs {
        let register = usize::from(cbv.reg);
        if register >= promo_cap {
            return Err(CsCanonFallback::PromoCap);
        }
        promo_used[register] = true;
        promo_cbvs.push((cbv, promo_base + u32::from(cbv.reg)));
    }

    let mut unused_cbv_parameters = Vec::new();
    for (index, &consumed) in flat_used.iter().enumerate() {
        if !consumed {
            unused_cbv_parameters.push(flat_base + index as u32);
        }
    }
    for (register, &consumed) in promo_used[..promo_cap].iter().enumerate() {
        if !consumed {
            unused_cbv_parameters.push(promo_base + register as u32);
        }
    }

    let static_views_parameter = (!host_shader.static_views.is_empty()).then_some(match category {
        CsCanonKind::Standard => STD_PARAM_STATIC_VIEWS,
        CsCanonKind::ExtendedRt => RT_PARAM_STATIC_VIEWS,
    });
    let key_nvapi = category == CsCanonKind::ExtendedRt && nvapi_extn;
    Ok(MappedCsCanon {
        key: CsCanonKey {
            kind: category,
            samplers: canon_samplers,
            nvapi_extn: key_nvapi,
        },
        user_data: (ud > 0).then_some((ud_parameter, ud)),
        flat_tables,
        promo_cbvs,
        static_views: host_shader.static_views.clone(),
        static_views_param: static_views_parameter,
        root_srvs,
        root_uavs,
        unused_cbv_params: unused_cbv_parameters,
        nvapi_extn_param: key_nvapi.then_some(RT_PARAM_NVAPI_EXTN),
    })
}

#[cfg(test)]
pub(crate) fn map_declared(
    host_shader: &velo_shader::emit::HostShader,
    promote_aniso_16: bool,
) -> Result<MappedCsCanon, CsCanonFallback> {
    let (registers, samplers) = declared_static_samplers(host_shader, promote_aniso_16);
    map_compute_stage_with_samplers(host_shader, &registers, &samplers, false)
}

#[cfg(test)]
pub(crate) fn map_compute_stage(
    host_shader: &velo_shader::emit::HostShader,
) -> Result<MappedCsCanon, CsCanonFallback> {
    map_declared(host_shader, false)
}

fn push_constants(parameters: &mut Vec<D3D12_ROOT_PARAMETER1>, dwords: u32) {
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: USER_DATA_SPACE,
                Num32BitValues: dwords,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    });
}

fn push_srv_table_slot(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    spans: &mut Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    slot: u8,
    root_mode: RootDataStatic,
) {
    spans.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: u32::from(slot),
        RegisterSpace: ROOT_CBV_SPACE,
        Flags: descriptor_range_flags(false, slot, root_mode),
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
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    });
}

fn push_root_desc(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    category: D3D12_ROOT_PARAMETER_TYPE,
    slot: u8,
    space: u32,
    flag_bits: D3D12_ROOT_DESCRIPTOR_FLAGS,
) {
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: category,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: u32::from(slot),
                RegisterSpace: space,
                Flags: flag_bits,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    });
}

static STATIC_VIEWS_RANGES: [D3D12_DESCRIPTOR_RANGE1; 2] = [
    D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: MAX_STATIC_SRVS as u32,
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
        OffsetInDescriptorsFromTableStart: MAX_STATIC_SRVS as u32,
    },
];

pub(crate) fn push_static_views_table(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    visibility: D3D12_SHADER_VISIBILITY,
) {
    parameters.push(D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: STATIC_VIEWS_RANGES.len() as u32,
                pDescriptorRanges: STATIC_VIEWS_RANGES.as_ptr(),
            },
        },
        ShaderVisibility: visibility,
    });
}

pub(crate) fn push_nvapi_table(
    parameters: &mut Vec<D3D12_ROOT_PARAMETER1>,
    spans: &mut Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    visibility: D3D12_SHADER_VISIBILITY,
) {
    spans.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: NVAPI_EXTN_REGISTER,
        RegisterSpace: NVAPI_EXTN_SPACE,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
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

pub(crate) fn build_cs_canon_desc(
    category: CsCanonKind,
    root_mode: RootDataStatic,
    nvapi_extn: bool,
) -> (
    Vec<D3D12_ROOT_PARAMETER1>,
    Vec<Box<D3D12_DESCRIPTOR_RANGE1>>,
    D3D12_ROOT_SIGNATURE_FLAGS,
) {
    let mut parameters = Vec::new();
    let mut spans = Vec::new();
    let flag_bits = D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;

    let (ud_maximum, promo_cap) = match category {
        CsCanonKind::Standard => (CS_CANON_STD_USER_DATA_MAX, CS_CANON_STD_PROMO_CAP),
        CsCanonKind::ExtendedRt => (CS_CANON_RT_USER_DATA_MAX, CS_CANON_RT_PROMO_CAP),
    };
    push_constants(&mut parameters, ud_maximum);
    push_srv_table_slot(&mut parameters, &mut spans, SLOT_TABLES, root_mode);
    push_root_desc(
        &mut parameters,
        D3D12_ROOT_PARAMETER_TYPE_SRV,
        SLOT_SHIFTS,
        ROOT_CBV_SPACE,
        root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_SHIFTS, root_mode),
    );
    push_root_desc(
        &mut parameters,
        D3D12_ROOT_PARAMETER_TYPE_SRV,
        SLOT_STRIDES,
        ROOT_CBV_SPACE,
        root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_STRIDES, root_mode),
    );
    if category == CsCanonKind::ExtendedRt {
        push_root_desc(
            &mut parameters,
            D3D12_ROOT_PARAMETER_TYPE_SRV,
            SLOT_MEMORY,
            ROOT_CBV_SPACE,
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, SLOT_MEMORY, root_mode),
        );
        push_root_desc(
            &mut parameters,
            D3D12_ROOT_PARAMETER_TYPE_UAV,
            SLOT_FAULTS,
            ROOT_CBV_SPACE,
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_UAV, SLOT_FAULTS, root_mode),
        );
        for index in 0..sites::RTAS_VIEWS {
            let slot = sites::SLOT_RTAS + index;
            push_root_desc(
                &mut parameters,
                D3D12_ROOT_PARAMETER_TYPE_SRV,
                slot,
                ROOT_CBV_SPACE,
                root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, slot, root_mode),
            );
        }
    }
    for (index, &slot) in CS_CANON_FLAT_SLOTS.iter().enumerate() {
        push_root_desc(
            &mut parameters,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            slot,
            FLAT_TABLE_SPACE,
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
        );
        let expected = match (category, index) {
            (CsCanonKind::Standard, 0) => STD_PARAM_FLAT_0,
            (CsCanonKind::Standard, 1) => STD_PARAM_FLAT_1,
            (CsCanonKind::ExtendedRt, 0) => RT_PARAM_FLAT_0,
            _ => RT_PARAM_FLAT_1,
        };
        debug_assert_eq!(parameters.len() as u32 - 1, expected);
    }
    for register in 0..promo_cap {
        push_root_desc(
            &mut parameters,
            D3D12_ROOT_PARAMETER_TYPE_CBV,
            register as u8,
            PROMO_CBV_SPACE,
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
        );
    }
    debug_assert_eq!(
        parameters.len() as u32,
        match category {
            CsCanonKind::Standard => STD_PARAM_STATIC_VIEWS,
            CsCanonKind::ExtendedRt => RT_PARAM_STATIC_VIEWS,
        }
    );
    push_static_views_table(&mut parameters, D3D12_SHADER_VISIBILITY_ALL);
    let has_nvapi = category == CsCanonKind::ExtendedRt && nvapi_extn;
    if has_nvapi {
        debug_assert_eq!(parameters.len() as u32, RT_PARAM_NVAPI_EXTN);
        push_nvapi_table(&mut parameters, &mut spans, D3D12_SHADER_VISIBILITY_ALL);
    }
    debug_assert_eq!(
        root_signature_dwords(&parameters),
        category.dword_budget_with(has_nvapi)
    );
    (parameters, spans, flag_bits)
}

pub(crate) fn serialize_cs_canon(
    key: &CsCanonKey,
    root_mode: RootDataStatic,
) -> windows::core::Result<Vec<u8>> {
    let (parameters, _ranges, flag_bits) = build_cs_canon_desc(key.kind, root_mode, key.nvapi_extn);
    let static_samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = key
        .samplers
        .iter()
        .map(CanonStaticSampler::to_d3d12_desc)
        .collect();
    let descriptor = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: static_samplers.len() as u32,
                pStaticSamplers: if static_samplers.is_empty() {
                    ptr::null()
                } else {
                    static_samplers.as_ptr()
                },
                Flags: flag_bits,
            },
        },
    };
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(this_error) =
            D3D12SerializeVersionedRootSignature(&descriptor, &mut blob, Some(&mut error))
        {
            if let Some(error) = error {
                let text = slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!(
                    kind = ?key.kind,
                    samplers = key.samplers.len(),
                    ?root_mode,
                    "cs_canon root signature: not serialized: {}",
                    String::from_utf8_lossy(text)
                );
            }
            return Err(this_error);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let raw_bytes =
            slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok(raw_bytes.to_vec())
    }
}

pub(crate) fn serialized_cs_canon_blob(
    lookup_key: &CsCanonKey,
    root_mode: RootDataStatic,
) -> windows::core::Result<(Vec<u8>, [u64; 2])> {
    static BLOBS: Mutex<Option<HashMap<(CsCanonKey, RootDataStatic), (Vec<u8>, [u64; 2])>>> =
        Mutex::new(None);
    let cache_key = (lookup_key.clone(), root_mode);
    {
        let lock_guard = BLOBS.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(cached) = lock_guard
            .as_ref()
            .and_then(|this_lock_guard| this_lock_guard.get(&cache_key))
        {
            return Ok(cached.clone());
        }
    }
    let raw_bytes = serialize_cs_canon(lookup_key, root_mode)?;
    let digest = hash_root_blob(&raw_bytes);
    let mut lock_guard = BLOBS.lock().unwrap_or_else(|error| error.into_inner());
    let record = lock_guard
        .get_or_insert_with(HashMap::new)
        .entry(cache_key)
        .or_insert_with(|| (raw_bytes, digest));
    Ok(record.clone())
}

pub(crate) fn cached_cs_canon_root(
    device: &ID3D12Device,
    lookup_key: &CsCanonKey,
    root_mode: RootDataStatic,
    raw_blob: &[u8],
) -> windows::core::Result<ID3D12RootSignature> {
    static ROOTS: Mutex<Option<HashMap<(usize, CsCanonKey, RootDataStatic), ID3D12RootSignature>>> =
        Mutex::new(None);
    let cache_key = (device.as_raw() as usize, lookup_key.clone(), root_mode);
    {
        let lock_guard = ROOTS.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(root) = lock_guard
            .as_ref()
            .and_then(|this_lock_guard| this_lock_guard.get(&cache_key))
        {
            return Ok(root.clone());
        }
    }
    let created: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, raw_blob) }?;
    let mut lock_guard = ROOTS.lock().unwrap_or_else(|error| error.into_inner());
    let or_insert_with = lock_guard.get_or_insert_with(HashMap::new);
    let earlier = or_insert_with.len();
    let root = or_insert_with.entry(cache_key).or_insert(created).clone();
    if or_insert_with.len() > earlier {
        UNIQUE_ROOTS.fetch_add(1, Relaxed);
    }
    Ok(root)
}

static HITS_STD: AtomicU64 = AtomicU64::new(0);
static HITS_RT: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static UNIQUE_ROOTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn record_hit(category: CsCanonKind) {
    match category {
        CsCanonKind::Standard => HITS_STD.fetch_add(1, Relaxed),
        CsCanonKind::ExtendedRt => HITS_RT.fetch_add(1, Relaxed),
    };
}

pub(crate) fn record_fallback() {
    FALLBACKS.fetch_add(1, Relaxed);
}

pub(crate) fn stats_snapshot() -> (u64, u64, u64, u64) {
    (
        HITS_STD.load(Relaxed),
        HITS_RT.load(Relaxed),
        FALLBACKS.load(Relaxed),
        UNIQUE_ROOTS.load(Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::ptr;
    use std::slice;
    use velo_shader::Container;
    use velo_shader::FourCC;
    use velo_shader::emit;
    use velo_shader::emit::CsBank0;
    use velo_shader::emit::{HostShader, StaticSampler, TITLE_SAMPLERS, UserData};
    use velo_shader::{HwStage, RootType};

    fn sampler_with(
        filter: u32,
        address: [u32; 3],
        maximum_anisotropy: u32,
        mip_lod_bias: f32,
    ) -> StaticSampler {
        StaticSampler {
            filter,
            address,
            mip_lod_bias,
            max_anisotropy: maximum_anisotropy,
            comparison: 1,
            border: 0,
            min_lod: 0.0,
            max_lod: 12.0,
        }
    }

    fn make_cs_with_samplers(
        ud_dwords: u32,
        flat_slots: &[u8],
        promo_count: usize,
        root_srvs: &[u8],
        root_uavs: &[u8],
        static_samplers: Vec<StaticSampler>,
    ) -> HostShader {
        let mut user_data = Vec::new();
        if ud_dwords > 0 {
            user_data.push(UserData {
                index: ud_dwords - 1,
                slot: 0,
                root: RootType::Constants,
                dword: 0,
                sparse: ud_dwords - 1,
            });
        }
        let promo_cbvs = (0..promo_count)
            .map(|this_index| PromoCbv {
                table_slot: 0,
                entry_idx: this_index as u16,
                reg: this_index as u8,
                max_bytes: 256,
            })
            .collect();
        HostShader {
            stage: HwStage::Cs,
            global_sampler_regs: false,
            dxil: Vec::new(),
            user_data,
            samplers: Vec::new(),
            static_samplers,
            root_cbvs: Vec::new(),
            root_srvs: root_srvs.to_vec(),
            root_uavs: root_uavs.to_vec(),
            store_provenance: Default::default(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            flat_tables: flat_slots
                .iter()
                .map(|&flat_slot| (flat_slot, 16))
                .collect(),
            promo_cbvs,
            static_views: Vec::new(),
        }
    }

    fn make_cs(
        ud_dwords: u32,
        flat_slots: &[u8],
        promo_count: usize,
        root_srvs: &[u8],
        root_uavs: &[u8],
        samplers: usize,
    ) -> HostShader {
        let static_samplers = (0..samplers)
            .map(|_| sampler_with(0x15, [3, 3, 3], 1, 0.0))
            .collect();
        make_cs_with_samplers(
            ud_dwords,
            flat_slots,
            promo_count,
            root_srvs,
            root_uavs,
            static_samplers,
        )
    }

    #[test]
    fn canonical_compute_buckets_respect_64_dword_cap_and_collapse_shapes() {
        for category in [CsCanonKind::Standard, CsCanonKind::ExtendedRt] {
            let (parameters, _ranges, _) =
                build_cs_canon_desc(category, RootDataStatic::Off, false);
            let cost = root_signature_dwords(&parameters);
            assert_eq!(cost, category.dword_budget());
            assert!(
                cost <= MAX_ROOT_SIGNATURE_DWORDS,
                "{category:?} exceeded 64 DW: {cost}"
            );
        }

        let shapes = [
            make_cs(8, &[0], 0, &[SLOT_SHIFTS], &[], 0),
            make_cs(12, &[1], 3, &[SLOT_SHIFTS, SLOT_STRIDES], &[], 0),
            make_cs(
                20,
                &[0, 1],
                8,
                &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
                &[],
                0,
            ),
            make_cs(0, &[0], 1, &[], &[], 0),
        ];
        for (index, this_shape) in shapes.iter().enumerate() {
            let mapped = map_compute_stage(this_shape)
                .unwrap_or_else(|error| panic!("shape {index} failed: {error:?}"));
            assert_eq!(mapped.key.kind, CsCanonKind::Standard);
            assert!(mapped.key.samplers.is_empty());
            assert_eq!(
                mapped.flat_tables.len() + mapped.promo_cbvs.len() + mapped.unused_cbv_params.len(),
                CS_CANON_FLAT_SLOTS.len() + CS_CANON_STD_PROMO_CAP,
                "every canonical flat/promo slot must be accounted for"
            );
        }
        let m0 = map_compute_stage(&shapes[0]).unwrap();
        assert_eq!(m0.flat_tables, vec![(0, STD_PARAM_FLAT_0)]);
        assert!(m0.promo_cbvs.is_empty());
        assert_eq!(
            m0.unused_cbv_params,
            vec![
                STD_PARAM_FLAT_1,
                STD_PARAM_PROMO_BASE,
                STD_PARAM_PROMO_BASE + 1,
                STD_PARAM_PROMO_BASE + 2,
                STD_PARAM_PROMO_BASE + 3,
                STD_PARAM_PROMO_BASE + 4,
                STD_PARAM_PROMO_BASE + 5,
                STD_PARAM_PROMO_BASE + 6,
                STD_PARAM_PROMO_BASE + 7,
            ]
        );
    }

    #[test]
    fn canonical_compute_rt_bucket_and_outlier_fallbacks() {
        let rt_memory = make_cs(
            24,
            &[0, 1],
            4,
            &[SLOT_SHIFTS, SLOT_MEMORY, SLOT_STRIDES],
            &[SLOT_FAULTS],
            0,
        );
        let mapped = map_compute_stage(&rt_memory).unwrap();
        assert_eq!(mapped.key.kind, CsCanonKind::ExtendedRt);
        assert!(mapped.key.samplers.is_empty());
        assert_eq!(mapped.root_uavs, vec![(SLOT_FAULTS, RT_PARAM_SLOT_FAULTS)]);
        assert_eq!(
            mapped.unused_cbv_params,
            vec![RT_PARAM_PROMO_BASE + 4, RT_PARAM_PROMO_BASE + 5]
        );

        let rtas = make_cs(
            28,
            &[0, 1],
            2,
            &[SLOT_SHIFTS, sites::SLOT_RTAS, sites::SLOT_RTAS + 2],
            &[],
            0,
        );
        let mapped_rtas = map_compute_stage(&rtas).unwrap();
        assert_eq!(mapped_rtas.key.kind, CsCanonKind::ExtendedRt);
        assert!(
            mapped_rtas
                .root_srvs
                .contains(&(sites::SLOT_RTAS, RT_PARAM_RTAS_0))
        );
        assert!(
            mapped_rtas
                .root_srvs
                .contains(&(sites::SLOT_RTAS + 2, RT_PARAM_RTAS_0 + 2))
        );

        let bad_flat = make_cs(12, &[0, 2], 1, &[SLOT_SHIFTS], &[], 0);
        assert_eq!(map_compute_stage(&bad_flat), Err(CsCanonFallback::FlatSlot));

        let bad_ud = make_cs(32, &[0], 1, &[SLOT_SHIFTS], &[], 0);
        assert_eq!(
            map_compute_stage(&bad_ud),
            Err(CsCanonFallback::UserDataCap)
        );

        let bad_rt_promo = make_cs(
            24,
            &[0, 1],
            7,
            &[SLOT_SHIFTS, SLOT_MEMORY],
            &[SLOT_FAULTS],
            0,
        );
        assert_eq!(
            map_compute_stage(&bad_rt_promo),
            Err(CsCanonFallback::PromoCap)
        );
    }

    #[test]
    fn canonical_compute_static_samplers_share_key_and_stay_off_sampler_tables() {
        for category in [CsCanonKind::Standard, CsCanonKind::ExtendedRt] {
            let (parameters, spans, _) = build_cs_canon_desc(category, RootDataStatic::Off, false);
            assert!(
                spans
                    .iter()
                    .all(|span| span.RangeType != D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER),
                "{category:?}"
            );
            assert_eq!(root_signature_dwords(&parameters), category.dword_budget());
        }

        let s_point = sampler_with(0x0, [3, 3, 3], 1, 0.0);
        let s_linear = sampler_with(0x15, [1, 1, 1], 1, -0.0);
        let s_linear_position = sampler_with(0x15, [1, 1, 1], 1, 0.0);

        let cs_a = make_cs_with_samplers(8, &[0], 2, &[SLOT_SHIFTS], &[], vec![s_point, s_linear]);
        let cs_b = make_cs_with_samplers(
            16,
            &[0, 1],
            6,
            &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES],
            &[],
            vec![s_point, s_linear_position],
        );
        let map_a = map_compute_stage(&cs_a).expect("static-sampler STD CS must map canonically");
        let map_b =
            map_compute_stage(&cs_b).expect("matching static-sampler STD CS must map canonically");
        assert_eq!(map_a.key.kind, CsCanonKind::Standard);
        assert_eq!(map_a.key, map_b.key);
        assert_eq!(map_a.key.samplers.len(), 2);

        let (blob_a, hash_a) = serialized_cs_canon_blob(&map_a.key, RootDataStatic::Off)
            .expect("serialize static-sampler STD");
        let (blob_b, hash_b) = serialized_cs_canon_blob(&map_b.key, RootDataStatic::Off)
            .expect("cached static-sampler STD");
        assert!(!blob_a.is_empty());
        assert_eq!(blob_a, blob_b);
        assert_eq!(hash_a, hash_b);

        let unordered = canonicalize_static_samplers(&[
            (1, SAMPLER_SPACE, s_linear),
            (0, SAMPLER_SPACE, s_point),
        ])
        .expect("out-of-order bindings must canonicalize");
        assert_eq!(unordered, map_a.key.samplers);

        let seeded = super::super::samplers::seed_samplers(false);
        let mut created = seeded.clone();
        let title_linear = [b"sampler places".as_slice(), &1u32.to_le_bytes()].concat();
        let fields: [(&str, fn(&mut StaticSampler, f32)); 3] = [
            ("MipLODBias", |s, v| s.mip_lod_bias = v),
            ("MinLOD", |s, v| s.min_lod = v),
            ("MaxLOD", |s, v| s.max_lod = v),
        ];
        for (field, set) in fields {
            let (mut position, mut neg) = (s_linear_position, s_linear_position);
            set(&mut position, 0.0);
            set(&mut neg, -0.0);
            let position = canonical_static_samplers(&[position], false);
            let neg = canonical_static_samplers(&[neg], false);
            let (position_name, position_own) =
                super::super::samplers::places_in(&mut created, seeded.len(), &position, |_| {});
            let (neg_name, neg_own) =
                super::super::samplers::places_in(&mut created, seeded.len(), &neg, |_| {});
            assert_eq!(neg_name, position_name, "{field}");
            assert_eq!(neg_own, position_own, "{field}");
            if field != "MaxLOD" {
                assert_eq!(neg_name, title_linear, "{field}");
                assert!(!neg_own, "{field}");
            }
            assert_eq!(neg, position, "{field}");
        }

        let collision = canonicalize_static_samplers(&[
            (0, SAMPLER_SPACE, s_point),
            (0, SAMPLER_SPACE, s_linear),
        ]);
        assert_eq!(collision, Err(CsCanonFallback::StaticSamplers));

        let rt_cs = make_cs_with_samplers(
            24,
            &[0, 1],
            4,
            &[SLOT_SHIFTS, SLOT_MEMORY],
            &[SLOT_FAULTS],
            vec![s_point, s_linear],
        );
        let map_rt = map_compute_stage(&rt_cs).expect("static-sampler RT CS must map canonically");
        assert_eq!(map_rt.key.kind, CsCanonKind::ExtendedRt);
        let (blob_rt, _) = serialized_cs_canon_blob(&map_rt.key, RootDataStatic::Off)
            .expect("serialize static-sampler RT");
        assert!(!blob_rt.is_empty());
    }

    #[test]
    fn canonical_compute_distinct_static_samplers_never_collide() {
        let s_point = sampler_with(0x0, [3, 3, 3], 1, 0.0);
        let s_linear = sampler_with(0x15, [1, 1, 1], 1, 0.0);
        let s_aniso = sampler_with(0x55, [1, 1, 1], 16, 0.0);

        let cs_ab = make_cs_with_samplers(8, &[0], 1, &[SLOT_SHIFTS], &[], vec![s_point, s_linear]);
        let cs_ba = make_cs_with_samplers(8, &[0], 1, &[SLOT_SHIFTS], &[], vec![s_linear, s_point]);
        let cs_ac = make_cs_with_samplers(8, &[0], 1, &[SLOT_SHIFTS], &[], vec![s_point, s_aniso]);
        let cs_empty = make_cs_with_samplers(8, &[0], 1, &[SLOT_SHIFTS], &[], Vec::new());

        let k_ab = map_compute_stage(&cs_ab).unwrap().key;
        let k_ba = map_compute_stage(&cs_ba).unwrap().key;
        let k_ac = map_compute_stage(&cs_ac).unwrap().key;
        let k_empty = map_compute_stage(&cs_empty).unwrap().key;

        assert_ne!(
            k_ab, k_ba,
            "swapped register assignments s0/s1 must stay distinct"
        );
        assert_ne!(k_ab, k_ac, "different filter/anisotropy must stay distinct");
        assert_ne!(
            k_ab, k_empty,
            "static-sampler root must stay distinct from zero-sampler root"
        );

        let (_, h_ab) = serialized_cs_canon_blob(&k_ab, RootDataStatic::Off).unwrap();
        let (_, h_ba) = serialized_cs_canon_blob(&k_ba, RootDataStatic::Off).unwrap();
        let (_, h_ac) = serialized_cs_canon_blob(&k_ac, RootDataStatic::Off).unwrap();
        let (_, h_empty) = serialized_cs_canon_blob(&k_empty, RootDataStatic::Off).unwrap();
        assert_ne!(h_ab, h_ba);
        assert_ne!(h_ab, h_ac);
        assert_ne!(h_ab, h_empty);
    }

    #[test]
    fn canonical_compute_d3d12_root_signatures_serialize_cleanly() {
        for category in [CsCanonKind::Standard, CsCanonKind::ExtendedRt] {
            let empty_key = CsCanonKey {
                kind: category,
                samplers: Vec::new(),
                nvapi_extn: false,
            };
            let (b1, h1) =
                serialized_cs_canon_blob(&empty_key, RootDataStatic::Off).expect("serialize off");
            let (b2, h2) =
                serialized_cs_canon_blob(&empty_key, RootDataStatic::Off).expect("cached off");
            assert!(!b1.is_empty());
            assert_eq!(b1, b2);
            assert_eq!(h1, h2);
        }
    }

    const KIND_CBV: u32 = 0;
    const KIND_SRV: u32 = 1;
    const KIND_UAV: u32 = 2;

    fn single_bank<R>(single_root: bool, callback: impl FnOnce() -> R) -> R {
        emit::with_cs_bank0(CsBank0::resolve(true, single_root), callback)
    }

    fn emitted(raw_bytes: &[u8], single_root: bool) -> HostShader {
        single_bank(single_root, || emit::translate(raw_bytes)).unwrap()
    }

    struct Declared {
        registers: HashSet<(u32, u32, u32)>,
        samplers: Vec<CanonStaticSampler>,
    }

    fn of_desc(descriptor: &D3D12_STATIC_SAMPLER_DESC) -> CanonStaticSampler {
        CanonStaticSampler {
            shader_register: descriptor.ShaderRegister,
            register_space: descriptor.RegisterSpace,
            words: [
                descriptor.Filter.0 as u32,
                descriptor.AddressU.0 as u32,
                descriptor.AddressV.0 as u32,
                descriptor.AddressW.0 as u32,
                descriptor.MipLODBias.to_bits(),
                descriptor.MaxAnisotropy,
                descriptor.ComparisonFunc.0 as u32,
                descriptor.BorderColor.0 as u32,
                descriptor.MinLOD.to_bits(),
                descriptor.MaxLOD.to_bits(),
            ],
        }
    }

    fn declared_by(blob: &[u8]) -> Declared {
        let deserializer: ID3D12VersionedRootSignatureDeserializer = unsafe {
            let mut created = ptr::null_mut();
            D3D12CreateVersionedRootSignatureDeserializer(
                blob.as_ptr().cast(),
                blob.len(),
                &ID3D12VersionedRootSignatureDeserializer::IID,
                &mut created,
            )
            .unwrap();
            ID3D12VersionedRootSignatureDeserializer::from_raw(created)
        };
        let mut registers = HashSet::new();
        let samplers = unsafe {
            let desc = &*deserializer
                .GetRootSignatureDescAtVersion(D3D_ROOT_SIGNATURE_VERSION_1_1)
                .unwrap();
            let desc = &desc.Anonymous.Desc_1_1;
            for parameter in slice::from_raw_parts(desc.pParameters, desc.NumParameters as usize) {
                let descriptor = |category| {
                    (
                        category,
                        parameter.Anonymous.Descriptor.RegisterSpace,
                        parameter.Anonymous.Descriptor.ShaderRegister,
                    )
                };
                match parameter.ParameterType {
                    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => {
                        let constants = parameter.Anonymous.Constants;
                        registers.insert((
                            KIND_CBV,
                            constants.RegisterSpace,
                            constants.ShaderRegister,
                        ));
                    }
                    D3D12_ROOT_PARAMETER_TYPE_CBV => {
                        registers.insert(descriptor(KIND_CBV));
                    }
                    D3D12_ROOT_PARAMETER_TYPE_SRV => {
                        registers.insert(descriptor(KIND_SRV));
                    }
                    D3D12_ROOT_PARAMETER_TYPE_UAV => {
                        registers.insert(descriptor(KIND_UAV));
                    }
                    _ => {
                        let table = parameter.Anonymous.DescriptorTable;
                        for span in slice::from_raw_parts(
                            table.pDescriptorRanges,
                            table.NumDescriptorRanges as usize,
                        ) {
                            let category = match span.RangeType {
                                D3D12_DESCRIPTOR_RANGE_TYPE_SRV => KIND_SRV,
                                D3D12_DESCRIPTOR_RANGE_TYPE_UAV => KIND_UAV,
                                another => {
                                    panic!("unexpected descriptor table range type {another:?}")
                                }
                            };
                            for register in span.BaseShaderRegister
                                ..span.BaseShaderRegister + span.NumDescriptors
                            {
                                registers.insert((category, span.RegisterSpace, register));
                            }
                        }
                    }
                }
            }
            (0..desc.NumStaticSamplers as usize)
                .map(|index| of_desc(&*desc.pStaticSamplers.add(index)))
                .collect()
        };
        Declared {
            registers,
            samplers,
        }
    }

    fn undeclared(host_shader: &HostShader, declared: &Declared) -> Vec<[u32; 4]> {
        let container = Container::parse(&host_shader.dxil).unwrap();
        let psv = container.part(FourCC::PSV0).unwrap().data;
        let data_word =
            |location: usize| u32::from_le_bytes(psv[location..location + 4].try_into().unwrap());
        let count_at = 4 + data_word(0) as usize;
        let total = data_word(count_at) as usize;
        let stride = if total == 0 {
            0
        } else {
            data_word(count_at + 4) as usize
        };
        (0..total)
            .map(|index| count_at + 8 + index * stride)
            .map(|location| {
                [
                    data_word(location),
                    data_word(location + 4),
                    data_word(location + 8),
                    data_word(location + 12),
                ]
            })
            .filter(|&[category, space, lower, upper]| {
                let there = match category {
                    1 => declared.samplers.iter().any(|sampler| {
                        (sampler.register_space, sampler.shader_register) == (space, lower)
                    }),
                    2 => declared.registers.contains(&(KIND_CBV, space, lower)),
                    3..=5 => declared.registers.contains(&(KIND_SRV, space, lower)),
                    _ => declared.registers.contains(&(KIND_UAV, space, lower)),
                };
                lower != upper || !there
            })
            .collect()
    }

    fn static_with(filter: u32, maximum_anisotropy: u32) -> StaticSampler {
        StaticSampler {
            filter,
            address: [1, 1, 1],
            mip_lod_bias: 0.0,
            max_anisotropy: maximum_anisotropy,
            comparison: 1,
            border: 0,
            min_lod: 0.0,
            max_lod: 12.0,
        }
    }

    #[test]
    fn only_plain_anisotropic_static_samplers_are_promoted_to_16x() {
        assert_eq!(
            promote_static_sampler(static_with(0x55, 4), true).max_anisotropy,
            16
        );
        assert_eq!(
            promote_static_sampler(static_with(0x55, 4), false).max_anisotropy,
            4
        );
        for reduction in 1..=3u32 {
            let reduced = static_with(0x55 | reduction << 7, 4);
            assert_eq!(
                promote_static_sampler(reduced, true),
                reduced,
                "reduction {reduction}"
            );
        }
        let bilinear = static_with(0x15, 1);
        assert_eq!(promote_static_sampler(bilinear, true), bilinear);
        let point = static_with(0x00, 1);
        assert_eq!(promote_static_sampler(point, true), point);
    }

    fn global_root(category: CsCanonKind, aniso16: bool) -> CsCanonRootKey {
        CsCanonRootKey::GlobalTitle {
            kind: category,
            root_data: RootDataStatic::Off,
            aniso16,
            nvapi_extn: false,
        }
    }

    #[test]
    fn the_global_roots_declare_all_title_samplers_at_their_places_for_no_root_cost() {
        let mut hashes = HashSet::new();
        for (category, cost) in [
            (CsCanonKind::Standard, CS_CANON_STD_DWORDS),
            (CsCanonKind::ExtendedRt, CS_CANON_RT_DWORDS),
        ] {
            let (parameters, ..) = build_cs_canon_desc(category, RootDataStatic::Off, false);
            assert_eq!(root_signature_dwords(&parameters), cost, "{category:?}");
            for aniso16 in [false, true] {
                let root = global_root(category, aniso16);
                let (blob, digest) = root.blob().unwrap();
                assert!(hashes.insert(digest), "{category:?} aniso16={aniso16}");
                let declared = declared_by(&blob);
                assert_eq!(declared.samplers.len(), 27);
                for (index, (sampler, title)) in
                    declared.samplers.iter().zip(&TITLE_SAMPLERS).enumerate()
                {
                    let mut expected = *title;
                    if aniso16 && [10, 14, 16, 17, 18].contains(&index) {
                        expected[5] = 16;
                    }
                    assert_eq!(
                        (sampler.shader_register, sampler.register_space),
                        (index as u32, SAMPLER_SPACE)
                    );
                    assert_eq!(
                        sampler.words, expected,
                        "{category:?} aniso16={aniso16} s{index}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_root_is_classed_by_its_kind_and_the_shader_replaced_in_it() {
        let standard = global_root(CsCanonKind::Standard, false);
        let rt = CsCanonRootKey::Keyed(
            CsCanonKey {
                kind: CsCanonKind::ExtendedRt,
                samplers: Vec::new(),
                nvapi_extn: false,
            },
            RootDataStatic::Off,
        );
        assert_eq!(cs_root_class(Some(&standard), false), CS_ROOT_STD);
        assert_eq!(
            cs_root_class(Some(&standard), true),
            CS_ROOT_STD | CS_ROOT_REPLACED
        );
        assert_eq!(cs_root_class(Some(&rt), false), CS_ROOT_RT);
        assert_eq!(cs_root_class(None, false), 0);
        assert_eq!(cs_root_class(None, true), CS_ROOT_REPLACED);
    }

    #[test]
    #[ignore = "offline census: VELO_CS_CORPUS_DIR is the private shader corpus"]
    fn every_corpus_compute_shader_takes_one_of_two_global_roots() {
        emit::set_host_max_wave(32);
        emit::set_host_nvidia(true);
        let folder = std::env::var_os("VELO_CS_CORPUS_DIR").unwrap();
        let mut files: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|this_folder| this_folder.unwrap().path())
            .filter(|item| item.extension().is_some_and(|value| value == "dxbc"))
            .collect();
        files.sort();
        let roots = [CsCanonKind::Standard, CsCanonKind::ExtendedRt].map(|category| {
            (
                category,
                declared_by(&global_root(category, false).blob().unwrap().0),
            )
        });
        let following = std::sync::atomic::AtomicUsize::new(0);
        let table_rows = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..16 {
                std::thread::Builder::new()
                    .stack_size(256 << 20)
                    .spawn_scoped(scope, || {
                        while let Some(file_path) = files.get(following.fetch_add(1, Relaxed)) {
                            let raw_bytes = std::fs::read(file_path).unwrap();
                            let emitted_result = emitted(&raw_bytes, true);
                            if emitted_result.stage != HwStage::Cs {
                                continue;
                            }
                            let name = file_path
                                .file_stem()
                                .unwrap()
                                .to_string_lossy()
                                .into_owned();
                            let keyed = emitted(&raw_bytes, false);
                            let keyed = map_declared(&keyed, false);
                            let mapped = map_compute_stage_global(&emitted_result, false)
                                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
                            let (_, declared) = roots
                                .iter()
                                .find(|(category, _)| *category == mapped.key.kind)
                                .unwrap();
                            assert_eq!(
                                undeclared(&emitted_result, declared),
                                Vec::<[u32; 4]>::new(),
                                "{name}"
                            );
                            for (index, static_sampler) in
                                emitted_result.static_samplers.iter().enumerate()
                            {
                                assert_eq!(
                                    declared.samplers
                                        [emitted_result.sampler_register(index) as usize]
                                        .words,
                                    static_sampler.d3d12_words(),
                                    "{name}: {index}"
                                );
                            }
                            let eligible = global_title_eligible(&emitted_result, false);
                            table_rows.lock().unwrap().push((
                                mapped.key.kind,
                                eligible,
                                keyed.unwrap().key,
                            ));
                        }
                    })
                    .unwrap();
            }
        });
        let table_rows = table_rows.into_inner().unwrap();
        let total = |category| {
            table_rows
                .iter()
                .filter(|table_row| table_row.0 == category)
                .count()
        };
        let keyed: HashSet<_> = table_rows.iter().map(|table_row| &table_row.2).collect();
        println!(
            "CENSUS cs={} std={} rt={} ineligible={} keyed_roots={} global_roots={}",
            table_rows.len(),
            total(CsCanonKind::Standard),
            total(CsCanonKind::ExtendedRt),
            table_rows.iter().filter(|table_row| !table_row.1).count(),
            keyed.len(),
            table_rows
                .iter()
                .map(|table_row| global_root(table_row.0, false))
                .collect::<HashSet<_>>()
                .len()
        );
        assert!(table_rows.iter().all(|table_row| table_row.1));
    }

    #[test]
    fn canonical_compute_maps_space4_static_views_table_within_64_dwords() {
        let mut std_cs = make_cs(12, &[0], 2, &[SLOT_SHIFTS], &[], 0);
        std_cs.static_views.push(StaticView {
            reg: 0,
            table_slot: 0,
            entry_idx: 3,
            uav: false,
            shape: 2,
            comp_ty: 9,
            comp_count: 4,
        });
        let mapped_std = map_compute_stage(&std_cs).expect("std static_views maps");
        assert_eq!(mapped_std.key.kind, CsCanonKind::Standard);
        assert_eq!(mapped_std.static_views_param, Some(STD_PARAM_STATIC_VIEWS));
        assert_eq!(mapped_std.static_views.len(), 1);

        let mut rt_cs = make_cs(
            20,
            &[0, 1],
            4,
            &[SLOT_SHIFTS, SLOT_MEMORY],
            &[SLOT_FAULTS],
            0,
        );
        rt_cs.static_views.push(StaticView {
            reg: 0,
            table_slot: 0,
            entry_idx: 5,
            uav: true,
            shape: 2,
            comp_ty: 9,
            comp_count: 4,
        });
        let mapped_rt = map_compute_stage(&rt_cs).expect("rt static_views maps");
        assert_eq!(mapped_rt.key.kind, CsCanonKind::ExtendedRt);
        assert_eq!(mapped_rt.static_views_param, Some(RT_PARAM_STATIC_VIEWS));
        assert_eq!(mapped_rt.static_views.len(), 1);

        for (category, parameter_index) in [
            (CsCanonKind::Standard, STD_PARAM_STATIC_VIEWS),
            (CsCanonKind::ExtendedRt, RT_PARAM_STATIC_VIEWS),
        ] {
            let (parameters, _ranges, _) =
                build_cs_canon_desc(category, RootDataStatic::Off, false);
            let parameter = &parameters[parameter_index as usize];
            assert_eq!(
                parameter.ParameterType,
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE
            );
            let tbl = unsafe { parameter.Anonymous.DescriptorTable };
            assert_eq!(tbl.NumDescriptorRanges, 2);
            let rs = unsafe { slice::from_raw_parts(tbl.pDescriptorRanges, 2) };
            assert_eq!(rs[0].RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_SRV);
            assert_eq!(rs[0].RegisterSpace, STATIC_VIEW_SPACE);
            assert_eq!(rs[0].NumDescriptors, MAX_STATIC_SRVS as u32);
            assert_eq!(rs[0].OffsetInDescriptorsFromTableStart, 0);
            assert_eq!(rs[1].RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_UAV);
            assert_eq!(rs[1].RegisterSpace, STATIC_VIEW_SPACE);
            assert_eq!(rs[1].NumDescriptors, MAX_STATIC_UAVS as u32);
            assert_eq!(
                rs[1].OffsetInDescriptorsFromTableStart,
                MAX_STATIC_SRVS as u32
            );
        }
    }

    #[test]
    fn extended_rt_nvapi_appends_u127_space99_uav_table_at_param_18() {
        let (base_parameters, _, _) =
            build_cs_canon_desc(CsCanonKind::ExtendedRt, RootDataStatic::Off, false);
        let (nv_parameters, nv_ranges, _) =
            build_cs_canon_desc(CsCanonKind::ExtendedRt, RootDataStatic::Off, true);
        assert_eq!(base_parameters.len(), RT_PARAM_NVAPI_EXTN as usize);
        assert_eq!(nv_parameters.len(), RT_PARAM_NVAPI_EXTN as usize + 1);
        assert_eq!(root_signature_dwords(&base_parameters), CS_CANON_RT_DWORDS);
        assert_eq!(
            root_signature_dwords(&nv_parameters),
            CS_CANON_RT_NVAPI_DWORDS
        );
        assert!(CS_CANON_RT_NVAPI_DWORDS <= MAX_ROOT_SIGNATURE_DWORDS);

        let latest = &nv_parameters[RT_PARAM_NVAPI_EXTN as usize];
        assert_eq!(
            latest.ParameterType,
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE
        );
        // SAFETY: checked `ParameterType == DESCRIPTOR_TABLE`; `nv_ranges` outlives the read.
        let tbl = unsafe { latest.Anonymous.DescriptorTable };
        assert_eq!(tbl.NumDescriptorRanges, 1);
        let span = nv_ranges.last().expect("nvapi range");
        assert_eq!(span.RangeType, D3D12_DESCRIPTOR_RANGE_TYPE_UAV);
        assert_eq!(span.NumDescriptors, 1);
        assert_eq!(span.BaseShaderRegister, crate::nvapi::NVAPI_EXTN_REGISTER);
        assert_eq!(span.RegisterSpace, crate::nvapi::NVAPI_EXTN_SPACE);
        assert_eq!(span.Flags, D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE);

        // Standard canonical root is unaffected by nvapi_extn.
        let (std_parameters, _, _) =
            build_cs_canon_desc(CsCanonKind::Standard, RootDataStatic::Off, true);
        assert_eq!(root_signature_dwords(&std_parameters), CS_CANON_STD_DWORDS);

        let key_off = CsCanonKey {
            kind: CsCanonKind::ExtendedRt,
            samplers: Vec::new(),
            nvapi_extn: false,
        };
        let key_on = CsCanonKey {
            kind: CsCanonKind::ExtendedRt,
            samplers: Vec::new(),
            nvapi_extn: true,
        };
        assert_ne!(key_off, key_on);
        let (blob_off, hash_off) =
            serialized_cs_canon_blob(&key_off, RootDataStatic::Off).expect("serialize off");
        let (blob_on, hash_on) =
            serialized_cs_canon_blob(&key_on, RootDataStatic::Off).expect("serialize on");
        assert_ne!(blob_off, blob_on);
        assert_ne!(hash_off, hash_on);
    }
}
