//! Optional constant-specialized twins in the currently bound PSO bank.

use crate::uber_spec;
use std::env;
use std::fs;
use std::mem;
use std::path::PathBuf;
use velo_shader::Container;
use velo_shader::FourCC;
use windows::Win32::Graphics::Direct3D12::*;

use super::host::Stage;
use crate::uber_guard::{self, ConstAssumptions};

pub(crate) struct Twin {
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) assumptions: ConstAssumptions,
}

pub(crate) struct Candidate {
    code: Vec<u8>,
    assumptions: ConstAssumptions,
}

impl Candidate {
    pub(crate) fn bytecode(&self) -> D3D12_SHADER_BYTECODE {
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: self.code.as_ptr().cast(),
            BytecodeLength: self.code.len(),
        }
    }

    pub(crate) fn pso_key(&self, contents: &str) -> String {
        let assumptions = blake3::Hash::from_bytes(self.assumptions.cache_key());
        let code = blake3::hash(&self.code);
        format!("{contents}-w11-{assumptions}-{code}")
    }

    pub(crate) fn finish(self, pipeline_state: ID3D12PipelineState) -> Twin {
        Twin {
            pso: pipeline_state,
            assumptions: self.assumptions,
        }
    }
}

/// Runtime overrides are paired to the exact base bytecode, the guest hash
/// and the sorted assumptions. They never enter the base shader cache.
pub(crate) fn load(stage: &Stage, bytecode: &[u8]) -> Option<Candidate> {
    if !uber_guard::enabled() || stage.translated().replaced || stage.quad {
        return None;
    }
    let assumptions = uber_spec::profile()?
        .assumptions(&stage.shader.hash)?
        .clone();
    let base = &stage.translated().host;
    let code = precompiled(stage, bytecode, &assumptions)
        .or_else(|| specialize(stage, base, bytecode, &assumptions))?;
    Some(Candidate { code, assumptions })
}

fn precompiled(stage: &Stage, bytecode: &[u8], assumptions: &ConstAssumptions) -> Option<Vec<u8>> {
    let folder = PathBuf::from(env::var_os("VELO_UBER_PRECOMPILED_DIR")?);
    let base = blake3::hash(bytecode);
    let specification = blake3::Hash::from_bytes(assumptions.cache_key());
    let file_path = folder.join(format!("{}.{base}.{specification}.dxil", stage.shader.hash));
    let code = fs::read(file_path).ok()?;
    Container::parse(&code).ok()?.part(FourCC::DXIL)?;
    Some(code)
}

fn specialize(
    stage: &Stage,
    host_shader: &velo_shader::emit::HostShader,
    bytecode: &[u8],
    assumptions: &ConstAssumptions,
) -> Option<Vec<u8>> {
    use velo_shader::emit::{self, ConstAssumption, ConstKind};
    let input = &stage.shader.container;
    // Variants made under different translator overrides require their own
    // assumptions and exact bytecode pair. Refuse to specialize such a base.
    if emit::translate(input).ok()?.dxil != bytecode {
        return None;
    }
    let assumptions = emit::ConstAssumptions::new(
        assumptions
            .as_slice()
            .iter()
            .map(|data_word| ConstAssumption {
                kind: match data_word.kind {
                    uber_guard::ConstKind::Ud => ConstKind::Ud,
                    uber_guard::ConstKind::Cbv => ConstKind::Cbv,
                },
                table_slot: data_word.table_slot,
                ud_index: data_word.ud_index,
                entry_idx: data_word.entry_idx,
                byte_off: data_word.byte_off,
                value: data_word.value,
            })
            .collect(),
    );
    let (option, hits) = emit::translate_with_const_assumptions(input, &assumptions);
    let option = option.ok()?;
    if hits == 0 || option.dxil == bytecode || !abi_matches(host_shader, &option) {
        return None;
    }
    Some(option.dxil)
}

type AbiField = (
    &'static str,
    fn(&velo_shader::emit::HostShader, &velo_shader::emit::HostShader) -> bool,
);

const ABI_FIELDS: [AbiField; 13] = [
    ("stage", |a, b| a.stage == b.stage),
    ("user_data", |a, b| a.user_data == b.user_data),
    ("static_samplers", |a, b| {
        a.static_samplers == b.static_samplers
    }),
    ("global_sampler_regs", |a, b| {
        a.global_sampler_regs == b.global_sampler_regs
    }),
    ("root_cbvs", |a, b| a.root_cbvs == b.root_cbvs),
    ("root_srvs", |a, b| a.root_srvs == b.root_srvs),
    ("root_uavs", |a, b| a.root_uavs == b.root_uavs),
    ("flat_tables", |a, b| a.flat_tables == b.flat_tables),
    ("promo_cbvs", |a, b| a.promo_cbvs == b.promo_cbvs),
    ("static_views", |a, b| a.static_views == b.static_views),
    ("root_indexed_views", |a, b| {
        a.root_indexed_views == b.root_indexed_views
    }),
    ("half_views", |a, b| a.half_views == b.half_views),
    ("slot_views", |a, b| a.slot_views == b.slot_views),
];

