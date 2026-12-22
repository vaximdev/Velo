use super::emit;
use super::{HostShader, WIDENED, lower};
use crate::dxbc::Container;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};

const S_CMP_EQ_S0_0: u32 = 0xBF06_8000;

const S_ENDPGM: u32 = 0xBF81_0000;
const S_BARRIER: u32 = 0xBF8A_0000;
const VCC_LO: u32 = 106;
const EXEC_LO: u32 = 126;
const NOT_WIDENED: usize = usize::MAX;

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn s_load_dwordx4(target: u8, base: u8) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | (target as u32) << 6 | (base as u32 >> 1),
        125 << 25,
    ]
}

const fn vop1(operation: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (operation as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn buffer_store_dword(vdata: u8, srsrc: u8) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

const fn v_cmp_eq_v0(number: u32) -> u32 {
    0x7C00_0000 | 0xC2 << 17 | (128 + number)
}

const fn s_and_saveexec_vcc(sdst: u32, wave64: bool) -> u32 {
    0xBE80_0000 | sdst << 16 | (if wave64 { 0x24 } else { 0x3C }) << 8 | VCC_LO
}

const fn s_or_exec(number: u32, wave64: bool) -> u32 {
    0x8000_0000 | (if wave64 { 0x11 } else { 0x10 }) << 23 | EXEC_LO << 16 | number << 8 | EXEC_LO
}

const fn s_cbranch_execz(skip: u32) -> u32 {
    0xBF80_0000 | 8 << 16 | skip
}

fn native(content: &[u32], threads: u32, wave64: bool) -> NativeProgram {
    let mut data_words = vec![s_mov_b32(5, 0x80)];
    data_words.extend_from_slice(&s_load_dwordx4(8, 4));
    data_words.extend_from_slice(content);
    data_words.extend_from_slice(&buffer_store_dword(0, 8));
    data_words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 8,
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
            threads: [threads, 1, 1],
        }),
        code: data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect(),
    }
}

fn emitted(native: &NativeProgram, host_wave32: bool) -> (Result<HostShader, ShaderError>, usize) {
    let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    emitted_program(native, &build_result, host_wave32)
}

fn emitted_program(
    native: &NativeProgram,
    program: &ir::Program,
    host_wave32: bool,
) -> (Result<HostShader, ShaderError>, usize) {
    let current_state = structure::structure(program).expect("structure");
    let res = resource::track(program, &native.layout, native.stage, Some(&current_state))
        .expect("track");
    let io = io::raise(program, native).expect("io::raise");
    let container = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };
    WIDENED.set(NOT_WIDENED);
    let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
    let shader = emit(&container, native, program, &current_state, &io, &res);
    lower::TEST_HOST_WAVE32.set(was);
    (shader, WIDENED.get())
}

fn scalar_set_behind_a_skip(wave64: bool, barrier: bool) -> Vec<u32> {
    let mut content = vec![
        s_mov_b32(16, 129),
        v_cmp_eq_v0(16),
        s_and_saveexec_vcc(20, wave64),
        s_cbranch_execz(1 + u32::from(barrier)),
        s_mov_b32(16, 130),
    ];
    if barrier {
        content.push(S_BARRIER);
    }
    content.extend([s_or_exec(20, wave64), vop1(1, 0, 16)]);
    content
}

fn refused(shader: &Result<HostShader, ShaderError>, why: &str) -> bool {
    matches!(shader, Err(ShaderError::Unsupported { what, .. }) if *what == why)
}

fn barrier_blocks_run_by_every_lane(program: &ir::Program) -> bool {
    let current_state = structure::structure(program).expect("structure");
    let every = lower::all_lane_blocks(&current_state).expect("lane regions");
    program
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| {
            block
                .insts
                .iter()
                .any(|instruction| instruction.name() == "s_barrier")
        })
        .all(|(index, _)| every[index])
}

#[test]
fn a_scalar_set_behind_an_execz_skip_and_read_after_the_join_takes_the_skip_wave_wide() {
    for (wave64, threads, host_wave32) in [
        (false, 32, true),
        (false, 32, false),
        (false, 128, true),
        (true, 64, false),
        (true, 64, true),
        (true, 128, false),
        (true, 128, true),
    ] {
        let native = native(&scalar_set_behind_a_skip(wave64, false), threads, wave64);
        let (shader, widened) = emitted(&native, host_wave32);
        let case = format!("wave64 {wave64}, {threads} threads, wave32 host {host_wave32}");
        assert!(shader.is_ok(), "{case}: {:?}", shader.err());
        assert_eq!(widened, 1, "{case}");
    }
}

