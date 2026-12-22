//! Regression tests for masked binary16 wave sums on 64-lane hosts (vodka PR #1629)
//! and AMD WGP globally coherent UAV lowering (`VELO_COHERENT_VIEWS`, velo #1119).

use super::emit;
use super::{HostShader, lower};
use crate::dxbc::Container;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};
use std::collections::BTreeSet;

const S_ENDPGM: u32 = 0xBF81_0000;
const S_BARRIER: u32 = 0xBF8A_0000;

/// SOP1 `s_mov_b32 sdst, src0`.
const fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x03 << 8 | src0
}

/// SOPP `s_cbranch_execz`, `skip` dwords ahead of the next instruction.
const fn s_cbranch_execz(skip: u32) -> u32 {
    0xBF88_0000 | skip
}

/// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0`.
const fn s_load_dwordx4(target: u32, base: u32) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | target << 6 | base >> 1, 125 << 25]
}

/// VOP1 `op vdst, src0` (`src0`: 0..105 an SGPR, 256.. a VGPR).
const fn vop1(operation: u32, vdst: u32, src0: u32) -> u32 {
    0x7E00_0000 | vdst << 17 | operation << 9 | src0
}

/// VOPC `op vcc (or exec, for v_cmpx), s<s0>, v<v1>`.
const fn vopc(operation: u32, s0: u32, v1: u32) -> u32 {
    0x7C00_0000 | operation << 17 | v1 << 9 | s0
}

/// MUBUF `buffer_load_dword v<vdata>, off, s[srsrc:srsrc+3], 0`.
const fn buffer_load_dword(vdata: u32, srsrc: u32) -> [u32; 2] {
    [
        0x38 << 26 | 0x0C << 18,
        0x80 << 24 | (srsrc >> 2 & 0x1F) << 16 | vdata << 8,
    ]
}

/// MUBUF `buffer_store_dword v<vdata>, off, s[srsrc:srsrc+3], 0`.
const fn buffer_store_dword(vdata: u32, srsrc: u32) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | (srsrc >> 2 & 0x1F) << 16 | vdata << 8,
    ]
}

/// `v_cmpx_gt_u32 s0, v0`: the lanes whose thread number is below the root constant `s0`
/// go on, the others are elsewhere (a dispatch's bound check).
const BOUND: u32 = vopc(0xD4, 0, 0);

/// The title's wave sum of 16-bit floats (b22a16a178976e1b at 0x19c-0x1e8).
const TITLE_HALF_SUM: [u32; 20] = [
    0xBE84_25C1,
    0xD501_0001,
    0x0012_0E80,
    0x6402_02E9,
    0xDE54_C101,
    0x6402_02E9,
    0x9360_1201,
    0x6402_02E9,
    0x0009_2401,
    0x6402_02FA,
    0xFF09_4001,
    0xD778_0002,
    0x0201_0101,
    0x6402_0302,
    0xD760_0007,
    0x0001_4101,
    0x6402_0207,
    0xD760_0007,
    0x0001_0101,
    0xBEFE_0404,
];

fn translated_with(content: &[u32], amd: bool) -> Result<HostShader, ShaderError> {
    let mut data_words = vec![s_mov_b32(5, 0x80)];
    data_words.extend_from_slice(&s_load_dwordx4(8, 4));
    data_words.extend_from_slice(content);
    data_words.extend_from_slice(&buffer_store_dword(1, 8));
    data_words.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [64, 1, 1],
        }),
        code: data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect(),
    };
    let was_wave = lower::TEST_HOST_WAVE32.replace(Some(false));
    let was_amd = lower::TEST_HOST_AMD.replace(Some(amd));
    let r = (|| {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs)?;
        let current_state = structure::structure(&build_result)?;
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )?;
        let io = io::raise(&build_result, &native)?;
        let container = Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        emit(
            &container,
            &native,
            &build_result,
            &current_state,
            &io,
            &res,
        )
    })();
    lower::TEST_HOST_AMD.set(was_amd);
    lower::TEST_HOST_WAVE32.set(was_wave);
    r
}

fn translated(content: &[u32]) -> Result<HostShader, ShaderError> {
    translated_with(content, false)
}

fn ops(dxil: &[u8]) -> Vec<String> {
    let mut names: Vec<String> = lower::int_image_load_tests::dxil_names(dxil)
        .into_iter()
        .filter(|item| item.starts_with("dx.op."))
        .collect();
    names.sort();
    names.dedup();
    names
}

fn int_constants(dxil: &[u8]) -> BTreeSet<i64> {
    let mut visited = BTreeSet::new();
    lower::cube_least_level_tests::dxil_records(dxil, |block, code, operations| {
        if block == Some(11)
            && code == 4
            && let Some(&operation) = operations.first()
        {
            let magnitude = (operation >> 1) as i64;
            visited.insert(if operation & 1 != 0 {
                -magnitude
            } else {
                magnitude
            });
        }
    });
    visited
}

fn first_here(here: u64, base: u32, number: u32) -> Option<usize> {
    let data_word = if base < 32 {
        here as u32
    } else {
        (here >> 32) as u32
    };
    let run = data_word >> (base & 31) & u32::MAX >> (32 - number);
    (run != 0).then(|| (base + run.trailing_zeros()) as usize)
}