pub(super) fn abi_difference(
    host_shader: &velo_shader::emit::HostShader,
    this_host_shader: &velo_shader::emit::HostShader,
) -> Option<&'static str> {
    ABI_FIELDS
        .iter()
        .find(|(_, same)| !same(host_shader, this_host_shader))
        .map(|(name, _)| *name)
}

pub(super) fn abi_matches(
    host_shader: &velo_shader::emit::HostShader,
    this_host_shader: &velo_shader::emit::HostShader,
) -> bool {
    abi_difference(host_shader, this_host_shader).is_none()
}

pub(crate) fn load_compute(
    stage: &Stage,
    bytecode: &[u8],
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
) -> Option<Twin> {
    let option = load(stage, bytecode)?;
    let descriptor = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: the copied raw pointer remains owned by the pipeline; the
        // descriptor uses a borrowed pointer and never releases it.
        pRootSignature: unsafe { mem::transmute_copy(root) },
        CS: option.bytecode(),
        ..Default::default()
    };
    // SAFETY: both the root signature and bytecode outlive PSO creation.
    let pipeline_state = unsafe { device.CreateComputePipelineState(&descriptor) }.ok()?;
    Some(option.finish(pipeline_state))
}

#[cfg(test)]
mod abi_tests {
    use super::{abi_difference, abi_matches};
    use crate::shader_cache;
    use std::env;
    use std::fs;
    use std::path::Path;
    use velo_shader::emit::{HostShader, PromoCbv, RrRaw, StaticView, UserData};
    use velo_shader::resource::RootIndexedView;
    use velo_shader::{HwStage, RootType};

    fn stock() -> HostShader {
        shader_cache::title_numbered(HwStage::Cs)
    }

    const KEEP_MASKS: [u16; 5] = [0x444, 0x244, 0x144, 0x744, 0x440];

    const CORPUS: &str = "shader-db/corpus-full-26k";

    fn corpus_dir(
        named: Option<std::path::PathBuf>,
        origin: &Path,
    ) -> Result<std::path::PathBuf, String> {
        named
            .or_else(|| {
                origin
                    .ancestors()
                    .map(|above| above.join(CORPUS))
                    .find(|folder| folder.is_dir())
            })
            .filter(|folder| folder.is_dir())
            .ok_or_else(|| {
                format!(
                    "no title corpus: set VELO_CORPUS_DXBC_DIR (no {CORPUS} above {})",
                    origin.display()
                )
            })
    }

    fn title_program(digest: u64) -> Vec<u8> {
        let named = env::var_os("VELO_CORPUS_DXBC_DIR").map(std::path::PathBuf::from);
        let folder = corpus_dir(named, &env::current_dir().unwrap()).unwrap();
        let raw_bytes = fs::read(folder.join(format!("{digest:016x}.dxbc"))).unwrap();
        assert_eq!(
            &blake3::hash(&raw_bytes).as_bytes()[..8],
            &digest.to_be_bytes()
        );
        raw_bytes
    }

    #[test]
    fn rr_raw_corpus_test_fails_without_its_directory() {
        let nowhere = env::temp_dir().join("velo-no-corpus-above-here");
        assert!(
            corpus_dir(None, &nowhere).is_err(),
            "none named and none above the directory"
        );
        let here = env::current_dir().unwrap();
        assert!(
            corpus_dir(Some(nowhere.join("missing")), &here).is_err(),
            "a named directory that is missing is not replaced by a found one"
        );
        assert_eq!(
            corpus_dir(Some(env::temp_dir()), &nowhere),
            Ok(env::temp_dir()),
            "the control: a named directory that exists"
        );
    }

    fn as_the_shipping_host() {
        velo_shader::emit::set_host_nvidia(true);
        velo_shader::emit::set_host_nvidia_windows(true);
        velo_shader::emit::set_host_max_wave(32);
        velo_shader::emit::set_host_native_16bit(true);
    }

