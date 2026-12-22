//! The tiled cascade shadow programs' three cases (tiled cascade shadow test cases),
//! as small programs of GFX10 words: an early-out through a far jump, scalar phis that only pass
//! one value on, and a scalar pair parked in lanes that hold other scalars elsewhere.

use super::*;

const S_ENDPGM: u32 = 0xBF81_0000;

/// The IR of `words` (a wave64 program that ends with `s_endpgm`).
fn built(data_words: &[u32]) -> Program {
    built_on(data_words, true)
}

fn built_on(data_words: &[u32], wave64: bool) -> Program {
    let mut data_words = data_words.to_vec();
    data_words.push(S_ENDPGM);
    let code: Vec<u8> = data_words
        .iter()
        .flat_map(|data_word| data_word.to_le_bytes())
        .collect();
    build(&code, wave64, 16).expect("ir::build")
}

fn branches_named(program: &Program, name: &str) -> usize {
    program
        .blocks
        .iter()
        .filter(|block| {
            block
                .insts
                .last()
                .is_some_and(|instruction| instruction.name() == name)
        })
        .count()
}

/// A program that leaves early when no lane is below s0, as the console's compiler does when
/// the end of the program is too far for a branch: `s_cbranch_execnz` over a far jump to the
/// end. `extra` are words that go into the far jump's block before it, and `work_at_end` puts an
/// instruction between the jump's target and the end of the program. After it a store that
/// every lane that is still running makes.
fn far_early_out(extra: &[u32], work_at_end: bool) -> Program {
    let remainder = [
        0x7E02_0281, // v_mov_b32 v1, 1
        0x3404_0082, // v_lshlrev_b32 v2, 2, v0
        0x38 << 26 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | 2 << 16 | 1 << 8 | 2, // buffer_store_dword v1, v2, s[8:11], 0 offen
    ];
    let jump = [
        0xBE8E_1F00, // s_getpc_b64 s[14:15]
        0x800E_FF0E,
        4 * (4 + remainder.len() as u32), // s_add_u32 s14, s14, the way to the end
        0x820F_800F,                      // s_addc_u32 s15, s15, 0
        0xBE80_200E,                      // s_setpc_b64 s[14:15]
    ];
    let mut data_words = vec![
        0x7D88_0000,                                     // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A,                                     // s_and_saveexec_b64 s[12:13], vcc
        0xBF89_0000 | (extra.len() + jump.len()) as u32, // s_cbranch_execnz over the jump
    ];
    data_words.extend_from_slice(extra);
    data_words.extend_from_slice(&jump);
    data_words.extend_from_slice(&remainder);
    if work_at_end {
        data_words.push(0x7E06_0281); // v_mov_b32 v3, 1
    }
    built(&data_words)
}

#[test]
fn a_panic_under_with_gone_puts_the_flag_back() {
    let caught = std::panic::catch_unwind(|| with_gone(true, || panic!("inside with_gone")));
    assert!(caught.is_err());
    assert!(!gone_on());
}

#[test]
fn a_far_early_out_is_left_out_by_both_stripped_forms() {
    let far_early_out_result = far_early_out(&[], false);
    assert_eq!(branches_named(&far_early_out_result, "s_cbranch_execnz"), 1);
    let store = |program: &Program| {
        program
            .blocks
            .iter()
            .position(|block| {
                block
                    .insts
                    .iter()
                    .any(|instruction| instruction.name() == "buffer_store_dword")
            })
            .expect("the store")
    };
    for missing in [false, true] {
        let forms = with_gone(missing, || {
            [
                ("early-outs", without_early_outs(&far_early_out_result)),
                ("skips", without_skips(&far_early_out_result, false)),
                ("deep", without_skips(&far_early_out_result, true)),
            ]
        });
        for (name, form) in forms {
            let form = form.unwrap_or_else(|| {
                panic!("without {name}, gone {missing}: the far early-out stays")
            });
            if missing {
                // The mark stays, and `left` sees the early-out and the code behind it.
                assert_eq!(
                    branches_named(&form, "s_cbranch_execnz"),
                    1,
                    "without {name}, gone {missing}"
                );
                let sites = left(&form);
                assert_eq!(sites.len(), 1, "without {name}, gone {missing}");
                let site = &sites[0];
                assert!(site.ends, "without {name}, gone {missing}");
                assert!(site.region[store(&form)], "without {name}, gone {missing}");
                let finish = form
                    .blocks
                    .iter()
                    .position(|block| block.exit == Exit::End)
                    .expect("the end");
                assert!(!site.region[finish], "without {name}, gone {missing}");
            } else {
                // Without the marks the far jump's branch goes, as before.
                assert_eq!(
                    branches_named(&form, "s_cbranch_execnz"),
                    0,
                    "without {name}, gone {missing}"
                );
                assert!(left(&form).is_empty(), "without {name}, gone {missing}");
            }
        }
    }
}