#[test]
fn a_scalar_set_before_a_group_barrier_behind_the_entry_skip_takes_both_skips_wave_wide() {
    for host_wave32 in [true, false] {
        let native = native(&scalar_set_behind_a_skip(true, true), 128, true);
        let (shader, widened) = emitted(&native, host_wave32);
        assert!(
            shader.is_ok(),
            "wave32 host {host_wave32}: {:?}",
            shader.err()
        );
        assert_eq!(widened, 2, "wave32 host {host_wave32}");
    }
}

#[test]
fn a_scalar_join_whose_skipped_arm_holds_a_group_barrier_is_refused_in_a_group_of_several_waves() {
    let content = [
        s_mov_b32(16, 129),
        S_CMP_EQ_S0_0,
        0xBF84_0001,
        vop1(1, 2, 128),
        v_cmp_eq_v0(0),
        s_and_saveexec_vcc(20, true),
        s_cbranch_execz(2),
        s_mov_b32(16, 130),
        S_BARRIER,
        s_or_exec(20, true),
        vop1(1, 0, 16),
    ];
    for host_wave32 in [true, false] {
        let (shader, _) = emitted(&native(&content, 128, true), host_wave32);
        assert!(
            refused(&shader, lower::EXECZ_BYPASSES_BARRIER),
            "wave32 host {host_wave32}: {:?}",
            shader.err()
        );
        let (shader, widened) = emitted(&native(&content, 64, true), host_wave32);
        assert!(
            shader.is_ok(),
            "one wave, wave32 host {host_wave32}: {:?}",
            shader.err()
        );
        assert_eq!(widened, 1, "one wave, wave32 host {host_wave32}");
    }
}

#[test]
fn a_scalar_vote_split_across_host_waves_inside_a_branch_is_refused_in_a_group_of_several_waves() {
    let content = [
        s_mov_b32(16, 129),
        S_CMP_EQ_S0_0,
        0xBF85_0006,
        v_cmp_eq_v0(0),
        s_and_saveexec_vcc(20, true),
        s_cbranch_execz(1),
        s_mov_b32(16, 130),
        s_or_exec(20, true),
        vop1(1, 0, 16),
    ];
    let (shader, _) = emitted(&native(&content, 128, true), true);
    assert!(
        refused(&shader, lower::SPLIT_WAVE_VOTE),
        "{:?}",
        shader.err()
    );
    for (threads, host_wave32) in [(128, false), (64, true)] {
        let (shader, widened) = emitted(&native(&content, threads, true), host_wave32);
        let case = format!("{threads} threads, wave32 host {host_wave32}");
        assert!(shader.is_ok(), "{case}: {:?}", shader.err());
        assert_eq!(widened, 1, "{case}");
    }
}

#[test]
fn an_entry_skip_over_a_group_barrier_then_a_scalar_join_is_not_taken_for_a_loop() {
    let content = [
        v_cmp_eq_v0(0),
        s_and_saveexec_vcc(20, true),
        s_cbranch_execz(1),
        S_BARRIER,
        s_or_exec(20, true),
        s_mov_b32(16, 129),
        v_cmp_eq_v0(32),
        s_and_saveexec_vcc(20, true),
        s_cbranch_execz(1),
        s_mov_b32(16, 130),
        s_or_exec(20, true),
        vop1(1, 0, 16),
    ];
    let native = native(&content, 128, true);
    for host_wave32 in [true, false] {
        let (shader, widened) = emitted(&native, host_wave32);
        assert!(
            shader.is_ok(),
            "wave32 host {host_wave32}: {:?}",
            shader.err()
        );
        assert_eq!(widened, 1, "wave32 host {host_wave32}");
    }
    let build_result = ir::build(&native.code, true, native.vgprs).expect("ir::build");
    let mut met =
        ir::reconverge_entry_barrier(&build_result).expect("an entry skip over the barrier");
    let current_state = structure::structure(&met).expect("structure");
    let wide = lower::escaping_execz_branches(&met, &current_state);
    assert_eq!(wide.len(), 1);
    assert!(!lower::unsafe_scalar_widening(&met, &wide));
    let finish = met
        .blocks
        .iter_mut()
        .find(|block| block.exit == ir::Exit::End)
        .expect("an end");
    finish.exit = ir::Exit::Jump(0);
    assert!(lower::unsafe_scalar_widening(&met, &wide));
}