    #[test]
    fn rr_raw_siblings_match_the_stock_abi_for_every_keep_mask() {
        as_the_shipping_host();
        let mut compared = Vec::new();
        for digest in crate::rrraw::state::PROGRAMS {
            let raw_bytes = title_program(digest);
            let stock = velo_shader::emit::translate(&raw_bytes).unwrap();
            for keep in KEEP_MASKS {
                let sibling =
                    velo_shader::emit::translate_rr_raw(&raw_bytes, RrRaw { keep }).unwrap();
                assert_eq!(
                    abi_difference(&stock, &sibling),
                    None,
                    "{digest:016x} keep {keep:03x}"
                );
                assert!(
                    abi_matches(&stock, &sibling),
                    "{digest:016x} keep {keep:03x}"
                );
                assert_ne!(
                    sibling.dxil, stock.dxil,
                    "{digest:016x} keep {keep:03x} must not be the stock program"
                );
                compared.push((digest, keep));
            }
            let mut reads_a_new_word =
                velo_shader::emit::translate_rr_raw(&raw_bytes, RrRaw::default()).unwrap();
            reads_a_new_word.user_data.push(UserData {
                index: 0x7f,
                slot: 1,
                root: RootType::Constants,
                dword: 2,
                sparse: 0,
            });
            assert_eq!(
                abi_difference(&stock, &reads_a_new_word),
                Some("user_data"),
                "{digest:016x}"
            );
            assert!(!abi_matches(&stock, &reads_a_new_word), "{digest:016x}");
        }
        assert_eq!(compared.len(), 25);
        eprintln!(
            "rr_raw abi: {} sibling and keep pairs compared against stock",
            compared.len()
        );
    }

    fn changed() -> Vec<(&'static str, HostShader)> {
        let with = |name: &'static str, change: fn(&mut HostShader)| {
            let mut shader = stock();
            change(&mut shader);
            (name, shader)
        };
        vec![
            with("stage", |s| s.stage = HwStage::Ps),
            with("user_data", |s| {
                s.user_data.push(UserData {
                    index: 0,
                    slot: 1,
                    root: RootType::Constants,
                    dword: 2,
                    sparse: 0,
                })
            }),
            with("static_samplers", |s| s.static_samplers.clear()),
            with("global_sampler_regs", |s| {
                s.global_sampler_regs = !s.global_sampler_regs
            }),
            with("root_cbvs", |s| s.root_cbvs.push(3)),
            with("root_srvs", |s| s.root_srvs.push(3)),
            with("root_uavs", |s| s.root_uavs.push(3)),
            with("flat_tables", |s| s.flat_tables.push((1, 2))),
            with("promo_cbvs", |s| {
                s.promo_cbvs.push(PromoCbv {
                    table_slot: 1,
                    entry_idx: 2,
                    reg: 0,
                    max_bytes: 16,
                })
            }),
            with("static_views", |s| {
                s.static_views.push(StaticView {
                    reg: 0,
                    table_slot: 1,
                    entry_idx: 2,
                    uav: true,
                    shape: 2,
                    comp_ty: 9,
                    comp_count: 4,
                })
            }),
            with("root_indexed_views", |s| {
                s.root_indexed_views.push(RootIndexedView {
                    table_slot: 1,
                    constant_slot: 2,
                    constant_dword: 3,
                    byte_offset: 4,
                    shift: 5,
                })
            }),
            with("half_views", |s| s.half_views.push((1, 2))),
            with("slot_views", |s| s.slot_views.push((1, 2))),
        ]
    }

    #[test]
    fn abi_difference_names_the_field_that_differs() {
        let stock = stock();
        let modified = changed();
        assert_eq!(
            modified.len(),
            super::ABI_FIELDS.len(),
            "every compared field has a case"
        );
        for (name, shader) in &modified {
            assert_eq!(abi_difference(&stock, shader), Some(*name));
            assert_eq!(abi_difference(shader, &stock), Some(*name));
            assert!(!abi_matches(&stock, shader), "{name}");
        }
    }

    #[test]
    fn abi_difference_ignores_what_no_binding_depends_on() {
        let stock = stock();
        let mut another = stock.clone();
        another.dxil = vec![1, 2, 3];
        another.lds_meetings = [4, 1];
        another.half_accesses = 9;
        another.constant_reads.push((1, 2, 3, 4));
        assert_eq!(abi_difference(&stock, &another), None);
        assert!(abi_matches(&stock, &another));
    }

    #[test]
    fn abi_difference_reports_the_first_of_several_fields() {
        let stock = stock();
        let mut another = stock.clone();
        another.slot_views.push((1, 2));
        another.user_data.push(UserData {
            index: 0,
            slot: 1,
            root: RootType::Constants,
            dword: 2,
            sparse: 0,
        });
        assert_eq!(abi_difference(&stock, &another), Some("user_data"));
    }
}