/// [`far_early_out`], with the words between the far jump and the end (instead of the
/// default store) given by `rest`: a load, a loop, a store.
fn far_early_out_over(remainder: &[u32]) -> Program {
    let jump = [
        0xBE8E_1F00, // s_getpc_b64 s[14:15]
        0x800E_FF0E,
        4 * (4 + remainder.len() as u32), // s_add_u32 s14, s14, the way to the end
        0x820F_800F,                      // s_addc_u32 s15, s15, 0
        0xBE80_200E,                      // s_setpc_b64 s[14:15]
    ];
    let mut data_words = vec![
        0x7D88_0000,                     // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A,                     // s_and_saveexec_b64 s[12:13], vcc
        0xBF89_0000 | jump.len() as u32, // s_cbranch_execnz over the jump
    ];
    data_words.extend_from_slice(&jump);
    data_words.extend_from_slice(remainder);
    built(&data_words)
}

/// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` (soffset = null).
const fn s_load_dwordx4(target: u8, base: u8) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | (target as u32) << 6 | (base as u32 >> 1),
        125 << 25,
    ]
}

/// The store of [`far_early_out`]'s rest.
const STORE: [u32; 4] = [
    0x7E02_0281, // v_mov_b32 v1, 1
    0x3404_0082, // v_lshlrev_b32 v2, 2, v0
    0x38 << 26 | 0x1C << 18 | 1 << 12,
    0x80 << 24 | 2 << 16 | 1 << 8 | 2, // buffer_store_dword v1, v2, s[8:11], 0 offen
];

/// A far early-out whose region loads SMEM and loops on a counter: a wave with no lane
/// left leaves the loop at its test (`ways`), so the branch may stay left out.
fn far_early_out_over_a_counted_loop() -> Program {
    let mut remainder = Vec::new();
    remainder.extend_from_slice(&s_load_dwordx4(20, 8));
    remainder.extend_from_slice(&[
        0x7E28_0501,          // v_readfirstlane_b32 s20, v1
        0xBE95_0380,          // s_mov_b32 s21, 0
        0x8015_8115,          // s_add_u32 s21, s21, 1
        0xBF0A_1415,          // s_cmp_lt_u32 s21, s20
        0xBF85_0000 | 0xFFFD, // s_cbranch_scc1 back to the add
    ]);
    remainder.extend_from_slice(&STORE);
    far_early_out_over(&remainder)
}

/// A far early-out whose region loads SMEM and loops for ever: a wave with no lane left
/// would walk it to the iteration limit.
fn far_early_out_over_an_endless_loop() -> Program {
    let mut remainder = Vec::new();
    remainder.extend_from_slice(&s_load_dwordx4(20, 8));
    remainder.push(0xBF82_0000 | 0xFFFD); // s_branch back to the load
    far_early_out_over(&remainder)
}