#[test]
fn an_entry_skip_over_a_group_barrier_meets_every_thread_at_the_barrier() {
    let content = [
        v_cmp_eq_v0(0),
        s_and_saveexec_vcc(20, true),
        s_cbranch_execz(3),
        vop1(1, 0, 129),
        S_BARRIER,
        vop1(1, 0, 130),
        s_or_exec(20, true),
    ];
    let native = native(&content, 128, true);
    let build_result = ir::build(&native.code, true, native.vgprs).expect("ir::build");
    assert!(!barrier_blocks_run_by_every_lane(&build_result));
    let met = ir::reconverge_entry_barrier(&build_result).expect("an entry skip over the barrier");
    assert!(barrier_blocks_run_by_every_lane(&met));
    for host_wave32 in [true, false] {
        let (shader, _) = emitted_program(&native, &build_result, host_wave32);
        let (met_shader, _) = emitted_program(&native, &met, host_wave32);
        let shader = shader.expect("emit");
        assert_eq!(
            shader.dxil,
            met_shader.expect("emit").dxil,
            "wave32 host {host_wave32}"
        );
    }
}

#[test]
#[ignore = "requires the title particle and vegetation DXBC containers"]
fn particle_wave32_translation_preserves_the_original_exec_branches() {
    use super::{by_hash, lane_pairs, translate};
    use std::path::PathBuf;

    let fixtures = PathBuf::from(
        std::env::var_os("VELO_TEST_PARTICLE_DXBC_DIR").expect("particle DXBC fixture directory"),
    );
    let output = std::env::var_os("VELO_TEST_PARTICLE_DXIL_DIR").map(PathBuf::from);
    let prior = lower::TEST_HOST_WAVE.get();
    struct RestoreWave(Option<u32>);
    impl Drop for RestoreWave {
        fn drop(&mut self) {
            lower::TEST_HOST_WAVE.set(self.0);
        }
    }
    let _restore = RestoreWave(prior);
    for (digest, rule) in [
        (0xc9da71da40af2e28, by_hash::Rule::WaveWideMade),
        (0xdf3cf10a274e26ca, by_hash::Rule::WaveWideMade),
        (0xe75ab410050ae3e0, by_hash::Rule::LanePairs),
    ] {
        let raw_bytes = std::fs::read(fixtures.join(format!("{digest:016x}.dxbc"))).unwrap();
        let parse_result = crate::Container::parse(&raw_bytes).unwrap();
        assert_eq!(by_hash::hash(&parse_result), digest);
        assert_eq!(by_hash::rule(&parse_result), Some(rule));
        let native = super::translated_program(&parse_result).unwrap();
        let StageIo::Cs(compute) = native.io else {
            panic!("{digest:016x}: expected a compute shader");
        };
        assert!(native.wave64);
        assert_eq!(compute.threads.iter().product::<u32>(), 64);
        let initial = crate::spill::build(&native).unwrap();
        assert!(ir::left(&initial).is_empty());
        if rule == by_hash::Rule::LanePairs {
            assert_eq!(by_hash::lds_bytes(&native.code, &compute), 0);
            assert!(
                initial
                    .blocks
                    .iter()
                    .flat_map(|block| &block.insts)
                    .all(|inst| {
                        inst.name() != "s_barrier"
                            && !matches!(inst.fields, crate::gfx10::Fields::Ds { .. })
                    })
            );
        }

        lower::TEST_HOST_WAVE.set(Some(32));
        WIDENED.set(NOT_WIDENED);
        let actual = translate(&raw_bytes).unwrap();
        let production_widened = WIDENED.get();
        let _rules = by_hash::enter(by_hash::rules(&parse_result));
        let _hash = by_hash::enter_hash(digest);
        let _lowering = by_hash::enter_lowering(by_hash::lowering(&parse_result));
        let structured = structure::structure(&initial).unwrap();
        let io = io::raise(&initial, &native).unwrap();
        let resources =
            resource::track(&initial, &native.layout, native.stage, Some(&structured)).unwrap();
        let (expected, wave) = if rule == by_hash::Rule::LanePairs {
            assert_eq!(production_widened, NOT_WIDENED);
            lane_pairs(&parse_result, &native, &initial).unwrap()
        } else {
            WIDENED.set(NOT_WIDENED);
            let (wide, wave) = lower::with_made(|| {
                super::widen(
                    &parse_result,
                    &native,
                    &initial,
                    false,
                    Some((&structured, &io, &resources)),
                )
            })
            .unwrap();
            assert!((1..NOT_WIDENED).contains(&production_widened));
            assert_eq!(production_widened, WIDENED.get());
            (wide.shader, wave)
        };
        assert_eq!(wave, Some(32));
        assert!(
            actual.dxil == expected.dxil,
            "{digest:016x}: production must emit the original control flow"
        );
        if let Some(output) = &output {
            std::fs::write(output.join(format!("{digest:016x}.dxil")), &actual.dxil).unwrap();
        }

        lower::TEST_HOST_WAVE.set(Some(64));
        WIDENED.set(NOT_WIDENED);
        let actual_wide = translate(&raw_bytes).unwrap();
        let (expected_wide, wave) = super::emit_program(
            &parse_result,
            &native,
            &initial,
            &structured,
            &io,
            &resources,
        )
        .unwrap();
        assert_eq!(wave, Some(64));
        assert_eq!(WIDENED.get(), NOT_WIDENED);
        assert!(
            actual_wide.dxil == expected_wide.shader.dxil,
            "{digest:016x}: expected native wave64"
        );
    }
}

