//! SCC of the signed scalar adds (`s_add_i32`, `s_sub_i32`, `s_addk_i32`):
//! the signed overflow of the operation (GFX10 ISA), which a later
//! instruction may read like any other SCC.

use velo_shader::dxbc::Container;
use velo_shader::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use velo_shader::{emit, io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

fn sop2(opcode: u32, target: u32, src0: u32, src1: u32) -> u32 {
    0x8000_0000 | opcode << 23 | target << 16 | src1 << 8 | src0
}

fn sopk(opcode: u32, target: u32, imm: u16) -> u32 {
    0xB000_0000 | opcode << 23 | target << 16 | u32::from(imm)
}

fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x03 << 8 | src0
}

fn s_load_dwordx4(target: u32, base: u32) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | target << 6 | (base >> 1),
        125 << 25,
    ]
}

fn v_mov(target: u32, source: u32) -> u32 {
    0x7E00_0200 | target << 17 | source
}

/// A compute program that makes SCC with `make`, picks 1 or 0 by it
/// (`s_cselect_b32`) and stores the pick through a raw buffer view.
fn assert_translates(contents: &str, make: &[u32]) {
    const S_CSELECT_B32: u32 = 0x0a;
    let mut data_words = vec![s_mov_b32(5, 0x80)];
    data_words.extend_from_slice(&s_load_dwordx4(8, 4));
    data_words.extend_from_slice(make);
    // 129: the inline constant 1, 128: 0.
    data_words.push(sop2(S_CSELECT_B32, 6, 129, 128));
    data_words.push(v_mov(0, 6));
    // buffer_store_dword v0, off, s[8:11], 0
    data_words.extend([0x38 << 26 | 0x1C << 18, 0x80 << 24 | (8 >> 2) << 16]);
    data_words.push(S_ENDPGM);

    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 4,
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
            threads: [1, 1, 1],
        }),
        code: data_words
            .iter()
            .flat_map(|data_word| data_word.to_le_bytes())
            .collect(),
    };
    let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let current_state = structure::structure(&build_result).expect("structure");
    let res = resource::track(
        &build_result,
        &native.layout,
        native.stage,
        Some(&current_state),
    )
    .expect("resource::track");
    let io = io::raise(&build_result, &native).expect("io::raise");
    let container = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };
    let shader = emit::emit(
        &container,
        &native,
        &build_result,
        &current_state,
        &io,
        &res,
    )
    .unwrap_or_else(|error| panic!("{contents} followed by a read of its SCC: {error}"));
    if let Ok(mut v) =
        emit::validator::Validator::load(emit::validator::Validator::default_path().as_deref())
    {
        let mut duplicate = shader.dxil.clone();
        v.validate(&mut duplicate)
            .unwrap_or_else(|error| panic!("{contents} DXIL validation failed: {error}"));
    }
}

#[test]
fn signed_scalar_add_sets_scc() {
    const S_ADD_I32: u32 = 0x02;
    assert_translates("s_add_i32", &[sop2(S_ADD_I32, 7, 0, 1)]);
}

#[test]
fn signed_scalar_sub_sets_scc() {
    const S_SUB_I32: u32 = 0x03;
    assert_translates("s_sub_i32", &[sop2(S_SUB_I32, 7, 0, 1)]);
}

#[test]
fn signed_scalar_addk_sets_scc() {
    const S_ADDK_I32: u32 = 0x0f;
    assert_translates(
        "s_addk_i32",
        &[s_mov_b32(7, 0), sopk(S_ADDK_I32, 7, 0x8000)],
    );
}

/// The emitted test, `((a ^ r) & (b ^ r)) < 0` for an add and
/// `((a ^ b) & (a ^ r)) < 0` for a subtraction (`r` the wrapped result),
/// against Rust's own overflow on the values around the edges.
#[test]
fn overflow_rule_matches_wrapping_arithmetic() {
    let edges = [
        0,
        1,
        2,
        -1,
        -2,
        i32::MAX,
        i32::MAX - 1,
        i32::MIN,
        i32::MIN + 1,
        0x4000_0000,
        -0x4000_0000,
        -0x8000,
        0x7FFF,
    ];
    for edge in edges {
        for this_edge in edges {
            let wrapping_add_result = edge.wrapping_add(this_edge);
            assert_eq!(
                (edge ^ wrapping_add_result) & (this_edge ^ wrapping_add_result) < 0,
                edge.checked_add(this_edge).is_none(),
                "{edge} + {this_edge}"
            );
            let wrapping_sub_result = edge.wrapping_sub(this_edge);
            assert_eq!(
                (edge ^ this_edge) & (edge ^ wrapping_sub_result) < 0,
                edge.checked_sub(this_edge).is_none(),
                "{edge} - {this_edge}"
            );
        }
    }
}