#[test]
fn a_far_early_out_over_a_load_and_a_counted_loop_keeps_its_mark_and_left() {
    let call_result = far_early_out_over_a_counted_loop();
    let form = with_gone(true, || without_early_outs(&call_result)).expect("left out, as a mark");
    assert_eq!(branches_named(&form, "s_cbranch_execnz"), 1);
    let sites = left(&form);
    assert_eq!(sites.len(), 1);
    let site = &sites[0];
    assert!(site.ends);
    // The structure knows the left-out branch and that its lane bit is EXEC clear.
    let current_state = crate::structure::structure(&form).expect("structure");
    assert!(current_state.left.contains_key(&site.block));
    assert_ne!(
        current_state.left[&site.block],
        crate::structure::Bool::TRUE
    );
}

#[test]
fn a_far_early_out_over_an_endless_loop_is_kept_unfit() {
    let call_result = far_early_out_over_an_endless_loop();
    assert!(with_gone(true, || without_early_outs(&call_result)).is_none());
}

#[test]
fn a_strict_endless_loop_keeps_its_skip_even_as_a_mark() {
    let content = [0xBF82_0000 | 0xFFFF]; // s_branch to itself
    let mut data_words = vec![
        0x7D88_0000,                        // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A,                        // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | content.len() as u32, // s_cbranch_execz past the body
    ];
    data_words.extend_from_slice(&content);
    data_words.extend_from_slice(&STORE[..2]);
    data_words.extend_from_slice(&STORE[2..]);
    data_words.push(0xBEFE_040C); // s_mov_b64 exec, s[12:13]
    let built_result = built(&data_words);
    assert_eq!(branches_named(&built_result, "s_cbranch_execz"), 1);
    assert!(
        with_gone(true, || without_skips(&built_result, true)).is_none(),
        "the strict endless loop keeps its skip"
    );
}

#[test]
fn what_follows_a_left_out_far_early_out_is_the_code_every_lane_runs() {
    let far_early_out_result = far_early_out(&[], false);
    let form = without_early_outs(&far_early_out_result).expect("left out");
    let stores = |program: &Program| {
        let store = |block: &Block| {
            block
                .insts
                .iter()
                .any(|instruction| instruction.name() == "buffer_store_dword")
        };
        program.blocks.iter().position(store).expect("the store")
    };
    let stores_result = stores(&form);
    assert!(
        form.blocks[stores_result].preds.len() == 1,
        "reached by one way only"
    );
    let earlier = form.blocks[stores_result].preds[0];
    assert_eq!(form.blocks[earlier].exit, Exit::Jump(stores_result));
    assert!(left(&form).is_empty());
}

#[test]
fn a_far_jump_that_does_work_is_not_an_early_out() {
    for (name, p) in [
        ("work in the jump", far_early_out(&[0xBE94_0385], false)), // s_mov_b32 s20, 5
        ("work at the target", far_early_out(&[], true)),
    ] {
        assert_eq!(branches_named(&p, "s_cbranch_execnz"), 1, "{name}");
        assert!(without_early_outs(&p).is_none(), "{name}");
        assert!(without_skips(&p, false).is_none(), "{name}");
        assert!(without_skips(&p, true).is_none(), "{name}");
    }
}

/// `if (t < s0) { park s[20:21]; if (s1 == 0) {..} else {..}; take it back }` and a read of
/// s[20:21] after the join, as the console's compiler leaves a parked scalar across an inner
/// branch. `then` is the inner branch's first arm; the second one leaves the parked scalar alone.
fn parked_across_an_inner_branch(then: u32) -> Program {
    let content = [
        0xBE96_0414, // s_mov_b64 s[22:23], s[20:21]
        0xBF06_8001, // s_cmp_eq_u32 s1, 0
        0xBF85_0002, // s_cbranch_scc1 to the second arm
        then,
        0xBF82_0001, // s_branch to the join
        0xBE98_0382, // s_mov_b32 s24, 2
        0xBE94_0416, // s_mov_b64 s[20:21], s[22:23]
    ];
    let mut data_words = vec![
        0xBE94_0406,                        // s_mov_b64 s[20:21], s[6:7]
        0x7D88_0000,                        // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A,                        // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | content.len() as u32, // s_cbranch_execz past the body
    ];
    data_words.extend_from_slice(&content);
    data_words.extend_from_slice(&[
        0xBEFE_040C, // s_mov_b64 exec, s[12:13]
        0x7E02_0214, // v_mov_b32 v1, s20
    ]);
    built(&data_words)
}