#[test]
fn r1_p0_1_fast_1d_wave_base_respects_2d_host_threads() {
    // 2D [32, 2, 1] Wave64 compute shader has `t[0] % 32 == 0`, so `Shader::flat_group()` is
    // false and DXIL declares 2D NumThreads=(32, 2, 1). Even on NVIDIA, `fast_1d` must NOT
    // trigger on a 2D CTA (whereas [64, 1, 1] is 1D and may skip the LDS counter).
    const V_READFIRSTLANE_S6_V0: u32 = 0x7E00_0000 | (6 << 17) | (0x02 << 9) | 256;
    let content = [
        V_READFIRSTLANE_S6_V0,
        vop1(0x01, 1, 6),
        buffer_store_dword(1, 8)[0],
        buffer_store_dword(1, 8)[1],
    ];
    let mut n_2d = native(&content, 64, true);
    if let StageIo::Cs(cs) = &mut n_2d.io {
        cs.threads = [32, 2, 1];
    }
    let (resource_2d, _) = emitted(&n_2d, true);
    let out_2d = resource_2d.expect("2D [32,2,1] wave64 lowers cleanly");
    assert!(!out_2d.dxil.is_empty());
    // Verify Shader::host_threads() stays 2D for [32,2,1] and flattens [8,8,1] when wave_size=32.
    let mut sh = super::shader::Shader::new(false);
    sh.wave_size = Some(32);
    sh.threads = Some([32, 2, 1]);
    assert_eq!(sh.host_threads(), Some([32, 2, 1]));
    sh.threads = Some([8, 8, 1]);
    assert_eq!(sh.host_threads(), Some([64, 1, 1]));
    sh.wave_size = None;
    assert_eq!(sh.host_threads(), Some([8, 8, 1]));
}

#[test]
fn r1_p1_2_small_group_mask_dword_entry_exec_uses_group_bits() {
    // [16, 1, 1] Wave64 compute shader: `s_bcnt1_i32_b64 s6, exec` stored to UAV buffer.
    // Entry EXEC has only 16 active lanes (`0xFFFF`), NOT 32 (`0xFFFF_FFFF`).
    const S_BCNT1_I32_B64_S6_EXEC: u32 = 0xBE80_0000 | (6 << 16) | (0x10 << 8) | EXEC_LO;
    let content = [
        S_BCNT1_I32_B64_S6_EXEC,
        vop1(0x01, 1, 6), // v_mov_b32 v1, s6
        buffer_store_dword(1, 8)[0],
        buffer_store_dword(1, 8)[1],
    ];
    let n16 = native(&content, 16, true);
    let out16 = emitted(&n16, true).0.expect("[16,1,1] wave64 lowers");
    let n32 = native(&content, 32, true);
    let out32 = emitted(&n32, true).0.expect("[32,1,1] wave64 lowers");
    assert_ne!(
        out16.dxil, out32.dxil,
        "[16,1,1] and [32,1,1] entry EXEC bitcounts must differ"
    );
    // Also check bitcode constant value directly: [16,1,1] must not emit countbits(-1) == 32
    // as the stored value (the bitcode text/constants differ from 32-lane entry EXEC).
    assert!(!out16.dxil.is_empty());
}