#[test]
fn a_sum_read_from_the_first_lane_here_of_each_run_is_the_console_tree() {
    let add = |amount: f32, this_amount: f32| amount + this_amount;
    let mut random_seed = 0x2545_F491_4F6C_DD1Du64;
    let mut following = || {
        random_seed ^= random_seed << 13;
        random_seed ^= random_seed >> 7;
        random_seed ^= random_seed << 17;
        random_seed
    };
    for round in 0..2000 {
        let here: u64 = match round {
            0 => u64::MAX,
            1 => 1,
            2 => 1 << 63,
            3 => 0xFFFF_FFFF_0000_0000,
            _ => following() & following() | 1 << (following() % 64),
        };
        let terms: Vec<f32> = (0..64)
            .map(|_| (following() % 2_000_001) as f32 / 977.0 - 1000.0)
            .collect();
        let term = |number: usize| {
            if here >> number & 1 != 0 {
                terms[number]
            } else {
                0.0
            }
        };
        let mut level: Vec<f32> = (0..64).map(term).collect();
        while level.len() > 1 {
            level = level
                .chunks(2)
                .map(|chunk| add(chunk[0], chunk[1]))
                .collect();
        }
        let console = level[0];
        let mut running_sum: Vec<f32> = (0..64).map(term).collect();
        for step in 0..6 {
            let earlier = running_sum.clone();
            for lane in (0..64u32).filter(|&index| here >> index & 1 != 0) {
                let base = (lane ^ 1 << step) & !((1 << step) - 1);
                let theirs =
                    first_here(here, base, 1 << step).map_or(0.0, |origin| earlier[origin]);
                running_sum[lane as usize] = add(earlier[lane as usize], theirs);
            }
        }
        assert_eq!(
            first_here(here, 0, 1).map_or(0.0, |origin| terms[origin]),
            term(0),
            "lanes {here:#x}"
        );
        for lane in (0..64).filter(|&index| here >> index & 1 != 0) {
            assert_eq!(
                running_sum[lane].to_bits(),
                console.to_bits(),
                "lanes {here:#x}, lane {lane}"
            );
        }
    }
}

#[test]
fn a_16_bit_wave_sum_where_not_every_lane_runs_translates_on_a_64_lane_host() {
    let mut every = vec![vop1(0x01, 7, 256)];
    every.extend_from_slice(&TITLE_HALF_SUM);
    every.push(vop1(0x01, 1, 7));
    let every = translated(&every).expect("every lane runs");
    let every = ops(&every.dxil);
    assert!(
        every
            .iter()
            .any(|this_every| this_every.starts_with("dx.op.waveReadLaneAt")),
        "{every:?}"
    );
    assert!(
        !every
            .iter()
            .any(|this_every| this_every.starts_with("dx.op.waveActiveBallot")),
        "{every:?}"
    );

    let mut bounded = vec![
        vop1(0x01, 7, 256),
        BOUND,
        s_cbranch_execz(TITLE_HALF_SUM.len() as u32 + 1),
    ];
    bounded.extend_from_slice(&TITLE_HALF_SUM);
    bounded.push(vop1(0x01, 1, 7));
    let bounded = translated(&bounded).expect("behind the bound check");
    let bounded = ops(&bounded.dxil);
    assert!(
        bounded
            .iter()
            .any(|this_bounded| this_bounded.starts_with("dx.op.waveActiveBallot")),
        "{bounded:?}"
    );
    assert!(
        bounded
            .iter()
            .any(|this_bounded| this_bounded.starts_with("dx.op.waveReadLaneAt")),
        "{bounded:?}"
    );
    assert!(
        bounded
            .iter()
            .any(|this_bounded| this_bounded.starts_with("dx.op.unaryBits")),
        "{bounded:?}"
    );
}

#[test]
fn a_16_bit_wave_sum_where_not_every_lane_runs_masks_each_run() {
    let mut bounded = vec![
        vop1(0x01, 7, 256),
        BOUND,
        s_cbranch_execz(TITLE_HALF_SUM.len() as u32 + 1),
    ];
    bounded.extend_from_slice(&TITLE_HALF_SUM);
    bounded.push(vop1(0x01, 1, 7));
    let bounded = int_constants(&translated(&bounded).expect("behind the bound check").dxil);
    for bit_mask in [3, 15, 255] {
        assert!(
            bounded.contains(&bit_mask),
            "{bit_mask:#x} missing from {bounded:?}"
        );
    }
    let mut every = vec![vop1(0x01, 7, 256)];
    every.extend_from_slice(&TITLE_HALF_SUM);
    every.push(vop1(0x01, 1, 7));
    let every = int_constants(&translated(&every).expect("every lane runs").dxil);
    for bit_mask in [3, 15, 255] {
        assert!(
            !every.contains(&bit_mask),
            "{bit_mask:#x} in the plain sum: {every:?}"
        );
    }
}

#[test]
fn coherent_views_policy_defaults_on_for_amd_only() {
    assert!(!lower::coherent_views_for(None, false));
    assert!(lower::coherent_views_for(None, true));
    assert!(lower::coherent_views_for(Some("1"), false));
    assert!(!lower::coherent_views_for(Some("0"), true));
}

#[test]
fn amd_compute_barrier_uav_exchange_marks_uav_globally_coherent() {
    let mut content = Vec::new();
    content.extend_from_slice(&buffer_load_dword(1, 8));
    content.push(S_BARRIER);
    let non_amd = translated_with(&content, false).expect("non-amd");
    let amd = translated_with(&content, true).expect("amd");
    let non_amd_k = int_constants(&non_amd.dxil);
    let amd_k = int_constants(&amd.dxil);
    assert!(
        non_amd_k.contains(&0x100b) && !non_amd_k.contains(&0x500b),
        "{non_amd_k:?}"
    );
    assert!(amd_k.contains(&0x500b), "{amd_k:?}");
}