#[test]
fn a_skip_whose_scalars_pass_an_inner_branch_unchanged_is_left_out() {
    // (s22 comes back through a phi of the inner join whose two arguments are copies of one
    // value: only `deep` follows it)
    let call_result = parked_across_an_inner_branch(0xBE96_0314); // s_mov_b32 s22, s20
    assert_eq!(branches_named(&call_result, "s_cbranch_execz"), 1);
    assert!(without_skips(&call_result, false).is_none());
    let deep = without_skips(&call_result, true).expect("left out");
    assert_eq!(branches_named(&deep, "s_cbranch_execz"), 0);
}

#[test]
fn a_skip_whose_scalar_an_inner_branch_changes_is_kept() {
    let call_result = parked_across_an_inner_branch(0xBE96_0387); // s_mov_b32 s22, 7
    assert_eq!(branches_named(&call_result, "s_cbranch_execz"), 1);
    for missing in [false, true] {
        assert!(
            with_gone(missing, || without_skips(&call_result, false)).is_none(),
            "gone {missing}"
        );
        assert!(
            with_gone(missing, || without_skips(&call_result, true)).is_none(),
            "gone {missing}"
        );
    }
}

#[test]
fn a_skip_whose_scalars_pass_an_inner_branch_unchanged_is_left_out_as_a_mark_too() {
    let call_result = parked_across_an_inner_branch(0xBE96_0314); // s_mov_b32 s22, s20
    assert!(with_gone(true, || without_skips(&call_result, false)).is_none());
    let deep = with_gone(true, || without_skips(&call_result, true)).expect("left out");
    assert_eq!(left(&deep).len(), 1);
}

/// `if (t < s0) { s20 = a lane's value; loop s21 times }` where the loop is bounded by a scalar
/// counter, in front of a region that reads a lane and has a loop.
fn a_loop_bounded_by_a_counter() -> Program {
    let data_words = [
        0x7D88_0000,          // v_cmp_gt_u32 vcc, s0, v0
        0xBE8C_246A,          // s_and_saveexec_b64 s[12:13], vcc
        0xBF88_0000 | 5,      // s_cbranch_execz past the body
        0x7E28_0501,          // v_readfirstlane_b32 s20, v1
        0xBE95_0380,          // s_mov_b32 s21, 0
        0x8015_8115,          // s_add_u32 s21, s21, 1
        0xBF0A_1415,          // s_cmp_lt_u32 s21, s20
        0xBF85_0000 | 0xFFFD, // s_cbranch_scc1 back to the add
        0xBEFE_040C,          // s_mov_b64 exec, s[12:13]
    ];
    built(&data_words)
}

#[test]
fn a_skip_before_a_counted_loop_that_reads_a_lane_is_kept_even_as_a_mark() {
    let call_result = a_loop_bounded_by_a_counter();
    assert_eq!(branches_named(&call_result, "s_cbranch_execz"), 1);
    let plain = without_skips(&call_result, true);
    assert!(
        plain.is_none(),
        "the cautious half of the stall guard keeps it"
    );
    let marked = with_gone(true, || without_skips(&call_result, true));
    assert!(marked.is_none(), "marks do not open the guard");
    let (open, _) = without_stall_guard(|| without_skips(&call_result, true));
    assert!(open.is_some(), "the guard is what kept it");
}

/// `v_writelane_b32 vN, sX, K`.
fn writelane(number: u32, x: u32, lane: u32) -> Vec<u32> {
    vec![0xD761_0000 | number, (128 + lane) << 9 | x]
}

/// `v_readlane_b32 sX, vN, K`.
fn readlane(x: u32, number: u32, lane: u32) -> Vec<u32> {
    vec![0xD760_0000 | x, (128 + lane) << 9 | (256 + number)]
}

fn parked(data_words: &[Vec<u32>]) -> Program {
    built(&data_words.concat())
}