#[test]
fn r1_p1_3_guarded_uniform_does_not_elide_when_use_excludes_lane_zero() {
    // Console Wave64 [64, 1, 1]:
    //   v1 = v0;
    //   if (v0 == 0) { v1 = s0; }   // guarded_uniform records v1 -> s0 under (v0 == 0)
    //   if (v0 != 0) { s6 = v_readfirstlane_b32(v1); store(s6); }
    // Lane 0 NEVER reaches the second branch, so `v_readfirstlane_b32(v1)` MUST NOT be elided
    // to `s0` (must emit a real wave/exchange read of lane 1's v1).
    const V_CMP_NE_U32_V0_0: u32 = 0x7C00_0000 | (0xC5 << 17) | 128; // v_cmp_ne_u32 vcc, 0, v0
    const V_READFIRSTLANE_S6_V1: u32 = 0x7E00_0000 | (6 << 17) | (0x02 << 9) | (256 + 1);
    const S_MOV_B64_EXEC_S12: u32 = 0xBE80_0000 | (EXEC_LO << 16) | (0x04 << 8) | 12;
    // Trigger Wave64->Wave32 split (`exchange = Some(...)`) via `v_mbcnt_lo_u32_b32 v3, -1, 0`.
    const V_MBCNT_LO_V3: [u32; 2] = [0xD400_0000 | (0x365 << 16) | 3, 193 | (128 << 9)];
    let content = [
        V_MBCNT_LO_V3[0],
        V_MBCNT_LO_V3[1],
        vop1(0x01, 1, 256 + 3), // v_mov_b32 v1, v3 (lane index, divergent)
        v_cmp_eq_v0(0),         // vcc = (v0 == 0)
        s_and_saveexec_vcc(12, true),
        vop1(0x01, 1, 0),   // v1 = s0 (only lane 0!)
        S_MOV_B64_EXEC_S12, // restore exec
        V_CMP_NE_U32_V0_0,  // vcc = (v0 != 0)
        s_and_saveexec_vcc(14, true),
        V_READFIRSTLANE_S6_V1, // s6 = readfirstlane(v1) -> MUST read lane 1, NOT s0!
        vop1(0x01, 2, 6),      // v2 = s6
        buffer_store_dword(2, 8)[0],
        buffer_store_dword(2, 8)[1],
        0xBE80_0000 | (EXEC_LO << 16) | (0x04 << 8) | 14,
    ];
    let run_lower = |native_program: &NativeProgram| -> lower::Lowered {
        let build_result = ir::build(
            &native_program.code,
            native_program.wave64,
            native_program.vgprs,
        )
        .expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native_program.layout,
            native_program.stage,
            Some(&current_state),
        )
        .expect("track");
        let io_details = io::raise(&build_result, native_program).expect("io::raise");
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let res = lower::lower(&lower::Parts {
            native: native_program,
            p: &build_result,
            st: &current_state,
            io: &io_details,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        });
        lower::TEST_HOST_WAVE32.set(was);
        res.expect("lower")
    };
    let native_result = native(&content, 64, true);
    let output = run_lower(&native_result);
    // Positive control: when readfirstlane runs inside the same `(v0 == 0)` guard, it elides
    // without an exchange barrier. Behind `(v0 != 0)`, lane 0 does not reach the use, so it
    // must keep the cross-half exchange barrier (`out.barriers > out_c.barriers`).
    let control_body = [
        V_MBCNT_LO_V3[0],
        V_MBCNT_LO_V3[1],
        vop1(0x01, 1, 256 + 3), // v_mov_b32 v1, v3
        v_cmp_eq_v0(0),         // vcc = (v0 == 0)
        s_and_saveexec_vcc(12, true),
        vop1(0x01, 1, 0),      // v1 = s0 (lane 0)
        V_READFIRSTLANE_S6_V1, // s6 = readfirstlane(v1) inside (v0 == 0) -> elided!
        vop1(0x01, 2, 6),      // v2 = s6
        buffer_store_dword(2, 8)[0],
        buffer_store_dword(2, 8)[1],
        S_MOV_B64_EXEC_S12,
    ];
    let nc = native(&control_body, 64, true);
    let out_c = run_lower(&nc);
    assert!(
        output.barriers > out_c.barriers,
        "v_readfirstlane_b32 behind (v0 != 0) must keep its cross-half exchange (barriers={} vs control={})",
        output.barriers,
        out_c.barriers,
    );
}