fn instructions<'a>(program: &'a Program, name: &str) -> Vec<&'a Inst> {
    program
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter(|item| item.name() == name)
        .collect()
}

fn regs<T>(of: &[(Reg, T)]) -> Vec<Reg> {
    of.iter().map(|item| item.0).collect()
}

#[test]
fn a_pair_parked_in_lanes_that_hold_other_scalars_elsewhere_moves_as_a_pair() {
    // s[20:21] goes into lanes 4 and 5 of v10 and comes back into s[22:23]; later lane 4
    // holds s30 for a while: no lane of the two is the pair's alone
    let parked_result = parked(&[
        writelane(10, 20, 4),
        writelane(10, 21, 5),
        vec![0x7E04_0281], // v_mov_b32 v2, 1
        readlane(22, 10, 4),
        readlane(23, 10, 5),
        writelane(10, 30, 4),
        readlane(31, 10, 4),
    ]);
    let wide = instructions(&parked_result, "s_mov_b64");
    let [save, restore] = wide[..] else {
        panic!("one pair save and one pair restore: {} moves", wide.len())
    };
    assert_eq!(regs(&save.reads), [Reg::S(20), Reg::S(21)]);
    assert_eq!(regs(&restore.writes), [Reg::S(22), Reg::S(23)]);
    assert_eq!(regs(&restore.reads), regs(&save.writes));
    // the single scalar has its own lane register, not the pair's
    let narrow = instructions(&parked_result, "s_mov_b32");
    let lone_save = narrow
        .iter()
        .find(|this_narrow| regs(&this_narrow.reads) == [Reg::S(30)])
        .expect("the save of s30");
    let lone_restore = narrow
        .iter()
        .find(|this_narrow| regs(&this_narrow.writes) == [Reg::S(31)])
        .expect("the restore into s31");
    assert_eq!(regs(&lone_restore.reads), regs(&lone_save.writes));
    assert!(
        regs(&lone_save.writes)
            .iter()
            .all(|item| !regs(&save.writes).contains(item))
    );
}

#[test]
fn a_pair_parked_for_a_wave32_program_stays_two_scalars() {
    let data_words = [
        writelane(10, 20, 4),
        writelane(10, 21, 5),
        vec![0x7E04_0281], // v_mov_b32 v2, 1
        readlane(22, 10, 4),
        readlane(23, 10, 5),
        writelane(10, 30, 4),
        readlane(31, 10, 4),
    ];
    let built_on_result = built_on(&data_words.concat(), false);
    assert!(instructions(&built_on_result, "s_mov_b64").is_empty());
    assert_eq!(instructions(&built_on_result, "s_mov_b32").len(), 6);
}

#[test]
fn a_parked_pair_another_save_or_restore_shares_stays_two_scalars() {
    let cases = [
        (
            "a lone restore of the lane",
            vec![
                writelane(10, 20, 4),
                writelane(10, 21, 5),
                readlane(22, 10, 4),
                readlane(23, 10, 5),
                readlane(24, 10, 4),
            ],
        ),
        (
            "another save of the lane on one path to the restore",
            vec![
                writelane(10, 20, 4),
                writelane(10, 21, 5),
                vec![0xBF06_8001, 0xBF85_0002], // s_cmp_eq_u32 s1, 0 and s_cbranch_scc1 over the save
                writelane(10, 30, 4),
                readlane(22, 10, 4),
                readlane(23, 10, 5),
            ],
        ),
    ];
    for (name, data_words) in cases {
        let parked_result = parked(&data_words);
        assert!(
            instructions(&parked_result, "s_mov_b64").is_empty(),
            "{name}"
        );
        assert!(
            !instructions(&parked_result, "s_mov_b32").is_empty(),
            "{name}"
        );
    }
}

#[test]
fn an_entry_skip_over_a_group_barrier_meets_there_before_testing_exec_again() {
    let program = |content: &[u32]| {
        let mut data_words = vec![0x7D84_0080, 0xBE94_246A, 0xBF88_0000 | content.len() as u32];
        data_words.extend_from_slice(content);
        data_words.push(0xBEFE_0414);
        built(&data_words)
    };
    let met = reconverge_entry_barrier(&program(&[0x7E02_0281, 0xBF8A_0000, 0x7E04_0282]))
        .expect("an entry skip over the barrier");
    let Exit::Branch {
        taken: meeting,
        not_taken: writer,
    } = met.blocks[0].exit
    else {
        panic!("{:?}", met.blocks[0].exit);
    };
    assert_eq!(met.blocks[writer].exit, Exit::Jump(meeting));
    let names: Vec<_> = met.blocks[meeting].insts.iter().map(Inst::name).collect();
    assert_eq!(names, ["s_barrier", "s_cbranch_execz"]);
    let Exit::Branch {
        taken: skip,
        not_taken: reader,
    } = met.blocks[meeting].exit
    else {
        panic!("{:?}", met.blocks[meeting].exit);
    };
    assert_eq!(met.blocks[reader].exit, Exit::Jump(skip));
    assert_eq!(met.blocks[reader].insts[0].name(), "v_mov_b32");
    assert!(reconverge_entry_barrier(&program(&[0xBF8A_0000, 0xBF8A_0000])).is_none());
    assert!(reconverge_entry_barrier(&program(&[0xBEFE_0414, 0xBF8A_0000])).is_none());
}

#[test]
fn valu_accumulator_ops_include_dst_in_operand_reads() {
    // VOP3 encodings of VOP2 ops (0x100 + vop2_op) writing v3..v10 with scalar sources s0, s1.
    let vop3_vop2 = |vop2_operation: u32, vdst: u32| -> [u32; 2] {
        [
            0xD400_0000 | ((0x100 + vop2_operation) << 16) | vdst,
            1 << 9,
        ]
    };
    let mut data_words = Vec::new();
    let cases: &[(u32, u8, &str, bool)] = &[
        (0x2B, 3, "v_fmac_f32", true),
        (0x1F, 4, "v_mac_f32", true),
        (0x06, 5, "v_mac_legacy_f32", true),
        (0x36, 6, "v_fmac_f16", true),
        (0x3C, 7, "v_pk_fmac_f16", true),
        (0x02, 8, "v_dot2c_f32_f16", true),
        (0x0D, 9, "v_dot4c_i32_i8", true),
        (0x32, 10, "v_add_f16", true),
        (0x03, 11, "v_add_f32", false),
    ];
    for &(operation, vdst, _, _) in cases {
        data_words.extend_from_slice(&vop3_vop2(operation, u32::from(vdst)));
    }
    // v_cvt_f16_f32 v12, s0 (VOP1 0x00a) and v_fma_mixlo_f16 v13, s0, s1, s2 (VOP3P 0x021)
    data_words.push(0x7E00_0000 | (12 << 17) | (0x00A << 9));
    data_words.extend_from_slice(&[0xCC21_000D, (1 << 9) | (2 << 18)]);
    let built_result = built(&data_words);
    for (index, &(_, vdst, name, expects_target)) in cases.iter().enumerate() {
        let instruction = &built_result.blocks[0].insts[index];
        assert_eq!(instruction.name(), name);
        let operations = operand_reads(&built_result, instruction);
        assert_eq!(
            operations.contains(&Reg::V(vdst)),
            expects_target,
            "{name}: operand_reads = {operations:?}"
        );
    }
    let cvt = &built_result.blocks[0].insts[cases.len()];
    assert_eq!(cvt.name(), "v_cvt_f16_f32");
    assert!(operand_reads(&built_result, cvt).contains(&Reg::V(12)));
    let mix = &built_result.blocks[0].insts[cases.len() + 1];
    assert_eq!(mix.name(), "v_fma_mixlo_f16");
    assert!(operand_reads(&built_result, mix).contains(&Reg::V(13)));
    assert!(keeps_dst_bits("v_fmac_legacy_f32"));
    assert!(!keeps_dst_bits("v_cvt_f32_f16"));
    assert!(!keeps_dst_bits("v_cmp_lt_f16"));
}
