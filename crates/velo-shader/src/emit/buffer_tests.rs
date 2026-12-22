//! Typed buffer accesses as the console's buffer unit makes them, after
//! Buffer lowering tests:
//!
//! - Normalized buffer codes load as the float nearest their quotient
//!   (`lower.rs` `norm_quotient`, `exact_norm`). The
//!   method itself is checked for every code of every width it takes, on
//!   the CPU, by a model of the emitted arithmetic (`u32` integers,
//!   conversions of integers below 2^24 to `f32`).
//! - d16 data through a typed view of an integer format the program picks
//!   from the view heap keeps its 16 bits (`lower.rs` `integer_view`,
//!   `shader.rs` `VIEW_INTEGER`).
//!
//! On Windows, synthetic console programs are translated and run on the
//! host GPU and on WARP, their results compared bit for bit.

/// `(Q, r)`: `Q = floor(a * 2^32 / d)` as the translation computes it in
/// 32 bits, `d = 2^w - 1`, and the remainder of `a * (2^32 mod d)` by `d`.
fn quotient(number: u32, w: u32) -> (u32, u32) {
    let d = (1u64 << w) - 1;
    let (kk, r) = ((1u64 << 32) / d, (1u64 << 32) % d);
    let mut wrapping_mul_result = number.wrapping_mul(kk as u32);
    let mut rem = number;
    if r != 1 {
        let result = number.wrapping_mul(r as u32);
        wrapping_mul_result = wrapping_mul_result.wrapping_add(result / d as u32);
        rem = result % d as u32;
    }
    (wrapping_mul_result, rem)
}

/// A model of `Lower::norm_quotient` (widths but 11 and 12).
fn model_quotient(number: u32, w: u32) -> u32 {
    let (q, _) = quotient(number, w);
    let top = ((q >> 8) as f32).to_bits();
    let e = top >> 23;
    let shift = if q < 1 << 24 {
        0
    } else {
        e.wrapping_sub(127 + 15)
    };
    let up = (q << 1) >> shift & 1;
    let m = (q >> shift) + up;
    let factor = f32::from_bits((shift + 127 - 32) << 23);
    (m as f32 * factor).to_bits()
}

/// A model of `Lower::exact_norm`.
fn model_exact(number: u32, w: u32) -> u32 {
    let d = (1u64 << w) - 1;
    let kk = (1u64 << 32) / d;
    let (mut q, mut rem) = quotient(number, w);
    let mut bias = 127 + 23 - 32u32;
    if kk < 1 << 24 && q < 1 << 24 {
        let t = rem << 8;
        q = (q << 8) | (t / d as u32);
        rem = t % d as u32;
        bias = 127 + 23 - 40;
    }
    let shift = 1 + (25..32).filter(|&bit| q >= 1 << bit).count() as u32;
    let mant = q >> shift;
    let half = q >> (shift - 1) & 1;
    let remainder = (q & ((1 << (shift - 1)) - 1)) | rem;
    let up = half & if remainder != 0 { 1 } else { mant & 1 };
    let mant = mant + up;
    let carry = mant >> 24;
    let mant = mant >> carry;
    let bit_pattern = (bias + shift + carry) << 23 | (mant & 0x7F_FFFF);
    if number == 0 { 0 } else { bit_pattern }
}

/// The bits of the float nearest to `a / d`, ties to even, by exact
/// integer comparison of the candidates around the host's quotient.
fn nearest(number: u32, this_number: u32) -> u32 {
    if number == 0 {
        return 0;
    }
    let f = (f64::from(number) / f64::from(this_number)) as f32;
    // |m * 2^e * d - a| as an exact rational over 2^-e: compare
    // |m * d - a * 2^-e| at a common scale (the floats here lie in (0, 1)).
    let error = |bit_pattern: u32| -> u128 {
        let (exp, frac) = (bit_pattern >> 23 & 0xFF, bit_pattern & 0x7F_FFFF);
        let m = u128::from(frac | 0x80_0000);
        let k = 150 - exp; // value = m / 2^k
        let lhs = m * u128::from(this_number);
        let rhs = u128::from(number) << k;
        lhs.abs_diff(rhs)
    };
    let bits = f.to_bits();
    let mut best = bits;
    for item in [bits - 1, bits + 1] {
        let (ec, eb) = (error(item), error(best));
        if ec < eb || (ec == eb && item & 1 == 0) {
            best = item;
        }
    }
    best
}

/// Every code of every width from 2 to 16 gives the nearest float by the
/// method `norm_quotient` takes for its width, and by `exact_norm` for any.
#[test]
fn normalized_quotients_are_nearest_for_every_code() {
    for w in 2..=16u32 {
        let d = (1u32 << w) - 1;
        for index in 0..d {
            let expected = nearest(index, d);
            let exact = model_exact(index, w);
            assert_eq!(
                exact, expected,
                "exact_norm: {w}-bit code {index}: {exact:#010x}, want {expected:#010x}"
            );
            if !matches!(w, 11 | 12) {
                let actual = model_quotient(index, w);
                assert_eq!(
                    actual, expected,
                    "norm_quotient: {w}-bit code {index}: {actual:#010x}, want {expected:#010x}"
                );
            }
        }
    }
}

/// Synthetic Wave64 compute programs adapted from upstream #6131 and #6509. These
/// exercise split-wave loop-barrier and LDS counter-atomic guards on a simulated
/// Wave32 host without requiring a GPU dispatch.
mod split_wave_tests {
    use super::super::emit;
    use super::super::{
        HostShader, lane_pairs, lower, paired_or_refused, paired_or_refused_for,
        validator::Validator,
    };
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{Container, ShaderError, io, ir, resource, structure};
    use std::env;

    const EMPTY: Container<'static> = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };

    fn with_host_wave32<R>(enabled: bool, callback: impl FnOnce() -> R) -> R {
        struct Restore(Option<bool>);
        impl Drop for Restore {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _restore = Restore(lower::TEST_HOST_WAVE32.replace(Some(enabled)));
        callback()
    }

    fn with_host_wave<R>(lanes: Option<u32>, callback: impl FnOnce() -> R) -> R {
        struct Restore(Option<u32>);
        impl Drop for Restore {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE.set(self.0);
            }
        }
        let _restore = Restore(lower::TEST_HOST_WAVE.replace(lanes));
        callback()
    }

    /// One console wave. Load the output UAV from the table in s4, pass s0..s3
    /// to the body in v1..v4, and store the result in v0 at byte zero.
    fn compute(content: &[u32], lds_bytes: u32) -> NativeProgram {
        let mut data_words = vec![
            0xBE85_0380, // s_mov_b32 s5, 0
            0xF408_0202, // s_load_dwordx4 s[8:11], s[4:5], 0
            125 << 25,
        ];
        for index in 0..4 {
            data_words.push(0x7E00_0200 | (index + 1) << 17 | index); // v_mov_b32 v(i+1), s(i)
        }
        data_words.extend_from_slice(content);
        data_words.extend([
            0xE070_0000, // buffer_store_dword v0, off, s[8:11], 0
            0x8002_0000,
            0xBF81_0000, // s_endpgm
        ]);
        NativeProgram {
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
                rsrc2: 5 << 1 | lds_bytes.div_ceil(512) << 15,
                threads: [64, 1, 1],
            }),
            code: data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect(),
        }
    }

    fn validate(shader: &HostShader) {
        match Validator::load(Validator::default_path().as_deref()) {
            Ok(mut v) => v
                .validate(&mut shader.dxil.clone())
                .expect("DXIL validation"),
            Err(error) if env::var_os("VELO_DXIL").is_some() => panic!("VELO_DXIL: {error}"),
            Err(_) => {}
        }
    }

    fn paired(native: &NativeProgram, program: &ir::Program) -> HostShader {
        let (shader, wave) = lane_pairs(&EMPTY, native, program).expect("lane pairs");
        assert_eq!(wave, Some(32));
        assert_eq!(shader.lds_meetings, [0, 0]);
        shader
    }

    /// Check the hazard in the original lowering independently of the emitter's
    /// choice. Only the loop-barrier cases should switch to the paired form.
    fn check_selection(content: &[u32], lds_bytes: u32, loop_barrier: bool) -> HostShader {
        let native = compute(content, lds_bytes);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let io = io::raise(&build_result, &native).expect("IO");
        with_host_wave32(true, || {
            let split = lower::lower(&lower::Parts {
                native: &native,
                p: &build_result,
                st: &current_state,
                io: &io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
            .expect("split lowering");
            assert_eq!(split.loop_barriers, loop_barrier);
            assert_eq!(split.wave_size, Some(32));
            if lds_bytes != 0 {
                assert!(split.lds_meetings[0] > 0, "{:?}", split.lds_meetings);
            }
            let emitted =
                emit(&EMPTY, &native, &build_result, &current_state, &io, &res).expect("emit");
            if loop_barrier {
                assert_ne!(emitted.dxil, split.dxil);
                assert_eq!(emitted, paired(&native, &build_result));
            } else {
                assert_eq!(emitted.dxil, split.dxil);
                assert_eq!(emitted.lds_meetings, split.lds_meetings);
            }
            validate(&emitted);
            emitted
        })
    }

    /// Save EXEC and jump past the head on the first iteration. On subsequent
    /// iterations s[12:13] excludes lanes that have already left.
    const HEAD: [u32; 4] = [
        0xBE8E_047E, // s_mov_b64 s[14:15], exec
        0xBE8C_047E, // s_mov_b64 s[12:13], exec
        0xBF82_0001, // s_branch past the head
        0x87FE_0C00, // s_and_b64 exec, s[0:1], s[12:13]
    ];

    const LANE_NUMBER: [u32; 4] = [
        0xD765_0005,
        126 | 128 << 9, // v_mbcnt_lo_u32_b32 v5, exec_lo, 0
        0xD766_0005,
        127 | 261 << 9, // v_mbcnt_hi_u32_b32 v5, exec_hi, v5
    ];

    fn straight_line() -> Vec<u32> {
        let mut content = LANE_NUMBER.to_vec();
        content.extend([
            0x340C_0A82, // v_lshlrev_b32 v6, 2, v5
            0xD834_0000,
            0x0000_0506, // ds_write_b32 v6, v5
            0xD8D8_0000,
            0x0900_0006, // ds_read_b32 v9, v6
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        ]);
        content
    }

    #[test]
    fn straight_line_group_memory_keeps_two_host_waves() {
        check_selection(&straight_line(), 256, false);
    }

    fn lane_number_names(threads: [u32; 3], nvidia: bool) -> Vec<String> {
        let mut content = LANE_NUMBER.to_vec();
        content.push(0x7E00_0305);
        let mut native = compute(&content, 0);
        native.io = StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads,
        });
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let io = io::raise(&build_result, &native).expect("IO");
        let was = lower::TEST_HOST_NVIDIA.replace(Some(nvidia));
        let shader = with_host_wave32(true, || {
            emit(&EMPTY, &native, &build_result, &current_state, &io, &res)
        });
        lower::TEST_HOST_NVIDIA.set(was);
        let shader = shader.expect("emit");
        validate(&shader);
        lower::int_image_load_tests::dxil_names(&shader.dxil)
    }

    #[test]
    fn a_wave64_lane_number_on_nvidia_comes_straight_from_the_flat_thread_index() {
        for threads in [[64, 1, 1], [32, 2, 1], [16, 4, 1]] {
            let names = lane_number_names(threads, true);
            assert!(
                names
                    .iter()
                    .any(|name| name == "dx.op.flattenedThreadIdInGroup.i32"),
                "{threads:?}: {names:?}"
            );
            assert!(
                !names
                    .iter()
                    .any(|name| name == "dx.op.waveReadLaneFirst.i32"
                        || name == "dx.op.waveGetLaneIndex"),
                "{threads:?}: {names:?}"
            );
        }
    }

    #[test]
    fn a_wave64_lane_number_off_nvidia_keeps_the_wave_base() {
        let names = lane_number_names([64, 1, 1], false);
        assert!(
            names
                .iter()
                .any(|name| name == "dx.op.waveReadLaneFirst.i32"),
            "{names:?}"
        );
    }

    /// The lowest remaining lane leaves each round. The two halves run 32
    /// and 64 rounds respectively. The optional barrier has its own block.
    fn rank_loop(barrier: bool) -> Vec<u32> {
        let mut content = HEAD.to_vec();
        if barrier {
            content.extend([0xBF8A_0000, 0xBF82_0000]); // s_barrier, s_branch +0
        }
        content.extend([
            0xD765_0008,
            126 | 128 << 9, // v_mbcnt_lo_u32_b32 v8, exec_lo, 0
            0xD766_0008,
            127 | 264 << 9, // v_mbcnt_hi_u32_b32 v8, exec_hi, v8
            0x7C00_0000 | 0xC2 << 17 | 8 << 9 | 128, // v_cmp_eq_u32 vcc, 0, v8
            0xBE80_246A,    // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,    // s_andn2_b64 s[12:13], s[12:13], exec
            if barrier { 0xBF85_FFF5 } else { 0xBF85_FFF7 }, // s_cbranch_scc1 head
            0xBEFE_040E,    // s_mov_b64 exec, s[14:15]
        ]);
        content
    }

    #[test]
    fn explicit_barrier_in_a_divergent_loop_takes_lane_pairs() {
        let native = compute(&rank_loop(true), 0);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let barrier = build_result
            .blocks
            .iter()
            .position(|block| {
                block
                    .insts
                    .iter()
                    .any(|instruction| instruction.name() == "s_barrier")
            })
            .expect("explicit barrier");
        assert!(!lower::own_loop_tests(&current_state).unwrap()[barrier]);
        assert!(lower::own_loop_blocks(&current_state).unwrap()[barrier]);

        // The EXEC join is in the barrier block. The first split lowering cannot
        // exchange that mask there. Exercise the emitter's retries, whose local
        // lane count still leaves the explicit barrier inside the loop.
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let io = io::raise(&build_result, &native).expect("IO");
        with_host_wave32(true, || {
            let emitted =
                emit(&EMPTY, &native, &build_result, &current_state, &io, &res).expect("emit");
            assert_eq!(emitted, paired(&native, &build_result));
            validate(&emitted);
        });
    }

    /// An explicit `s_barrier` inside a per-lane loop test on a single-wave LDS shader:
    /// the direct split lowering succeeds with `loop_barriers = true`, and `emit` switches
    /// to lane pairs so the two 32-lane halves cannot deadlock at the loop barrier.
    #[test]
    fn explicit_barrier_in_a_divergent_loop_test_takes_lane_pairs() {
        let mut content = vec![0x7E0A_0280]; // v_mov_b32 v5, 0
        content.extend(HEAD);
        content.extend([
            0xBF8A_0000,                      // s_barrier
            0x4A0A_0A81,                      // v_add_nc_u32 v5, 1, v5
            0x7C00_0000 | (0xC1 << 17) | 261, // v_cmp_lt_u32 vcc, v5, v0
            0xBE80_246A,                      // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,                      // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF9,                      // s_cbranch_scc1 head
            0xBEFE_040E,                      // s_mov_b64 exec, s[14:15]
            0x7E00_0305,                      // v_mov_b32 v0, v5
        ]);
        let native = compute(&content, 64);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let barrier = build_result
            .blocks
            .iter()
            .position(|block| {
                block
                    .insts
                    .iter()
                    .any(|instruction| instruction.name() == "s_barrier")
            })
            .expect("explicit barrier");
        assert!(lower::own_loop_tests(&current_state).unwrap()[barrier]);
        assert!(lower::own_loop_blocks(&current_state).unwrap()[barrier]);
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let io = io::raise(&build_result, &native).expect("IO");
        with_host_wave32(true, || {
            let split = lower::lower(&lower::Parts {
                native: &native,
                p: &build_result,
                st: &current_state,
                io: &io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
            .expect("split lowering");
            assert!(split.loop_barriers);
            assert_eq!(split.wave_size, Some(32));
            let emitted =
                emit(&EMPTY, &native, &build_result, &current_state, &io, &res).expect("emit");
            assert_ne!(emitted.dxil, split.dxil);
            assert_eq!(emitted, paired(&native, &build_result));
            validate(&emitted);
        });
    }

    #[test]
    fn refused_pairing_fails_on_wave32_but_preserves_the_wave64_retry() {
        // Supply distinguishable shaders to the selection policy. A real pairing
        // refusal need not depend on a particular unsupported instruction.
        let split = check_selection(&straight_line(), 256, false);
        let native = compute(&rank_loop(false), 0);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let pairs = paired(&native, &build_result);
        let digest = 0x0123_4567_89ab_cdef;
        for host32 in [true, false] {
            let choose = |attempt| paired_or_refused(Ok(split.clone()), attempt, digest, host32);
            assert_eq!(choose(None), Ok(split.clone()));
            assert_eq!(
                choose(Some(Ok((pairs.clone(), Some(32))))),
                Ok(pairs.clone())
            );
            let refusal = |subject| {
                (
                    Err(ShaderError::Unsupported {
                        offset: 0,
                        what: subject,
                    }),
                    subject,
                )
            };
            for (attempted, reason) in [
                refusal("lane pairs: a write to memory other than the thread group's"),
                refusal("a per-lane descriptor written where some lanes may keep the old one"),
                (Ok((pairs.clone(), Some(64))), "64-lane waves"),
            ] {
                let result = choose(Some(attempted));
                if !host32 {
                    assert_eq!(result, Ok(split.clone()));
                    continue;
                }
                let Err(ShaderError::Unsupported { what: subject, .. }) = result else {
                    panic!("expected Wave32 refusal for {reason}");
                };
                for detail in ["0123456789abcdef", "loop", "32-lane", reason] {
                    assert!(
                        subject.contains(detail),
                        "{detail:?} missing from {subject:?}"
                    );
                }
            }
            let counter_refused = paired_or_refused_for(
                Ok(split.clone()),
                Some(Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "lane pairs: shared memory read and written, or written twice, inside a per-lane branch",
                })),
                digest,
                host32,
                "multiple returning LDS counter atomics",
            );
            if !host32 {
                assert_eq!(counter_refused, Ok(split.clone()));
            } else {
                let Err(ShaderError::Unsupported { what: subject, .. }) = counter_refused else {
                    panic!("expected Wave32 refusal for split_lds_atomics");
                };
                for detail in [
                    "0123456789abcdef",
                    "multiple returning LDS counter atomics",
                    "32-lane",
                ] {
                    assert!(
                        subject.contains(detail),
                        "{detail:?} missing from {subject:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn guarded_lds_writes_after_returning_counters_pair_end_to_end_on_wave32_host() {
        let content = [
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
            0xD880_000C,
            0x0800_0705, // ds_add_rtn_u32 v8, v5, v7 offset:12
            0x7D8A_0080, // v_cmp_eq_u32 vcc, 0, v0
            0xBE94_246A, // s_and_saveexec_b64 s[20:21], vcc
            0xD838_0302,
            0x0008_0700,
            0x88FE_7E14, // s_or_b64 exec, s[20:21], exec
        ];
        let native = compute(&content, 64);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let io = io::raise(&build_result, &native).expect("IO");
        with_host_wave(Some(32), || {
            let emitted = emit(&EMPTY, &native, &build_result, &current_state, &io, &res)
                .expect("guarded writes in one straight per-lane branch pair one write at a time");
            assert_eq!(emitted, paired(&native, &build_result));
            validate(&emitted);
        });
    }

    #[test]
    fn refused_split_lds_atomics_pairing_fails_end_to_end_on_wave32_host() {
        let content = [
            0x7E0A_0280,
            0xD880_0008,
            0x0700_0005,
            0xD880_000C,
            0x0800_0705,
            0x7D8A_0080,
            0xBE94_246A,
            0xD84C_0010,
            0x0000_0700,
            0x88FE_7E14,
        ];
        let native = compute(&content, 64);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let io = io::raise(&build_result, &native).expect("IO");
        with_host_wave(Some(32), || {
            let err = lane_pairs(&EMPTY, &native, &build_result)
                .expect_err("lane_pairs should refuse a per-lane compare-exchange loop on LDS");
            assert!(
                matches!(err, ShaderError::Unsupported { what, .. } if what.starts_with("lane pairs:")),
                "{err:?}"
            );
            let refused = emit(&EMPTY, &native, &build_result, &current_state, &io, &res)
                .expect_err("Wave32 host must refuse unsafe split_lds_atomics");
            assert!(
                matches!(refused, ShaderError::Unsupported { what, .. }
                    if what.contains("multiple returning LDS counter atomics") && what.contains("lane pairs refused")),
                "{refused:?}"
            );
        });
        with_host_wave(Some(64), || {
            with_host_wave32(true, || {
                let fallback = emit(&EMPTY, &native, &build_result, &current_state, &io, &res)
                    .expect("Wave64 host retry preserves split fallback");
                assert!(fallback.lds_meetings[0] > 0);
            });
        });
    }

    /// P1-3: returning LDS counter detection covers exchange/CAS ops (`ds_wrxchg_rtn_b32`,
    /// `ds_cmpst_rtn_b32`) and a single returning atomic inside a loop, while leaving a single
    /// non-loop returning atomic unflagged.
    #[test]
    fn returning_lds_counter_detection_covers_exchange_cas_and_loop_atomics() {
        // Two non-add returning atomics: ds_wrxchg_rtn_b32 + ds_cmpst_rtn_b32.
        let two_other = [
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD8B4_0008,
            0x0700_0005, // ds_wrxchg_rtn_b32 v7, v5, v0 offset:8
            0xD8C0_000C,
            0x0807_0005, // ds_cmpst_rtn_b32 v8, v5, v0, v7 offset:12
        ];
        let native = compute(&two_other, 64);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        assert!(super::super::has_multi_returning_lds_counters(
            &build_result
        ));

        // Single returning atomic outside any loop -> safe (not multi).
        let single_straight = [
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
        ];
        let native = compute(&single_straight, 64);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        assert!(!super::super::has_multi_returning_lds_counters(
            &build_result
        ));

        // Single returning atomic inside a loop -> flagged (executes multiple times).
        let single_in_loop = [
            0xBE80_0382, // s_mov_b32 s0, 2
            0x7E0A_0280, // v_mov_b32 v5, 0
            // loop:
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
            0x8080_8100, // s_sub_u32 s0, s0, 1
            0xBF06_8000, // s_cmp_eq_u32 s0, 0
            0xBF84_FFFB, // s_cbranch_scc0 loop (-5 words -> ds_add_rtn_u32)
        ];
        let native = compute(&single_in_loop, 64);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        assert!(super::super::has_multi_returning_lds_counters(
            &build_result
        ));
    }

    /// P1-4: a multi-wave (128-thread) compute shader with `s_barrier` inside a per-lane loop
    /// also sets `loop_barriers = true` on a split Wave32 host so it routes through `lane_pairs`
    /// instead of shipping a deadlocking split form.
    #[test]
    fn multi_wave_loop_barrier_flags_and_pairs_on_wave32() {
        let mut content = vec![0x7E0A_0280]; // v_mov_b32 v5, 0
        content.extend(HEAD);
        content.extend([
            0xBF8A_0000,                      // s_barrier
            0x4A0A_0A81,                      // v_add_nc_u32 v5, 1, v5
            0x7C00_0000 | (0xC1 << 17) | 261, // v_cmp_lt_u32 vcc, v5, v0
            0xBE80_246A,                      // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,                      // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF9,                      // s_cbranch_scc1 head
            0xBEFE_040E,                      // s_mov_b64 exec, s[14:15]
            0x7E00_0305,                      // v_mov_b32 v0, v5
        ]);
        let mut native = compute(&content, 64);
        if let StageIo::Cs(cs) = &mut native.io {
            cs.threads = [128, 1, 1];
        }
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let io = io::raise(&build_result, &native).expect("IO");
        with_host_wave(Some(32), || {
            let lower_result = lower::lower(&lower::Parts {
                native: &native,
                p: &build_result,
                st: &current_state,
                io: &io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
            .expect("split lower");
            assert!(
                lower_result.loop_barriers,
                "multi-wave group with s_barrier in per-lane loop must set loop_barriers"
            );
            assert_ne!(lower_result.wave_size, Some(64));
            let emitted = emit(&EMPTY, &native, &build_result, &current_state, &io, &res)
                .expect("multi-wave loop_barriers should pair cleanly");
            assert_ne!(emitted.dxil, lower_result.dxil);
            assert_eq!(emitted, paired(&native, &build_result));
            validate(&emitted);
        });
    }

    /// Both of the upstream readback programs must translate. The DXIL checks
    /// here cover their masked LDS accesses, not device memory ordering.
    #[test]
    fn paired_masked_peer_exchanges_keep_group_memory() {
        for peer in [
            &[0x3A10_0AA0][..],          // n ^ 32, on the same host thread
            &[0x4A10_0A81, 0x3610_10BF], // (n + 1) & 63, on another thread
        ] {
            let mut content = LANE_NUMBER.to_vec();
            content.extend([
                0x340C_0A82, // v6 = n * 4
                0x4A0E_0B02, // v7 = n + v2
            ]);
            content.extend_from_slice(peer);
            content.extend([
                0x4A14_1102,                             // v10 = peer + v2
                0x3410_1082,                             // v8 = peer * 4
                0x7C00_0000 | 0xC1 << 17 | 1 << 9 | 261, // v_cmp_lt_u32 vcc, v5, v1
                0xBE8C_246A,                             // s_and_saveexec_b64 s[12:13], vcc
                0xD834_0000,
                0x0000_0706, // ds_write_b32 v6, v7
                0xD8D8_0000,
                0x0900_0008,                              // ds_read_b32 v9, v8
                0xBF8C_C07F,                              // s_waitcnt lgkmcnt(0)
                0xBEFE_040C,                              // s_mov_b64 exec, s[12:13]
                0x7C00_0000 | 0xC5 << 17 | 10 << 9 | 265, // v_cmp_ne_u32 vcc, v9, v10
                0xBE90_106A,                              // s_bcnt1_i32_b64 s16, vcc
                0x7E00_0210,                              // v_mov_b32 v0, s16
            ]);
            let native = compute(&content, 256);
            let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
            let shader = paired(&native, &build_result);
            let names = lower::int_image_load_tests::dxil_names(&shader.dxil);
            assert!(names.iter().any(|name| name == "lds"), "{names:?}");
            validate(&shader);
        }
    }

    /// Two returning LDS counter atomics in straight-line code (as in CS_Visibility,
    /// 369cbe906ea72764, which assigns emitter sort-key prefixes and sorted-buffer base
    /// offsets on separate LDS dwords). Two 32-lane host waves race independently at each
    /// atomic and can interleave in different orders, so the single console wave must pair.
    #[test]
    fn multiple_returning_lds_counter_atomics_take_lane_pairs() {
        for (op0, op1) in [(0xD880_0008u32, 0xD880_000Cu32), (0xD884_0008, 0xD884_000C)] {
            // 0xD880 = ds_add_rtn_u32 (opcode 0x20), 0xD884 = ds_sub_rtn_u32 (opcode 0x21).
            let content = [
                0x7E0A_0280, // v_mov_b32 v5, 0
                0x4A0C_0181, // v_add_nc_u32 v6, 1, v0
                op0,
                0x0700_0005, // ds_{add,sub}_rtn_u32 v7, v5, v0 offset:8
                op1,
                0x0800_0605, // ds_{add,sub}_rtn_u32 v8, v5, v6 offset:12
                0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
                0x4A00_1107, // v_add_nc_u32 v0, v7, v8
            ];
            let native = compute(&content, 64);
            let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
            let current_state = structure::structure(&build_result).expect("structure");
            let res = resource::track(
                &build_result,
                &native.layout,
                native.stage,
                Some(&current_state),
            )
            .expect("resources");
            let io = io::raise(&build_result, &native).expect("IO");
            with_host_wave32(true, || {
                let split = lower::lower(&lower::Parts {
                    native: &native,
                    p: &build_result,
                    st: &current_state,
                    io: &io,
                    res: &res,
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    prims: Vec::new(),
                    mesh_stride: 0,
                })
                .expect("split lowering");
                assert!(!split.loop_barriers);
                assert!(split.split_lds_atomics);
                assert!(split.lds_meetings[0] > 0, "{:?}", split.lds_meetings);
                let emitted =
                    emit(&EMPTY, &native, &build_result, &current_state, &io, &res).expect("emit");
                assert_ne!(emitted.dxil, split.dxil);
                assert_eq!(emitted, paired(&native, &build_result));
                validate(&emitted);
            });
            with_host_wave32(false, || {
                let wave64 = lower::lower(&lower::Parts {
                    native: &native,
                    p: &build_result,
                    st: &current_state,
                    io: &io,
                    res: &res,
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    prims: Vec::new(),
                    mesh_stride: 0,
                })
                .expect("wave64 lowering");
                assert!(!wave64.split_lds_atomics);
                assert_eq!(wave64.wave_size, Some(64));
            });
        }
    }

    #[test]
    fn single_returning_lds_counter_atomic_keeps_two_host_waves() {
        let content = [
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x7E00_0307, // v_mov_b32 v0, v7
        ];
        check_selection(&content, 64, false);
    }
}

/// The wave-wide retry ([`super::super::widen`]) of SCC of a mask operation joined with a
/// scalar test behind a per-lane skip, in thread groups of one console wave and of several,
/// with and without a group barrier in the skipped region (`barrier_in_wide`).
mod widen_barrier_tests {
    use super::super::emit;
    use super::super::{BARRIER_IN_WIDE, HostShader, lower, validator::Validator};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{ShaderError, io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_BARRIER: u32 = 0xBF8A_0000;
    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;

    const fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x03 << 8 | src0
    }

    const fn s_load_dwordx4(target: u32, base: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | target << 6 | (base >> 1),
            125 << 25,
        ]
    }

    fn scc_after_skip(wave64: bool, barrier: bool) -> Vec<u32> {
        let (saveexec, and, or) = if wave64 {
            (0x24, 0x0F, 0x11)
        } else {
            (0x3C, 0x0E, 0x10)
        };
        let mut content = vec![
            // v_cmp_eq_u32 vcc, 0, v0
            0x7C00_0000 | 0xC2 << 17 | 128,
            // s_and_saveexec s20, vcc
            0xBE80_0000 | 20 << 16 | saveexec << 8 | VCC_LO,
            // s_cbranch_execz over the region
            0xBF80_0000 | 8 << 16 | (1 + u32::from(barrier)),
            // s_and s22, vcc, exec
            0x8000_0000 | and << 23 | 22 << 16 | EXEC_LO << 8 | VCC_LO,
        ];
        if barrier {
            content.push(S_BARRIER);
        }
        content.extend([
            // s_cselect_b32 s23, 1, 0
            0x8000_0000 | 0x0A << 23 | 23 << 16 | 128 << 8 | 129,
            // s_or exec, exec, s20
            0x8000_0000 | or << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_mov_b32 v0, s23
            0x7E00_0000 | 0x001 << 9 | 23,
        ]);
        content
    }

    fn make_native(content: &[u32], threads: u32, wave64: bool) -> NativeProgram {
        let mut data_words = vec![s_mov_b32(5, 0x80)];
        data_words.extend_from_slice(&s_load_dwordx4(8, 4));
        data_words.extend_from_slice(content);
        // buffer_store_dword v0, off, s[8:11], 0
        data_words.extend([0x38 << 26 | 0x1C << 18, 0x80 << 24 | (8 >> 2) << 16]);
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

    fn emitted(content: &[u32], threads: u32, wave64: bool) -> Result<HostShader, ShaderError> {
        let native = make_native(content, threads, wave64);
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
        let container = crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        let shader = emit(
            &container,
            &native,
            &build_result,
            &current_state,
            &io,
            &res,
        )?;
        if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
            let mut duplicate = shader.dxil.clone();
            v.validate(&mut duplicate).expect("DXIL validation failed");
        }
        Ok(shader)
    }

    #[test]
    fn the_test_program_joins_an_scc_of_a_mask_operation() {
        let content = scc_after_skip(false, false);
        let p = {
            let mut data_words = vec![s_mov_b32(5, 0x80)];
            data_words.extend_from_slice(&s_load_dwordx4(8, 4));
            data_words.extend_from_slice(&content);
            data_words.push(S_ENDPGM);
            data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        let build_result = ir::build(&p, false, 8).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        assert!(
            !current_state.scc_some.is_empty(),
            "no SCC of a mask operation in the test program"
        );
    }

    #[test]
    fn an_scc_join_in_a_group_of_one_wave_is_taken_wave_wide() {
        for (threads, wave64) in [(32, false), (64, true)] {
            for barrier in [false, true] {
                let emitted_result = emitted(&scc_after_skip(wave64, barrier), threads, wave64);
                assert!(
                    emitted_result.is_ok(),
                    "{threads} threads, wave64 {wave64}, barrier {barrier}: {:?}",
                    emitted_result.err()
                );
            }
        }
    }

    #[test]
    fn an_scc_join_in_a_group_of_several_waves_without_a_barrier_is_taken_wave_wide() {
        for (threads, wave64) in [(128, false), (128, true)] {
            let emitted_result = emitted(&scc_after_skip(wave64, false), threads, wave64);
            assert!(
                emitted_result.is_ok(),
                "{threads} threads, wave64 {wave64}: {:?}",
                emitted_result.err()
            );
        }
    }

    #[test]
    fn an_scc_join_before_a_group_barrier_in_several_waves_is_taken_wave_wide() {
        for (threads, wave64) in [(128, false), (128, true)] {
            let mut content = scc_after_skip(wave64, false);
            content.push(S_BARRIER);
            let emitted_result = emitted(&content, threads, wave64);
            assert!(
                emitted_result.is_ok(),
                "{threads} threads, wave64 {wave64}: {:?}",
                emitted_result.err()
            );
        }
    }

    #[test]
    fn an_scc_join_around_a_group_barrier_in_several_waves_is_refused_not_widened() {
        for (threads, wave64) in [(64, false), (128, false), (128, true)] {
            let content = scc_after_skip(wave64, true);
            let native = make_native(&content, threads, wave64);
            let build_result =
                ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let current_state = structure::structure(&build_result).expect("structure");
            let res = resource::track(
                &build_result,
                &native.layout,
                native.stage,
                Some(&current_state),
            )
            .expect("resource::track");
            let io = io::raise(&build_result, &native).expect("io::raise");
            let container = crate::dxbc::Container {
                digest: [0; 16],
                version: (0, 0),
                size: 0,
                parts: Vec::new(),
                raw: &[],
            };
            let previous = lower::TEST_HOST_WAVE32.replace(Some(false));
            let direct = super::super::widen(
                &container,
                &native,
                &build_result,
                false,
                Some((&current_state, &io, &res)),
            );
            lower::TEST_HOST_WAVE32.set(previous);
            assert_eq!(
                direct.err(),
                Some(BARRIER_IN_WIDE),
                "{threads} threads, wave64 {wave64}: widen must refuse barrier inside widened branch"
            );
            let emitted_result = emitted(&content, threads, wave64);
            match emitted_result {
                Err(ShaderError::Unsupported { .. }) => {}
                another => panic!(
                    "{threads} threads, wave64 {wave64}: {:?}",
                    another.map(|_| "translated")
                ),
            }
        }
    }
}

#[cfg(windows)]
mod gpu {
    use super::super::SLOT_STRIDES;
    use super::super::SLOT_TABLES;
    use super::super::WIDENED;
    use super::super::emit;
    use super::super::host::GPU_TEST_LOCK;
    use super::super::shader::HEAP_HANDLES;
    use crate::native::MeshIo;
    use std::env;
    use std::mem;
    use std::mem::ManuallyDrop;
    use std::ptr;
    use std::slice;
    use std::sync::Mutex;
    use std::thread;
    use std::time::Instant;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    use super::super::host::Host;
    use super::super::{HostShader, lower, validator};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    /// SOP1 `s_mov_b32 sdst, src0`.
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` (soffset = null).
    const fn s_load_dwordx4(target: u8, base: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (target as u32) << 6 | (base as u32 >> 1),
            125 << 25,
        ]
    }

    /// VOP1 `op vdst, src0` (`src0`: 0..105 = SGPR, 256..511 = VGPR).
    const fn vop1(operation: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (operation as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    /// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:byte_off`.
    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    /// MTBUF `op vdata, off, s[srsrc:srsrc+3], 0 format:format` (at byte 0).
    const fn mtbuf(operation: u8, vdata: u8, srsrc: u8, format: u8) -> [u32; 2] {
        [
            0x3A << 26 | (format as u32 & 0x7F) << 19 | (operation as u32 & 7) << 16,
            0x80 << 24
                | (operation as u32 >> 3 & 1) << 21
                | (srsrc as u32 >> 2 & 0x1F) << 16
                | (vdata as u32) << 8,
        ]
    }

    const fn sgpr(number: u8) -> u16 {
        number as u16
    }

    const fn vgpr(number: u8) -> u16 {
        256 + number as u16
    }

    /// MUBUF `op vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen] offset:byte_off`
    /// (soffset the inline constant 0).
    const fn mubuf(
        operation: u8,
        vdata: u8,
        vaddr: u8,
        srsrc: u8,
        idxen: bool,
        byte_off: u16,
    ) -> [u32; 2] {
        [
            0x38 << 26
                | (operation as u32 >> 7 & 1) << 25
                | (operation as u32 & 0x7F) << 18
                | (idxen as u32) << 13
                | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], s<soffset>`.
    const fn s_load_dwordx4_at(target: u8, base: u8, soffset: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (target as u32) << 6 | (base as u32 >> 1),
            (soffset as u32) << 25,
        ]
    }

    /// A one-thread console compute program: 4 dwords of root constants in
    /// `s0..s3` (copied to `v1..v4`), the descriptor of a raw buffer from a
    /// table (user data `s4`) in `s[8:11]`; runs `body`, then stores `v0` to
    /// byte 0 of the buffer. Translated, and validated where `dxil.dll` is.
    fn build_valu_cs(content: &[u32]) -> HostShader {
        build_cs(content, false)
    }

    /// [`build_valu_cs`], with `heap` the view heap's address in `s6` (a
    /// `ResourceHeap` parameter; the body sets `s7`), for descriptors the
    /// body picks from it.
    fn build_cs(content: &[u32], heap: bool) -> HostShader {
        build_cs_full(content, heap, [1, 1, 1], false, false, None, |_| {})
    }

    /// [`build_cs`] for `threads`, a wave64 program with `wave64`; `emitted`: through
    /// [`super::super::emit`] (its retries included, such as taking per-lane branches
    /// wave-wide), else lowered once.
    fn build_cs_with(
        content: &[u32],
        heap: bool,
        threads: [u32; 3],
        wave64: bool,
        emitted: bool,
    ) -> HostShader {
        build_cs_full(content, heap, threads, wave64, emitted, None, |_| {})
    }

    fn build_cs_with_table_entry(
        content: &[u32],
        heap: bool,
        extra_uav: Option<u32>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        build_cs_full(content, heap, [1, 1, 1], false, false, extra_uav, check)
    }

    fn build_cs_full(
        content: &[u32],
        heap: bool,
        threads: [u32; 3],
        wave64: bool,
        emitted: bool,
        extra_uav: Option<u32>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        let mut data_words = vec![s_mov_b32(5, 0x80)];
        data_words.extend_from_slice(&s_load_dwordx4(8, 4));
        for index in 0..4u8 {
            data_words.push(vop1(0x001, index + 1, sgpr(index)));
        }
        data_words.extend_from_slice(content);
        data_words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        data_words.push(S_ENDPGM);
        let mut native = NativeProgram {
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
                rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
                threads,
            }),
            code: data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect(),
        };
        if let Some(table_offset_dwords) = extra_uav {
            native.used.push(UsedResource {
                table_offset_dwords,
                ..native.used[0]
            });
        }
        if heap {
            native.layout.push(RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 6,
                slot: 2,
            });
            native.io = StageIo::Cs(ComputeIo {
                rsrc2: 8 << 1, // 8 user SGPRs: s0..s7
                threads,
            });
        }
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
        if emitted {
            let container = crate::dxbc::Container {
                digest: [0; 16],
                version: (0, 0),
                size: 0,
                parts: Vec::new(),
                raw: &[],
            };
            let shader = emit(
                &container,
                &native,
                &build_result,
                &current_state,
                &io,
                &res,
            )
            .expect("emit");
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                let mut duplicate = shader.dxil.clone();
                v.validate(&mut duplicate).expect("DXIL validation failed");
            }
            return shader;
        }
        let lower_result = lower::lower(&lower::Parts {
            native: &native,
            p: &build_result,
            st: &current_state,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        check(&lower_result);
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: lower_result.dxil,
            user_data: lower_result.user_data,
            global_sampler_regs: false,
            static_samplers: Vec::new(),
            samplers: lower_result.samplers,
            root_cbvs: lower_result.root_cbvs,
            root_srvs: lower_result.root_srvs,
            root_uavs: lower_result.root_uavs,
            store_provenance: lower_result.store_provenance,
            root_indexed_views: res.root_indexed_views.clone(),
            half_views: lower_result.half_views,
            half_accesses: lower_result.half_accesses,
            lds_meetings: lower_result.lds_meetings,
            constant_reads: lower_result.constant_reads,
            slot_views: lower_result.slot_views,
            flat_tables: lower_result.flat_tables,
            promo_cbvs: lower_result.promo_cbvs,
            static_views: lower_result.static_views,
        };
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            let mut duplicate = shader.dxil.clone();
            v.validate(&mut duplicate).expect("DXIL validation failed");
        }
        shader
    }

    /// Stores `v1` to the buffer, then reads it back into `v0` with the
    /// tbuffer load `op` in buffer format `format`.
    fn tbuffer_load_of_v1(operation: u8, format: u8) -> HostShader {
        let mut content = buffer_store_dword(1, 8, 0).to_vec();
        content.extend(mtbuf(operation, 0, 8, format));
        build_valu_cs(&content)
    }

    #[test]
    fn scalar_uint_table_uav_emits_integer_load_and_full_mask_store() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let _lowering = enter_lowering(Lowering {
            uint_buffer: Some((4, 480)),
            ..Lowering::default()
        });
        for (dword, format, type_id) in [(480, 0x105, "i32"), (484, 0x409, "f32")] {
            let mut content = vec![vop1(0x001, 5, 128)]; // element 0
            let mut descriptor = s_load_dwordx4(12, 4);
            descriptor[1] |= dword * 4;
            content.extend(descriptor);
            content.extend(mubuf(0x07, 1, 5, 12, true, 0));
            content.extend(mubuf(0x00, 0, 5, 12, true, 0));
            // Put the next descriptor inside the same declared UAV range; it is not the UINT view.
            build_cs_with_table_entry(&content, false, Some(480), |lowered| {
                assert_eq!(
                    lowered.typed_buffer_accesses,
                    [
                        (
                            format!("dx.op.bufferStore.{type_id}"),
                            [0x100a, format],
                            Some(15)
                        ),
                        (
                            format!("dx.op.bufferLoad.{type_id}"),
                            [0x100a, format],
                            None
                        ),
                    ],
                    "table dword {dword}"
                );
            });
        }
    }

    /// One GPU test at a time (several at once on WARP have hung or
    /// crashed the test process in earlier test runs).
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn device(warp: bool) -> Result<Host, String> {
        let err = |error: windows::core::Error| error.message().to_string();
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                if let Some(created) = &device
                    && let Ok(adapter) =
                        factory.EnumAdapterByLuid::<IDXGIAdapter1>(created.GetAdapterLuid())
                    && let Ok(descriptor) = adapter.GetDesc1()
                    && (descriptor.Flags & 2 != 0
                        || (descriptor.VendorId == 0x1414 && descriptor.DeviceId == 0x8c))
                {
                    return Err("the default device is the software adapter".to_owned());
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut sm).cast(),
                    size_of_val(&sm) as u32,
                )
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
            }
            Ok(Host { device })
        }
    }

    fn buffer(
        device: &ID3D12Device,
        raw_bytes: u64,
        heap: D3D12_HEAP_TYPE,
        current_state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        let props = D3D12_HEAP_PROPERTIES {
            Type: heap,
            ..Default::default()
        };
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: raw_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe {
            device.CreateCommittedResource(
                &props,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                current_state,
                None,
                &mut resource,
            )
        }
        .expect("CreateCommittedResource");
        resource.expect("a buffer")
    }

    fn transition(
        resource: &ID3D12Resource,
        states: D3D12_RESOURCE_STATES,
        destination: D3D12_RESOURCE_STATES,
    ) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResource: unsafe { mem::transmute_copy(resource) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: states,
                    StateAfter: destination,
                }),
            },
        }
    }

    /// What the view heap holds besides the raw view of the buffer at slot
    /// 0: at `slot`, a typed view of `format` of 4 elements, and the host's
    /// table of strides by slot ([`super::super::SLOT_STRIDES`]) its
    /// `stride` there. An unordered view of the buffer from byte 64 (for
    /// stores; the translation reads a view the program picks from the heap
    /// and does not write as a shader resource), or with `read` a shader
    /// resource view of other memory whose first two dwords are those.
    #[derive(Clone, Copy)]
    struct Typed {
        slot: u32,
        format: DXGI_FORMAT,
        stride: u32,
        read: Option<[u32; 2]>,
    }

    /// Runs `shader` once per case (the case in its root constants) on
    /// `host`; the dword it stores, per case. The table's list (t252), the
    /// shifts (t253) and every other root view the translation declares
    /// read zeros (the table's descriptor is the raw view at heap slot 0),
    /// but the table of strides, which holds `typed`'s.
    fn run(
        host: &Host,
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
    ) -> Result<Vec<u32>, String> {
        let (root, pipeline_state) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let n = cases.len() as u64;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the
        // list's resources outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|error| error.to_string())?;
            let allocation: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| error.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                .map_err(|error| error.to_string())?;
            let target = buffer(
                device,
                256,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let zeros = buffer(
                device,
                1 << 16,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_COMMON,
            );
            let back = buffer(
                device,
                4 * n.max(1),
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|error| error.to_string())?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(&target, None, Some(&uav), cpu);
            for this_index in 1..16 {
                let location = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + this_index * step,
                };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), location);
            }
            let strides = buffer(
                device,
                1 << 16,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let mut null_mut_result = ptr::null_mut();
            strides
                .Map(0, None, Some(&mut null_mut_result))
                .map_err(|error| error.to_string())?;
            ptr::write_bytes(null_mut_result.cast::<u8>(), 0, 1 << 16);
            let mut _source = None;
            if let Some(this_typed) = typed {
                null_mut_result
                    .cast::<u32>()
                    .add(this_typed.slot as usize)
                    .write(this_typed.stride);
                let location = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + this_typed.slot as usize * step,
                };
                match this_typed.read {
                    None => {
                        let resource_view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: this_typed.format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    FirstElement: 8,
                                    NumElements: 4,
                                    ..Default::default()
                                },
                            },
                        };
                        device.CreateUnorderedAccessView(
                            &target,
                            None,
                            Some(&resource_view),
                            location,
                        );
                    }
                    Some(data_words) => {
                        let buffer_result = buffer(
                            device,
                            256,
                            D3D12_HEAP_TYPE_UPLOAD,
                            D3D12_RESOURCE_STATE_GENERIC_READ,
                        );
                        let mut result = ptr::null_mut();
                        buffer_result
                            .Map(0, None, Some(&mut result))
                            .map_err(|error| error.to_string())?;
                        ptr::write_bytes(result.cast::<u8>(), 0, 256);
                        ptr::copy_nonoverlapping(data_words.as_ptr(), result.cast::<u32>(), 2);
                        buffer_result.Unmap(0, None);
                        let resource_view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: this_typed.format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV {
                                    FirstElement: 0,
                                    NumElements: 4,
                                    ..Default::default()
                                },
                            },
                        };
                        device.CreateShaderResourceView(
                            &buffer_result,
                            Some(&resource_view),
                            location,
                        );
                        _source = Some(buffer_result);
                    }
                }
            }
            strides.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pipeline_state);
            // Root views after the user data, by slot then kind, as
            // `Host::root_signature_for` declares them.
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&root_cbv| (root_cbv, 0))
                .chain(shader.root_srvs.iter().map(|&root_srv| (root_srv, 1)))
                .chain(shader.root_uavs.iter().map(|&root_uav| (root_uav, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (this_index, &(slot, category)) in views.iter().enumerate() {
                let parameter = 1 + this_index as u32;
                match category {
                    0 => list.SetComputeRootConstantBufferView(parameter, zero_va),
                    1 if slot == SLOT_STRIDES => list.SetComputeRootShaderResourceView(
                        parameter,
                        strides.GetGPUVirtualAddress(),
                    ),
                    1 => list.SetComputeRootShaderResourceView(parameter, zero_va),
                    _ => {
                        let buffer_result = buffer(
                            device,
                            1 << 16,
                            D3D12_HEAP_TYPE_DEFAULT,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        );
                        list.SetComputeRootUnorderedAccessView(
                            parameter,
                            buffer_result.GetGPUVirtualAddress(),
                        );
                        scratch.push(buffer_result);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            for (this_index, case) in cases.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for item in &shader.user_data {
                    ud[item.index as usize] = match (item.root, item.slot) {
                        (RootType::Constants, 0) => case[item.dword as usize],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        another => return Err(format!("unexpected user data {another:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, 4 * this_index as u64, &target, 0, 4);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|error| error.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|error| error.to_string())?)]);
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .map_err(|error| error.to_string())?;
            queue.Signal(&fence, 1).map_err(|error| error.to_string())?;
            let begin = Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(error) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {error}"));
                }
                if begin.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                thread::yield_now();
            }
            let mut null_mut_result = ptr::null_mut();
            back.Map(0, None, Some(&mut null_mut_result))
                .map_err(|error| error.to_string())?;
            let output = slice::from_raw_parts(null_mut_result.cast::<u32>(), cases.len()).to_vec();
            back.Unmap(0, None);
            Ok(output)
        }
    }

    /// [`run`] on the hardware adapter and WARP (those there are), checking
    /// each result with `check(backend, case, result)`.
    fn run_cases(shader: &HostShader, cases: &[[u32; 4]], check: impl FnMut(&str, [u32; 4], u32)) {
        run_cases_with(shader, cases, None, check);
    }

    /// [`run_cases`] with a typed view in the heap ([`Typed`]).
    fn run_cases_with(
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        mut check: impl FnMut(&str, [u32; 4], u32),
    ) {
        let _one = GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(error) => {
                    eprintln!("no SM 6.6 {label} device ({error}); skipped");
                    continue;
                }
            };
            let actual =
                run(&host, shader, cases, typed).unwrap_or_else(|error| panic!("{label}: {error}"));
            for (case, actual) in cases.iter().zip(actual) {
                check(label, *case, actual);
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
    }

    /// Codes of the normalized formats sampled below: every code of up to
    /// 10 bits; for 16 bits a stride, the RX 6700 XT's division misses
    /// (257, 261, ...) and the ends.
    fn normalized_codes(bit_pattern: u32) -> Vec<u32> {
        if bit_pattern <= 10 {
            return (0..1 << bit_pattern).collect();
        }
        let edges = [
            1, 2, 3, 255, 256, 257, 261, 265, 269, 511, 512, 1000, 0x7FFF, 0x8000, 0x8001, 0xFFFE,
            0xFFFF,
        ];
        (0..=0xFFFF).step_by(257).chain(edges).collect()
    }

    /// A normalized format's ends load as exactly 1.0 and -1.0, the signed
    /// formats' two lowest codes both -1.0.
    #[test]
    fn normalized_buffer_formats_load_their_ends_exactly() {
        // tbuffer_load_format_x; (format, dword stored, value loaded).
        let cases: &[(u8, u32, f32)] = &[
            (1, 0xFF, 1.0),   // 8_UNORM
            (7, 0xFFFF, 1.0), // 16_UNORM
            (2, 0x7F, 1.0),   // 8_SNORM: the top, the one above the lowest, the lowest
            (2, 0x81, -1.0),
            (2, 0x80, -1.0),
            (8, 0x7FFF, 1.0), // 16_SNORM
            (8, 0x8001, -1.0),
            (8, 0x8000, -1.0),
        ];
        for &(format, stored, expected) in cases {
            let shader = tbuffer_load_of_v1(0, format);
            run_cases(&shader, &[[stored, 0, 0, 0]], |backend, _, actual| {
                assert_eq!(
                    actual,
                    expected.to_bits(),
                    "{backend}: format {format} of {stored:#x} = {actual:#010x}, want {expected}"
                );
            });
        }
    }

    /// A typed-format d16 load writes two channels per register. Odd loads
    /// zero the upper half of the last result and preserve the following VGPR.
    #[test]
    fn tbuffer_d16_load_packs_float_and_integer_channels() {
        let payload = [0x4000_3c00, 0x3555_c200, 0xface_cafe, 0];
        for (format, packed) in [(71, payload), (69, payload)] {
            // 16_16_16_16_FLOAT and UINT, respectively.
            for (channels, expected) in [
                (1, [0x0000_3c00, payload[1], payload[2]]),
                (2, [packed[0], payload[1], payload[2]]),
                (3, [packed[0], 0x0000_c200, payload[2]]),
                (4, [packed[0], packed[1], payload[2]]),
            ] {
                for (register, want) in expected.into_iter().enumerate() {
                    let mut content = buffer_store_dword(1, 8, 0).to_vec();
                    content.extend(buffer_store_dword(2, 8, 4));
                    content.extend(mtbuf(7 + channels, 1, 8, format));
                    content.push(vop1(0x001, 0, vgpr(register as u8 + 1)));
                    run_cases(
                        &build_valu_cs(&content),
                        &[payload],
                        |backend, _, actual| {
                            assert_eq!(
                                actual, want,
                                "{backend}, format {format}, {channels} channels, VGPR {register}"
                            );
                        },
                    );
                }
            }
        }
    }

    /// Every normalized code loads as the float nearest its exact quotient,
    /// as the console's buffer unit converts it, not as the host divides:
    /// unsigned and signed, 8, 10 (the x channel of 2_10_10_10) and 16
    /// bits, the signed formats' two lowest codes -1.0.
    #[test]
    fn normalized_buffer_formats_load_correctly_rounded_quotients() {
        // (format, bits, signed): 8_UNORM, 16_UNORM, 8_SNORM, 16_SNORM,
        // 2_10_10_10_UNORM and _SNORM.
        for (format, bit_pattern, signed) in [
            (1u8, 8u32, false),
            (7, 16, false),
            (2, 8, true),
            (8, 16, true),
            (50, 10, false),
            (51, 10, true),
        ] {
            let shader = tbuffer_load_of_v1(0, format);
            let cases: Vec<[u32; 4]> = normalized_codes(bit_pattern)
                .iter()
                .map(|&item| [item, 0, 0, 0])
                .collect();
            run_cases(&shader, &cases, |backend, [a, ..], actual| {
                // The magnitude's nearest quotient, its sign; the ends 1.0
                // and -1.0 (and the lowest code -1.0 too).
                let (m, d, negative) = if signed {
                    let top = (1i32 << (bit_pattern - 1)) - 1;
                    let s = (((a << (32 - bit_pattern)) as i32) >> (32 - bit_pattern)).max(-top);
                    (s.unsigned_abs(), top as u32, s < 0)
                } else {
                    (a, (1u32 << bit_pattern) - 1, false)
                };
                let q = if m == d {
                    1.0f32.to_bits()
                } else {
                    super::nearest(m, d)
                };
                let expected = if negative { q | 0x8000_0000 } else { q };
                let sign = if signed { "signed" } else { "unsigned" };
                assert_eq!(
                    actual, expected,
                    "{backend}: {bit_pattern}-bit {sign} normalized {a:#x} loads as {actual:#010x}, want {expected:#010x}"
                );
            });
        }
    }

    /// A title truncates `x * (2^n - 1)` back to the code it stored (a
    /// material index read from a vertex colour's alpha, as
    /// `v_mul_legacy_f32` by 255.0 then `v_cvt_u32_f32`): every code comes
    /// back as itself, which a quotient one ulp low breaks.
    #[test]
    fn normalized_codes_truncate_back_to_themselves() {
        for (format, bit_pattern) in [(1u8, 8u32), (7, 16)] {
            let factor = (((1u32 << bit_pattern) - 1) as f32).to_bits();
            let mut content = buffer_store_dword(1, 8, 0).to_vec();
            content.extend(mtbuf(0, 0, 8, format));
            // v_mul_legacy_f32 v0, literal, v0; v_cvt_u32_f32 v0, v0.
            content.extend([0x07 << 25 | 0xFF, factor]);
            content.push(vop1(0x07, 0, vgpr(0)));
            let shader = build_valu_cs(&content);
            let cases: Vec<[u32; 4]> = normalized_codes(bit_pattern)
                .iter()
                .map(|&item| [item, 0, 0, 0])
                .collect();
            run_cases(&shader, &cases, |backend, [a, ..], actual| {
                assert_eq!(
                    actual, a,
                    "{backend}: {bit_pattern}-bit code {a} comes back as {actual}"
                );
            });
        }
    }

    /// d16 data through a typed view the program picks from the view heap,
    /// as the face network keeps its tensors (`R16G16B16A16_UINT`): stored
    /// (`buffer_store_format_d16_xyzw` at element 0 of the unordered view at
    /// slot 1, then the memory read back raw) and loaded
    /// (`buffer_load_format_d16_xyzw` of the view at slot 2), each channel's
    /// 16 bits through a view of an integer format, unsigned or signed, as
    /// they are; through a float view (`R16G16B16A16_FLOAT`) halves, as
    /// before.
    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits() {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        // s7 = 0, the heap address's high half; v_mov_b32 v5, 0: element 0;
        // s[12:15] the descriptor at byte s3 of the view heap.
        let program = |access: [u32; 2], output: [u32; 2]| {
            let mut content = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
            content.extend(s_load_dwordx4_at(12, 6, 3));
            content.extend(access);
            content.extend(output);
            build_cs(&content, true)
        };
        // buffer_store_format_d16_xyzw v[1:2], v5, s[12:15] idxen, then
        // buffer_load_dword v0, off, s[8:11] offset:64 / 68.
        let store = mubuf(0x87, 1, 5, 12, true, 0);
        let stores = [
            mubuf(0x0C, 0, 0, 8, false, 64),
            mubuf(0x0C, 0, 0, 8, false, 68),
        ];
        // buffer_load_format_d16_xyzw v[6:7], v5, s[12:15] idxen, then
        // v_mov_b32 v0, v6 / v7 (and once more, for two words).
        let load = mubuf(0x83, 6, 5, 12, true, 0);
        let loads = [6, 7].map(|item| [vop1(0x001, 0, vgpr(item)), vop1(0x001, 0, vgpr(item))]);
        // (format, the table's dword, two dwords of data)
        let views = [
            (
                DXGI_FORMAT_R16G16B16A16_UINT,
                8 | VIEW_INTEGER,
                [0xBEEF_1234u32, 0x8001_7FFF],
            ),
            (
                DXGI_FORMAT_R16G16B16A16_SINT,
                8 | VIEW_INTEGER | VIEW_SIGNED,
                [0xBEEF_1234, 0x8001_7FFF],
            ),
            (
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                8,
                [0x4000_3C00, 0x3555_C200],
            ),
        ];
        let mut wrong = Vec::new();
        for (format, stride, payload) in views {
            for index in 0..2 {
                for (subject, slot, access, output, read) in [
                    ("stored", 1u32, store, stores[index], None),
                    ("loaded", 2, load, loads[index], Some(payload)),
                ] {
                    let typed = Typed {
                        slot,
                        format,
                        stride,
                        read,
                    };
                    let case = [payload[0], payload[1], 0, 32 * slot];
                    run_cases_with(
                        &program(access, output),
                        &[case],
                        Some(typed),
                        |backend, _, actual| {
                            let expected = payload[index];
                            if actual != expected {
                                wrong.push(format!(
                                "{backend}: {format:?} ({stride:#x}), dword {index} {subject}: {actual:#010x}, want {expected:#010x}"
                            ));
                            }
                        },
                    );
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// VOPC `v_cmp_eq_u32 vcc_lo, k, v0` (`k` an inline constant 0..=64; v0: the thread's id).
    const fn v_cmp_eq_v0(number: u32) -> u32 {
        0x7C00_0000 | 0xC2 << 17 | (128 + number)
    }
    /// SOP1 `s_and_saveexec_b32 s<sdst>, vcc_lo`.
    const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
    }
    /// SOP2 `s_or_b32 exec_lo, exec_lo, s<s>`.
    const fn s_or_exec(number: u32) -> u32 {
        0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | number << 8 | EXEC_LO
    }
    /// SOPP `s_cbranch_execz` `skip` dwords ahead of the next instruction.
    const fn s_cbranch_execz(skip: u32) -> u32 {
        0xBF80_0000 | 8 << 16 | skip
    }

    /// SOPP `s_barrier`.
    const S_BARRIER: u32 = 0xBF8A_0000;
    /// SOP1 `s_and_saveexec_b64 s[sdst:sdst+1], vcc`.
    const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
    }
    /// SOP2 `s_or_b64 exec, exec, s[s:s+1]`.
    const fn s_or_exec64(number: u32) -> u32 {
        0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | number << 8 | EXEC_LO
    }

    /// The heap handles (`(sampler, nonuniform)`) that translating `body` (a wave64 program
    /// with `wave64`) in a group of `threads` as `emit` does makes, and how many branches it
    /// took wave-wide. `host_wave32`: on a host whose widest wave is 32 lanes.
    fn translated(
        content: &[u32],
        threads: u32,
        wave64: bool,
        host_wave32: bool,
    ) -> (Vec<(bool, bool)>, usize) {
        HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        WIDENED.set(0);
        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
        build_cs_with(content, false, [threads, 1, 1], wave64, true);
        lower::TEST_HOST_WAVE32.set(was);
        let handles = HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        (handles, WIDENED.get())
    }

    /// [`translated`] for a wave32 program in a group of 32 threads.
    fn handles_of(content: &[u32]) -> (Vec<(bool, bool)>, usize) {
        translated(content, 32, false, false)
    }

    fn all_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| !nonuniform)
    }

    fn all_non_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| nonuniform)
    }

    /// A descriptor loaded again in a region that lanes skip on their own (`s_and_saveexec`
    /// of a per-lane compare, `s_cbranch_execz`), used after the join: a phi of two edges,
    /// the skip's and the region's.
    fn per_lane_skip() -> Vec<u32> {
        let mut content = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        content.push(s_or_exec(20));
        content
    }

    /// [`per_lane_skip`] in wave64 form (`s_and_saveexec_b64`, `s_or_b64 exec`).
    fn per_lane_skip64() -> Vec<u32> {
        let mut content = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        content.push(s_or_exec64(20));
        content
    }

    /// [`per_lane_skip`]: the descriptor phi joins the skip's edge and the region's. On the
    /// console the region's scalar load runs once for the wave; the lowering asks for the skip
    /// to be the wave's, the retry takes that one branch wave-wide, and the joined descriptor
    /// is the wave's one, a uniform handle.
    #[test]
    fn a_descriptor_joined_from_two_edges_after_a_per_lane_skip_takes_the_skip_wave_wide() {
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// Per-lane skips one inside the other, each loading the descriptor: both taken
    /// wave-wide, uniform.
    #[test]
    fn a_descriptor_joined_after_nested_per_lane_skips_takes_both_wave_wide() {
        let mut content = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(8)];
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        content.extend([v_cmp_eq_v0(1), s_and_saveexec_vcc(21), s_cbranch_execz(2)]);
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        content.extend([s_or_exec(21), s_or_exec(20)]);
        let (handles, widened) = handles_of(&content);
        assert_eq!(widened, 2, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave32 program on a wave32 host in a group of one wave: the console wave is the
    /// host's, the skip is taken wave-wide.
    #[test]
    fn a_wave32_join_on_a_wave32_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip(), 32, false, true);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a host of 64-lane waves in a group of one wave: the console wave is
    /// the host's, the skip is taken wave-wide.
    #[test]
    fn a_wave64_join_on_a_wave64_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip64(), 64, true, false);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// The same joins in groups of several console waves (four of 32 lanes, on either host;
    /// two of 64 on a wave64 host): each wave would take the skip on its own, so it is not
    /// taken wave-wide. Each lane keeps its own descriptor (non-uniform), nothing is asked of
    /// the retry, and the program is still translated.
    #[test]
    fn a_join_in_a_group_of_several_waves_falls_back_to_non_uniform() {
        for (content, threads, wave64, host_wave32) in [
            (per_lane_skip(), 128, false, true),
            (per_lane_skip(), 128, false, false),
            (per_lane_skip64(), 128, true, false),
        ] {
            let (handles, widened) = translated(&content, threads, wave64, host_wave32);
            let case = format!("{threads} threads, wave64 {wave64}, wave32 host {host_wave32}");
            assert_eq!(widened, 0, "{case}: {handles:?}");
            assert!(all_non_uniform(&handles), "{case}: {handles:?}");
        }
    }

    /// [`per_lane_skip`] with a group barrier (`s_barrier`) in the skipped region, in a group of
    /// four waves: taking the skip wave-wide would leave the barrier to the waves with a lane
    /// in the region, and the group would wait for the others forever. Not widened: each
    /// lane's own descriptor, non-uniform, and still a translation.
    #[test]
    fn a_join_after_a_skip_holding_a_group_barrier_in_several_waves_falls_back_to_non_uniform() {
        let mut content = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        content.extend([S_BARRIER, s_or_exec(20)]);
        for host_wave32 in [true, false] {
            let (handles, widened) = translated(&content, 128, false, host_wave32);
            assert_eq!(widened, 0, "wave32 host {host_wave32}: {handles:?}");
            assert!(
                all_non_uniform(&handles),
                "wave32 host {host_wave32}: {handles:?}"
            );
        }
    }

    /// A panic inside [`lower::with_split_joins`] (caught, as a compile worker does) leaves the
    /// setting it found: the next program on the thread is widened again, and inside an outer
    /// `with_split_joins` it stays per-lane.
    #[test]
    fn a_panic_inside_with_split_joins_restores_the_setting_before() {
        let caught = std::panic::catch_unwind(|| {
            lower::with_split_joins(|| panic!("a lowering that panics"))
        });
        assert!(caught.is_err());
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
        lower::with_split_joins(|| {
            let caught = std::panic::catch_unwind(|| {
                lower::with_split_joins(|| panic!("a lowering that panics"))
            });
            assert!(caught.is_err());
            let (handles, widened) = handles_of(&per_lane_skip());
            assert_eq!(widened, 0, "{handles:?}");
            assert!(all_non_uniform(&handles), "{handles:?}");
        });
    }

    /// A console mesh program of one wave of 32 lanes with a raw buffer view in its table (user
    /// data 0, so `s8` after the 8 system SGPRs: [`HwStage::user_sgpr`]): `s[12:15]` holds the
    /// view's descriptor, the lane's number is in `v0`, then `body` runs and every lane stores
    /// `v0` through `s[12:15]`. It exports nothing. Translated as `emit` does, and validated
    /// where `dxil.dll` is. The heap handles it made.
    fn mesh_handles_of(content: &[u32]) -> Vec<(bool, bool)> {
        let mut data_words = vec![s_mov_b32(9, 0x80)];
        data_words.extend_from_slice(&s_load_dwordx4(12, 8));
        // v_mbcnt_lo_u32_b32 v0, -1, 0
        data_words.extend([0xD765_0000, 193 | 128 << 9]);
        data_words.extend_from_slice(content);
        data_words.extend_from_slice(&buffer_store_dword(0, 12, 0));
        data_words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Ms(MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 32,
                max_vertices: 3,
                max_primitives: 1,
                topology: 2,
                lds_bytes: 0,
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
        let container = crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        WIDENED.set(0);
        let shader = emit(
            &container,
            &native,
            &build_result,
            &current_state,
            &io,
            &res,
        )
        .expect("emit");
        assert_eq!(shader.stage, HwStage::Ms);
        assert_eq!(WIDENED.get(), 0, "a mesh program is not widened");
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            let mut duplicate = shader.dxil.clone();
            v.validate(&mut duplicate).expect("DXIL validation failed");
        }
        let handles = HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        handles
    }

    /// [`per_lane_skip`] in a mesh program (the descriptor `s[12:15]`, loaded again in the
    /// region from the table at `s[8:9]`): only compute programs take a skip wave-wide, so each
    /// lane keeps its own descriptor (non-uniform) and the mesh program still translates.
    #[test]
    fn a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform() {
        let mut content = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        content.extend_from_slice(&s_load_dwordx4(12, 8));
        content.push(s_or_exec(20));
        let handles = mesh_handles_of(&content);
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The control for [`a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform`]:
    /// the same mesh program without the skip makes a uniform handle.
    #[test]
    fn a_descriptor_loaded_once_in_a_mesh_program_is_uniform() {
        let handles = mesh_handles_of(&[]);
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a wave32 host, in a group of one console wave and of two: each
    /// console wave is two host waves, and such programs go through the forms of their own
    /// (`emit_forms`), so the skip is not taken wave-wide. Each lane keeps its own descriptor
    /// (non-uniform), nothing is asked of the retry, and the program is still translated.
    #[test]
    fn a_wave64_join_split_across_wave32_halves_falls_back_to_non_uniform() {
        for threads in [64, 128] {
            let (handles, widened) = translated(&per_lane_skip64(), threads, true, true);
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_non_uniform(&handles), "{threads} threads: {handles:?}");
        }
    }

    /// [`per_lane_skip`] where the skip is not taken wave-wide (the form after the retry
    /// failed): each lane's own descriptor, a non-uniform handle, and still a translation.
    #[test]
    fn a_descriptor_joined_after_a_skip_left_per_lane_falls_back_to_non_uniform() {
        let (handles, widened) = lower::with_split_joins(|| handles_of(&per_lane_skip()));
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The same join after a branch on SCC of a scalar compare: the whole wave goes one way;
    /// uniform, nothing asked.
    #[test]
    fn a_descriptor_joined_after_a_scalar_branch_stays_uniform() {
        let mut content = vec![
            // s_cmp_eq_u32 s0, 0
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            // s_cbranch_scc0 over the load
            0xBF80_0000 | 4 << 16 | 2,
        ];
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        let (handles, widened) = handles_of(&content);
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] with another scalar the region writes (`s12`) read past the join: with
    /// the skip the wave's, every lane holds the wave's `s12` as on the console; uniform.
    #[test]
    fn a_descriptor_joined_beside_another_escaping_scalar_is_uniform_once_the_skip_is_the_waves() {
        let mut content = vec![
            s_mov_b32(12, 128),
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(3),
        ];
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        content.extend([s_mov_b32(12, 133), s_or_exec(20), vop1(0x001, 0, sgpr(12))]);
        let (handles, widened) = handles_of(&content);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] taken by `s_cbranch_execnz` (the region runs only when no lane is left
    /// in the mask): wave-wide too, uniform.
    #[test]
    fn a_descriptor_joined_after_an_execnz_skip_is_uniform_once_the_skip_is_the_waves() {
        let mut content = vec![
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            0xBF80_0000 | 9 << 16 | 2,
        ];
        content.extend_from_slice(&s_load_dwordx4(8, 4));
        content.push(s_or_exec(20));
        let (handles, widened) = handles_of(&content);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A one-group console compute program of 32 threads (wave32) with two raw buffer views in
    /// its table, at table bytes 0 and 32 (`s4` the table, `s0..s3` root constants): `s[8:11]`
    /// holds the first view's descriptor, then `body` runs. Translated as `emit` does, and
    /// validated where `dxil.dll` is.
    fn build_two_view_cs(content: &[u32]) -> HostShader {
        let mut data_words = vec![s_mov_b32(5, 0x80)];
        data_words.extend_from_slice(&s_load_dwordx4(8, 4));
        data_words.extend_from_slice(content);
        data_words.push(S_ENDPGM);
        let consumed = |location: u32| UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: location,
            lower_bound: location / 8,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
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
            used: vec![consumed(0), consumed(8)],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1,
                threads: [32, 1, 1],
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
        // (as `emit` translates it, its retries included)
        let container = crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };
        let shader = emit(
            &container,
            &native,
            &build_result,
            &current_state,
            &io,
            &res,
        )
        .expect("emit");
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            let mut duplicate = shader.dxil.clone();
            v.validate(&mut duplicate).expect("DXIL validation failed");
        }
        shader
    }

    /// A device as [`device`] makes it, with the debug layer and GPU-based validation on when
    /// `VELO_TEST_GBV` is set: then an error if either cannot be turned on or the device has no
    /// info queue (no debug layer on it), rather than a device without them.
    fn checked_device(warp: bool) -> Result<Host, String> {
        let gbv = env::var_os("VELO_TEST_GBV").is_some();
        if gbv {
            // SAFETY: a plain D3D12 call with a valid out pointer, before any device is made.
            unsafe {
                let mut debug: Option<ID3D12Debug1> = None;
                D3D12GetDebugInterface(&mut debug).map_err(|error| {
                    format!("VELO_TEST_GBV: no debug interface: {}", error.message())
                })?;
                let ok_or_result =
                    debug.ok_or("VELO_TEST_GBV: no ID3D12Debug1 for GPU-based validation")?;
                ok_or_result.EnableDebugLayer();
                ok_or_result.SetEnableGPUBasedValidation(true);
            }
        }
        let host = device(warp)?;
        if gbv {
            host.device.cast::<ID3D12InfoQueue>().map_err(|error| {
                format!(
                    "VELO_TEST_GBV: the device has no info queue: {}",
                    error.message()
                )
            })?;
        }
        Ok(host)
    }

    /// Forgets the debug layer's stored messages on `host`'s device.
    fn clear_debug_messages(host: &Host) {
        if let Ok(queue) = host.device.cast::<ID3D12InfoQueue>() {
            // SAFETY: a plain call on a live info queue.
            unsafe { queue.ClearStoredMessages() };
        }
    }

    /// The debug layer's stored messages on `host`'s device (none without it), each with its
    /// severity (`D3D12_MESSAGE_SEVERITY`: 0 corruption, 1 error, 2 warning, 3 info, 4 message).
    /// An error if the device has no info queue (no debug layer).
    fn debug_messages(host: &Host) -> Result<Vec<(i32, String)>, String> {
        let queue = host
            .device
            .cast::<ID3D12InfoQueue>()
            .map_err(|error| format!("no info queue: {}", error.message()))?;
        let mut output = Vec::new();
        // SAFETY: the message is read into a buffer of the length the queue reports.
        unsafe {
            for index in 0..queue.GetNumStoredMessages() {
                let mut length = 0usize;
                let _ = queue.GetMessage(index, None, &mut length);
                let mut buffer = vec![0u64; length.div_ceil(8)];
                let cast_result = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue
                    .GetMessage(index, Some(cast_result), &mut length)
                    .is_ok()
                {
                    let this_cast_result = &*cast_result;
                    let from_raw_parts_result = slice::from_raw_parts(
                        this_cast_result.pDescription,
                        this_cast_result.DescriptionByteLength.saturating_sub(1),
                    );
                    output.push((
                        this_cast_result.Severity.0,
                        String::from_utf8_lossy(from_raw_parts_result).into_owned(),
                    ));
                }
            }
        }
        Ok(output)
    }

    /// Runs `shader` (from [`build_two_view_cs`]) as one group of 32 threads on `host`, the
    /// table's first view the raw buffer view of bytes 0..256 of a buffer (heap slot 0), the
    /// second that of bytes 256..512 (slot 1); the table's list (t252) names them. The buffer's
    /// 128 dwords after the run.
    fn run_two_views(host: &Host, shader: &HostShader) -> Result<Vec<u32>, String> {
        let (root, pipeline_state) = host.compute_pipeline(shader)?;
        let device = &host.device;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the list's resources
        // outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|error| error.to_string())?;
            let allocation: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| error.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                .map_err(|error| error.to_string())?;
            let target = buffer(
                device,
                512,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_COMMON,
            );
            let zeros = buffer(
                device,
                1 << 16,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_COMMON,
            );
            let back = buffer(
                device,
                512,
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|error| error.to_string())?;
            // (the root signature indexes the sampler heap too: one must be bound)
            let samplers: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|error| error.to_string())?;
            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            for this_index in 0..2u64 {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 64 * this_index,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let location = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: cpu.ptr + this_index as usize * step,
                };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), location);
            }
            // the table's list: the descriptor at table byte b is the view at the slot in dword b / 32
            let lists = buffer(
                device,
                256,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let mut null_mut_result = ptr::null_mut();
            lists
                .Map(0, None, Some(&mut null_mut_result))
                .map_err(|error| error.to_string())?;
            ptr::write_bytes(null_mut_result.cast::<u8>(), 0, 256);
            null_mut_result.cast::<u32>().add(1).write(1);
            lists.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pipeline_state);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&root_cbv| (root_cbv, 0))
                .chain(shader.root_srvs.iter().map(|&root_srv| (root_srv, 1)))
                .chain(shader.root_uavs.iter().map(|&root_uav| (root_uav, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (this_index, &(slot, category)) in views.iter().enumerate() {
                let parameter = 1 + this_index as u32;
                match category {
                    0 => list.SetComputeRootConstantBufferView(parameter, zero_va),
                    1 if slot == SLOT_TABLES => list
                        .SetComputeRootShaderResourceView(parameter, lists.GetGPUVirtualAddress()),
                    1 => list.SetComputeRootShaderResourceView(parameter, zero_va),
                    _ => {
                        let buffer_result = buffer(
                            device,
                            1 << 16,
                            D3D12_HEAP_TYPE_DEFAULT,
                            D3D12_RESOURCE_STATE_COMMON,
                        );
                        list.SetComputeRootUnorderedAccessView(
                            parameter,
                            buffer_result.GetGPUVirtualAddress(),
                        );
                        scratch.push(buffer_result);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            let mut ud = vec![0u32; dwords];
            for item in &shader.user_data {
                ud[item.index as usize] = match (item.root, item.slot) {
                    (RootType::Constants, 0) | (RootType::Table, 1) => 0,
                    another => return Err(format!("unexpected user data {another:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyBufferRegion(&back, 0, &target, 0, 512);
            list.Close().map_err(|error| error.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|error| error.to_string())?)]);
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .map_err(|error| error.to_string())?;
            queue.Signal(&fence, 1).map_err(|error| error.to_string())?;
            let begin = Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(error) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {error}"));
                }
                if begin.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                thread::yield_now();
            }
            let mut null_mut_result = ptr::null_mut();
            back.Map(0, None, Some(&mut null_mut_result))
                .map_err(|error| error.to_string())?;
            let output = slice::from_raw_parts(null_mut_result.cast::<u32>(), 128).to_vec();
            back.Unmap(0, None);
            Ok(output)
        }
    }

    /// Lanes 0..7 of a wave of 32 load the table's second descriptor in a region the others
    /// skip (`s_and_saveexec` of `v_cmp_gt_u32 8, v0`, `s_cbranch_execz`), and after the join
    /// every lane stores 1 at byte `4 * (lane + 1)` through `s[8:11]`. On the console the
    /// region's scalar load runs once for the wave, so every lane stores through the second
    /// view. Per backend (hardware, WARP): the view each lane stored through. With
    /// `VELO_TEST_GBV` (the debug layer and GPU-based validation) the hardware backend must run
    /// and the debug layer must report no corruption, error or warning; WARP may refuse the
    /// console's wave size.
    #[test]
    fn lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded() {
        let gbv = env::var_os("VELO_TEST_GBV").is_some();
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let content = [
            // v_cmp_gt_u32 vcc_lo, 8, v0
            0x7C00_0000 | 0xC4 << 17 | (128 + 8),
            // s_mov_b32 s13, 32
            s_mov_b32(13, 128 + 32),
            // s_and_saveexec_b32 s20, vcc_lo
            0xBE80_0000 | 20 << 16 | 0x3C << 8 | VCC_LO,
            // s_cbranch_execz over the load
            0xBF80_0000 | 8 << 16 | 2,
            // s_load_dwordx4 s[8:11], s[4:5], s13 (the table's second descriptor)
            s_load_dwordx4_at(8, 4, 13)[0],
            s_load_dwordx4_at(8, 4, 13)[1],
            // s_or_b32 exec_lo, exec_lo, s20
            0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_lshlrev_b32 v1, 2, v0; v_add_nc_u32 v1, 4, v1; v_mov_b32 v2, 1
            0x1A << 25 | 1 << 17 | (128 + 2), // (vsrc1 v0: 0 in bits 9..17)
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4),
            vop1(0x001, 2, 128 + 1),
            // buffer_store_dword v2, v1, s[8:11], 0 offen
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
        ];
        let shader = build_two_view_cs(&content);
        let mut wrong = Vec::new();
        let mut ran = Vec::new();
        let mut skipped = Vec::new();
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let _one = ONE_AT_A_TIME
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let host = match checked_device(warp) {
                Ok(host) => host,
                Err(error) => {
                    eprintln!("{backend}: no device: {error}");
                    skipped.push(format!("{backend}: no device: {error}"));
                    continue;
                }
            };
            // (what the debug layer said of making the device, such as CheckFeatureSupport being
            // superseded under the Agility SDK, is not this program's)
            clear_debug_messages(&host);
            // (WARP's waves are not of 32 lanes: a pipeline that keeps the console's wave of 32
            // is refused there)
            if let Err(error) = host.compute_pipeline(&shader) {
                eprintln!("{backend}: no pipeline: {error}");
                skipped.push(format!("{backend}: no pipeline: {error}"));
                continue;
            }
            let actual = run_two_views(&host, &shader);
            let messages = match debug_messages(&host) {
                Ok(messages) => messages,
                Err(error) if gbv => panic!("{backend}: VELO_TEST_GBV: {error}"),
                Err(_) => Vec::new(),
            };
            for (severity, m) in messages {
                eprintln!("{backend} debug layer ({severity}): {m}");
                if gbv && severity <= 2 {
                    wrong.push(format!(
                        "{backend}: debug layer message of severity {severity}: {m}"
                    ));
                }
            }
            ran.push(backend);
            let data_words = match actual {
                Ok(data_words) => data_words,
                Err(error) => panic!("{backend}: {error}"),
            };
            let by: Vec<char> = (0..32)
                .map(
                    |lane| match (data_words[lane + 1], data_words[64 + lane + 1]) {
                        (0, 1) => 'B',
                        (1, 0) => 'A',
                        (0, 0) => '-',
                        _ => '?',
                    },
                )
                .collect();
            let contents: String = by.into_iter().collect();
            eprintln!("{backend}: lanes 0..31 stored through {contents}");
            if contents != "B".repeat(32) {
                wrong.push(format!(
                    "{backend}: a lane that skipped the region stored through another view: {contents}"
                ));
            }
        }
        if gbv {
            assert!(
                ran.contains(&"hardware"),
                "VELO_TEST_GBV: the hardware backend did not run ({})",
                skipped.join("; ")
            );
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// MUBUF `buffer_atomic_add` (0x32) or `buffer_atomic_cmpswap` (0x31)
    /// `vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen]`, returning the memory's
    /// value with `glc`.
    const fn buffer_atomic(
        operation: u8,
        vdata: u8,
        vaddr: u8,
        srsrc: u8,
        idxen: bool,
        glc: bool,
    ) -> [u32; 2] {
        let [w0, w1] = mubuf(operation, vdata, vaddr, srsrc, idxen, 0);
        [w0 | (glc as u32) << 14, w1]
    }

    /// A buffer atomic (`op`) through a view picked from the heap, at
    /// element 1 of the slot in root constant 3, or at byte 0 of the
    /// table's raw view (`heap` false): the `dx.op` calls and handles it
    /// emits.
    fn atomic_ops(operation: u8, heap: bool) -> Vec<String> {
        // s7 = 0 (the heap's high dword), v5 = 1 (the element), v0 = 7, v1 = 3.
        let mut content = vec![
            s_mov_b32(7, 0x80),
            vop1(0x001, 5, 129),
            vop1(0x001, 0, 135),
            vop1(0x001, 1, 131),
        ];
        let srsrc = if heap {
            content.extend(s_load_dwordx4_at(12, 6, 3));
            12
        } else {
            8
        };
        content.extend(buffer_atomic(operation, 0, 5, srsrc, heap, true));
        let (_, operations) = super::super::shader::recording(|| build_cs(&content, heap));
        operations
    }

    fn after<'a>(operations: &'a [String], raw_handle: &str) -> Vec<&'a str> {
        let location = operations
            .iter()
            .position(|operation| operation == raw_handle)
            .unwrap_or_else(|| panic!("no {raw_handle} in {operations:?}"));
        operations[location + 1..]
            .iter()
            .map(String::as_str)
            .collect()
    }

    /// An atomic through a view the program picks from the heap is a typed
    /// one at the element where the host's table marks the slot's view as
    /// one of a 32-bit integer format (a typed view on the host, unsigned
    /// or signed as the table says), raw
    /// elsewhere; one through the table's view stays raw alone.
    #[test]
    fn heap_atomics_go_typed_through_integer_views_and_raw_elsewhere() {
        for (operation, name) in [
            (0x32, "atomicBinOp.i32"),
            (0x31, "atomicCompareExchange.i32"),
        ] {
            let operations = atomic_ops(operation, true);
            for raw_handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&operations, raw_handle);
                assert_eq!(
                    typed
                        .iter()
                        .find(|this_typed| this_typed.starts_with("atomic")),
                    Some(&name),
                    "{raw_handle}: {operations:?}"
                );
            }
            assert_eq!(
                operations
                    .iter()
                    .filter(|this_operation| *this_operation == name)
                    .count(),
                3,
                "two typed and a raw {name}: {operations:?}"
            );
            assert!(
                operations
                    .iter()
                    .any(|this_operation| this_operation == "handle 0x100b 0x0"),
                "the raw handle: {operations:?}"
            );

            let operations = atomic_ops(operation, false);
            assert!(
                !operations
                    .iter()
                    .any(|this_operation| this_operation.starts_with("handle 0x100a")),
                "no typed handle: {operations:?}"
            );
            assert_eq!(
                operations
                    .iter()
                    .filter(|this_operation| *this_operation == name)
                    .count(),
                1,
                "{operations:?}"
            );
        }
    }
}

#[cfg(test)]
mod zero_hlsl_nonrt_tests {
    use super::super::by_hash::{Lowering, enter_lowering};
    use super::super::lower::{self, Lowered, Parts, TEST_HOST_WAVE32};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const fn vop1(operation: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | operation << 9 | src0
    }
    const fn vop2(operation: u32, vdst: u32, vsrc1: u32, src0: u32) -> u32 {
        (operation << 25) | (vdst << 17) | (vsrc1 << 9) | src0
    }
    const fn vop3(operation: u32, vdst: u32, src0: u32, src1: u32, src2: u32) -> [u32; 2] {
        [
            0xD400_0000 | (operation << 16) | vdst,
            (src2 << 18) | (src1 << 9) | src0,
        ]
    }
    const fn sop2(operation: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | operation << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn ds(
        operation: u32,
        address: u32,
        data0: u32,
        vdst: u32,
        off0: u32,
        off1: u32,
    ) -> [u32; 2] {
        [
            0xD800_0000 | operation << 18 | off1 << 8 | off0,
            vdst << 24 | data0 << 8 | address,
        ]
    }
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }
    const fn s_load_dwordx4(target: u8, base: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (target as u32) << 6 | (base as u32 >> 1),
            125 << 25,
        ]
    }
    const fn mubuf_store_raw(vdata: u8, _vaddr: u8, _srsrc: u8) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18,
            0x80 << 24 | ((20u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }
    const fn v(number: u32) -> u32 {
        256 + number
    }
    const fn int(number: u32) -> u32 {
        128 + number
    }

    fn lower_cs_wave64(
        data_words: &[u32],
        lds_bytes: u32,
        lowering: Lowering,
    ) -> (Lowered, Vec<String>) {
        lower_cs_wave64_threads(data_words, lds_bytes, [64, 1, 1], lowering)
    }

    fn lower_cs_wave64_threads(
        data_words: &[u32],
        lds_bytes: u32,
        threads: [u32; 3],
        lowering: Lowering,
    ) -> (Lowered, Vec<String>) {
        let mut full = vec![s_mov_b32(5, 0x80)];
        full.extend_from_slice(&s_load_dwordx4(20, 4));
        full.extend_from_slice(data_words);
        full.push(S_ENDPGM);
        let code: Vec<u8> = full
            .iter()
            .flat_map(|this_full| this_full.to_le_bytes())
            .collect();
        let blocks = lds_bytes.div_ceil(512);
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 32,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    slot: 0,
                    user_data: 0,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                },
                RootParam {
                    root: RootType::Table,
                    slot: 1,
                    user_data: 4,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                slot: 1,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1 | (blocks << 15),
                threads,
            }),
            code,
        };
        let build_result = ir::build(&native.code, true, 32).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let io_details = io::raise(&build_result, &native).expect("io");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resources");
        let _guard = enter_lowering(lowering);
        let previous = TEST_HOST_WAVE32.replace(Some(true));
        let (result, operations) = super::super::shader::recording(|| {
            lower::lower(&Parts {
                native: &native,
                p: &build_result,
                st: &current_state,
                io: &io_details,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
        });
        TEST_HOST_WAVE32.set(previous);
        (result.expect("lower"), operations)
    }

    #[test]
    fn guarded_lds_reads_use_the_active_address_or_a_constant_in_bounds() {
        let Some(tools) = std::env::var_os("VELO_TOOLS") else {
            return;
        };
        let bin = std::path::PathBuf::from(tools).join("dxc/bin");
        for (source, constant) in [(1, false), (int(0), true), (int(4), true)] {
            let mut data_words = if constant {
                vec![vop1(1, 2, source)]
            } else {
                vec![vop1(1, 2, 255), 0x3f80_0000] // stale float bits
            };
            data_words.extend([
                0x7d84_0080, // v_cmp_eq_u32 vcc, 0, v0
                0xbe8c_246a, // s_and_saveexec_b64 s[12:13], vcc
            ]);
            if !constant {
                data_words.push(vop1(1, 2, source));
            }
            data_words.extend(ds(0x36, 2, 0, 0, 0, 0));
            data_words.extend([0xbf8c_c07f, 0xbefe_040c]);
            data_words.extend(mubuf_store_raw(0, 0, 0));
            let (shader, _) = lower_cs_wave64(&data_words, 512, Lowering::default());
            let file_path = std::env::temp_dir().join(format!(
                "velo-guarded-lds-{}-{source}.dxil",
                std::process::id()
            ));
            std::fs::write(&file_path, shader.dxil).unwrap();
            let dxv = std::process::Command::new(bin.join("dxv"))
                .arg(&file_path)
                .output()
                .unwrap();
            let dump = std::process::Command::new(bin.join("dxc"))
                .arg("-dumpbin")
                .arg(&file_path)
                .output()
                .unwrap();
            std::fs::remove_file(&file_path).unwrap();
            assert!(
                dxv.status.success(),
                "{}",
                String::from_utf8_lossy(&dxv.stderr)
            );
            assert!(dump.status.success());
            let contents = String::from_utf8(dump.stdout).unwrap();
            let gep = contents
                .lines()
                .find(|text_line| text_line.contains("getelementptr") && text_line.contains("@lds"))
                .expect("LDS read");
            if constant {
                let index = (source - int(0)) / 4;
                assert!(gep.contains(&format!("@lds, i32 0, i32 {index}")), "{gep}");
            } else {
                let index = gep.split("i32 ").last().unwrap().trim_end_matches(')');
                let definition = contents
                    .lines()
                    .find(|text_line| text_line.trim_start().starts_with(&format!("{index} = ")))
                    .unwrap();
                assert!(
                    definition.contains("select i1") && definition.ends_with("i32 0"),
                    "{definition}"
                );
            }
        }
    }

    #[test]
    fn exchanges_alternate_banks_and_gather_within_block() {
        // Two independent v_readfirstlane_b32s followed by a dependent one (plus one v_readlane_b32
        // to force cross-half Wave64-on-Wave32 lowering): with ample LDS (`xbanks = true`),
        // `exchanges.rs` gathers independent exchanges and alternates banks without trailing barriers.
        // With tight LDS on a 1024-thread group (`xbanks = false`), gathering & bank alternation
        // are disabled and strictly more barriers are emitted.
        let mut w = vec![
            vop2(0x25, 1, 0, int(1)), // v_add_nc_u32 v1, 1, v0
            vop1(0x02, 8, v(0)),      // v_readfirstlane_b32 s8, v0
            vop1(0x02, 9, v(1)),      // v_readfirstlane_b32 s9, v1
            sop2(0x00, 10, 8, 9),     // s_add_u32 s10, s8, s9
            vop2(0x25, 4, 0, 10),     // v_add_nc_u32 v4, s10, v0 (depends on s8, s9)
            vop1(0x02, 11, v(4)),     // v_readfirstlane_b32 s11, v4
        ];
        w.extend(vop3(0x360, 12, v(4), int(33), 0)); // v_readlane_b32 s12, v4, 33 (crosses halves)
        w.extend([
            sop2(0x00, 13, 11, 12), // s_add_u32 s13, s11, s12
            vop1(0x01, 2, 13),      // v_mov_b32 v2, s13
            vop1(0x01, 3, int(0)),  // v_mov_b32 v3, 0
        ]);
        w.extend(mubuf_store_raw(2, 3, 0));
        let (gathered, _) = lower_cs_wave64_threads(&w, 0, [1024, 1, 1], Lowering::default());
        assert_eq!(gathered.wave_size, Some(32));
        assert!(
            gathered.barriers >= 2,
            "expected gathered cross-half barriers (got {})",
            gathered.barriers
        );

        let (tight, _) =
            lower_cs_wave64_threads(&w, 32768 - 512, [1024, 1, 1], Lowering::default());
        assert_eq!(tight.wave_size, Some(32));
        assert!(
            tight.barriers > gathered.barriers,
            "tight LDS should need more barriers than multi-bank gathering (tight={}, gathered={})",
            tight.barriers,
            gathered.barriers
        );
    }

    #[test]
    fn class_m_uniform_exchanges_elide_barriers_while_divergent_keep_them() {
        let mut uniform_w = vec![
            vop1(0x01, 1, 0),         // v_mov_b32 v1, s0 (uniform across all 64 lanes!)
            vop2(0x25, 1, 1, int(7)), // v_add_nc_u32 v1, 7, v1 (uniform!)
            vop1(0x02, 8, v(1)),      // v_readfirstlane_b32 s8, v1 -> ELIDED
        ];
        uniform_w.extend(vop3(0x360, 9, v(1), int(33), 0)); // v_readlane_b32 s9, v1, 33 -> ELIDED
        uniform_w.extend([
            sop2(0x00, 10, 8, 9),
            vop1(0x01, 2, 10),
            vop1(0x01, 3, int(0)),
        ]);
        uniform_w.extend(mubuf_store_raw(2, 3, 0));
        let (u_low, u_operations) = lower_cs_wave64(&uniform_w, 0, Lowering::default());
        assert_eq!(u_low.wave_size, Some(32));
        assert_eq!(
            u_low.barriers, 0,
            "provably uniform v_readfirstlane_b32 + v_readlane_b32 must elide all exchange barriers (got {})",
            u_low.barriers
        );
        assert!(
            !u_operations
                .iter()
                .any(|u_operation| u_operation.contains("barrier")),
            "uniform exchanges must not emit DXIL barriers: {u_operations:?}"
        );

        let mut div_w = vec![
            vop2(0x25, 1, 0, int(7)), // v_add_nc_u32 v1, 7, v0 (divergent!)
            vop1(0x02, 8, v(1)),      // v_readfirstlane_b32 s8, v1 -> KEPT
        ];
        div_w.extend(vop3(0x360, 9, v(1), int(33), 0)); // v_readlane_b32 s9, v1, 33 -> KEPT
        div_w.extend([
            sop2(0x00, 10, 8, 9),
            vop1(0x01, 2, 10),
            vop1(0x01, 3, int(0)),
        ]);
        div_w.extend(mubuf_store_raw(2, 3, 0));
        let (d_low, d_operations) = lower_cs_wave64(&div_w, 0, Lowering::default());
        assert_eq!(d_low.wave_size, Some(32));
        assert!(
            d_low.barriers >= 1,
            "divergent v_readfirstlane_b32 + v_readlane_b32 must keep LDS barrier exchanges (got {})",
            d_low.barriers
        );
        assert!(
            d_operations
                .iter()
                .any(|d_operation| d_operation.contains("barrier")),
            "divergent exchanges must emit DXIL barriers: {d_operations:?}"
        );
    }

    #[test]
    fn split_wave64_half_merge_exchanges_across_both_halves() {
        let mut w = vec![vop2(0x25, 4, 0, int(1)), vop1(0x02, 12, v(4))];
        w.extend(vop3(0x360, 13, v(4), int(40), 0));
        w.extend([
            sop2(0x00, 14, 12, 13),
            vop1(0x01, 2, 14),
            vop1(0x01, 3, int(0)),
        ]);
        w.extend(mubuf_store_raw(2, 3, 0));
        let (low, operations) = lower_cs_wave64(&w, 0, Lowering::default());
        assert_eq!(low.wave_size, Some(32));
        assert!(
            low.barriers >= 1,
            "cross-half merge must sync both Wave32 halves (got {})",
            low.barriers
        );
        assert!(
            operations
                .iter()
                .any(|operation| operation.contains("barrier")),
            "expected DXIL barrier op in split-wave64 half merge: {operations:?}"
        );
    }

    #[test]
    fn shadow_atlas_ir_rewrites_store_and_read_layout_only_when_enabled() {
        // Anchored visibility pack: v_fma_f32(63.0, vis, 0.5) -> v_cvt_u32_f32 -> v_lshl_or_b32(cls, 6, val)
        let mut w = vec![
            vop1(0x01, 8, int(3)),
            vop1(0x01, 7, 240), // v7 = 0.5f
        ];
        w.extend(vop3(0x14b, 7, 255, v(7), 240));
        w.push(63.0f32.to_bits());
        w.push(vop1(0x07, 7, v(7))); // v_cvt_u32_f32 v7, v7
        w.extend(vop3(0x36f, 7, v(8), int(6), v(7)));
        w.push(vop2(0x1b, 6, 7, int(63)));
        w.extend(vop3(0x148, 5, v(7), int(6), int(2)));
        w.push(vop2(0x25, 2, 5, v(6)));
        w.push(vop1(0x01, 3, int(0)));
        w.extend(mubuf_store_raw(2, 3, 0));

        let (plain, _) = lower_cs_wave64(&w, 0, Lowering::default());
        let (rewritten, _) = lower_cs_wave64(
            &w,
            0,
            Lowering {
                shadow_atlas: true,
                ..Lowering::default()
            },
        );
        assert_ne!(
            plain.dxil, rewritten.dxil,
            "shadow_atlas IR rule must transform anchored pack/unpack layout from class<<6|val to val<<2|(class&3)"
        );
    }

    #[test]
    fn shadow_atlas_ir_ignores_unanchored_shift_six() {
        let mut w = vec![vop1(0x01, 8, int(3)), vop2(0x25, 7, 0, int(5))];
        w.extend(vop3(0x36f, 7, v(8), int(6), v(7)));
        w.push(vop1(0x01, 2, v(7)));
        w.push(vop1(0x01, 3, int(0)));
        w.extend(mubuf_store_raw(2, 3, 0));

        let (plain, _) = lower_cs_wave64(&w, 0, Lowering::default());
        let (checked, _) = lower_cs_wave64(
            &w,
            0,
            Lowering {
                shadow_atlas: true,
                ..Lowering::default()
            },
        );
        assert_eq!(
            plain.dxil, checked.dxil,
            "unanchored v_lshl_or_b32 *, 6, * must not be rewritten by shadow_atlas"
        );
    }

    #[test]
    fn decal_finite_math_guards_emit_is_special_float_only_when_enabled() {
        let mut w = vec![
            vop1(0x2e, 2, v(0)),
            vop1(0x33, 4, v(2)),
            vop1(0x2a, 5, v(4)),
            vop1(0x01, 3, int(0)),
        ];
        w.extend(mubuf_store_raw(5, 3, 0));

        let (_, ops0) = lower_cs_wave64(&w, 0, Lowering::default());
        let (_, ops1) = lower_cs_wave64(
            &w,
            0,
            Lowering {
                decal_finite_math: 1,
                ..Lowering::default()
            },
        );
        let listed = Lowering {
            decal_finite_math: 1,
            decal_guarded_reciprocals: &[0x14],
            ..Lowering::default()
        };
        let unlisted = Lowering {
            decal_finite_math: 1,
            decal_guarded_reciprocals: &[0x10, 0x18],
            ..Lowering::default()
        };
        let (_, ops2) = lower_cs_wave64(&w, 0, listed);
        let (_, ops3) = lower_cs_wave64(&w, 0, unlisted);
        let c0 = ops0
            .iter()
            .filter(|this_ops0| this_ops0.contains("isSpecialFloat"))
            .count();
        let c1 = ops1
            .iter()
            .filter(|this_ops1| this_ops1.contains("isSpecialFloat"))
            .count();
        let c2 = ops2
            .iter()
            .filter(|this_ops2| this_ops2.contains("isSpecialFloat"))
            .count();
        let c3 = ops3
            .iter()
            .filter(|this_ops3| this_ops3.contains("isSpecialFloat"))
            .count();
        assert_eq!(c0, 0, "default lowering must not emit decal finite guards");
        assert!(
            c1 >= 3,
            "decal_finite_math=1 must guard rsq and sqrt (got {c1})"
        );
        assert!(
            c2 > c1,
            "a v_rcp_f32 at a listed offset must be guarded (got {c2} vs {c1})"
        );
        assert_eq!(
            c3, c1,
            "a v_rcp_f32 at an unlisted offset must keep IEEE 1/0 = +INF"
        );
    }

    #[test]
    fn lds_constant_dwords_apart_drop_redundant_meetings() {
        let mut w = vec![vop1(0x01, 1, int(0)), vop1(0x01, 2, v(0))];
        w.extend(ds(13, 1, 2, 0, 0, 0));
        w.extend(ds(13, 1, 2, 0, 4, 0));
        w.extend(ds(54, 1, 0, 4, 8, 0));
        w.push(vop1(0x01, 3, int(0)));
        w.extend(mubuf_store_raw(4, 3, 0));
        let (low, _) = lower_cs_wave64(&w, 64, Lowering::default());
        assert_eq!(low.wave_size, Some(32));
        assert!(
            low.lds_meetings[1] >= 2,
            "expected disjoint constant-offset LDS accesses to leave out meetings, got {:?}",
            low.lds_meetings
        );
    }

    #[test]
    fn opt_urem_zero_does_not_underflow() {
        use super::super::bitcode::{Bin, Module, Term};
        let mut module = Module::default();
        let i32t = module.int(32);
        let void = module.void();
        let fty = module.func_ty(void, vec![i32t]);
        let _ = module.function("f", fty, None, true);
        let block = module.new_block();
        let argument = module.undef(i32t);
        let zero = module.i32(0);
        let rem = module.bin(block, Bin::URem, argument, zero);
        module.terminate(block, Term::Ret);
        let _ = module.u32_max_bound(rem, 4);
    }
}

mod one_wave_lds_meeting_tests {
    use super::super::emit;
    use super::super::{lower, shader, validator::Validator};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{Container, io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_MOV_S5_ZERO: u32 = 0xBE85_0380;
    const S_LOAD_DWORDX4_S8_S4: [u32; 2] = [0xF408_0202, 125 << 25];
    const V_MOV_V1_ZERO: u32 = 0x7E02_0280;
    const V_MOV_V2_S0: u32 = 0x7E04_0200;
    const V_MOV_V0_S1: u32 = 0x7E00_0201;
    const V_CMP_EQ_U32_VCC_ZERO_V0: u32 = 0x7D84_0080;
    const S_AND_SAVEEXEC_B32_S20_VCC: u32 = 0xBE94_3C6A;
    const S_CBRANCH_EXECZ_OVER_THE_WRITE: u32 = 0xBF88_0002;
    const DS_WRITE_B32_V1_V2: [u32; 2] = [0xD834_0000, 0x0000_0201];
    const S_OR_B32_EXEC_S20: u32 = 0x887E_147E;
    const DS_READ_B32_V0_V1: [u32; 2] = [0xD8D8_0000, 0x0000_0001];
    const S_WAITCNT_LGKMCNT_0: u32 = 0xBF8C_C07F;
    const BUFFER_STORE_DWORD_V0_S8: [u32; 2] = [0xE070_0000, 0x8002_0000];

    const EMPTY: Container<'static> = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };

    const S_MOV_B32_S14_EXEC: u32 = 0xBE8E_037E;
    const S_MOV_B32_S12_EXEC: u32 = 0xBE8C_037E;
    const S_BRANCH_PAST_THE_HEAD: u32 = 0xBF82_0001;
    const S_AND_B32_EXEC_S0_S12: u32 = 0x877E_0C00;
    const V_MBCNT_LO_V8_EXEC: [u32; 2] = [0xD765_0008, 0x0001_007E];
    const V_CMP_EQ_U32_VCC_ZERO_V8: u32 = 0x7D84_1080;
    const S_AND_SAVEEXEC_B32_S0_VCC: u32 = 0xBE80_3C6A;
    const S_ANDN2_B32_S12_EXEC: u32 = 0x8A0C_7E0C;
    const S_CBRANCH_SCC1_HEAD: u32 = 0xBF85_FFF7;
    const S_MOV_B32_EXEC_S14: u32 = 0xBEFE_030E;

    #[derive(Clone, Copy)]
    enum Writer {
        LaneZero,
        EveryLane,
        EachLaneOnItsWayOut,
    }

    fn program(writer: Writer, read_after: bool) -> NativeProgram {
        let mut data_words = vec![S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.extend([V_MOV_V1_ZERO, V_MOV_V2_S0]);
        match writer {
            Writer::LaneZero => {
                data_words.extend([
                    V_CMP_EQ_U32_VCC_ZERO_V0,
                    S_AND_SAVEEXEC_B32_S20_VCC,
                    S_CBRANCH_EXECZ_OVER_THE_WRITE,
                ]);
                data_words.extend(DS_WRITE_B32_V1_V2);
                data_words.push(S_OR_B32_EXEC_S20);
            }
            Writer::EveryLane => data_words.extend(DS_WRITE_B32_V1_V2),
            Writer::EachLaneOnItsWayOut => {
                data_words.extend([
                    S_MOV_B32_S14_EXEC,
                    S_MOV_B32_S12_EXEC,
                    S_BRANCH_PAST_THE_HEAD,
                    S_AND_B32_EXEC_S0_S12,
                ]);
                data_words.extend(V_MBCNT_LO_V8_EXEC);
                data_words.extend([V_CMP_EQ_U32_VCC_ZERO_V8, S_AND_SAVEEXEC_B32_S0_VCC]);
                data_words.extend(DS_WRITE_B32_V1_V2);
                data_words.extend([
                    S_ANDN2_B32_S12_EXEC,
                    S_CBRANCH_SCC1_HEAD,
                    S_MOV_B32_EXEC_S14,
                ]);
            }
        }
        if read_after {
            data_words.extend(DS_READ_B32_V0_V1);
            data_words.push(S_WAITCNT_LGKMCNT_0);
        } else {
            data_words.push(V_MOV_V0_S1);
        }
        data_words.extend(BUFFER_STORE_DWORD_V0_S8);
        data_words.push(S_ENDPGM);
        native_of(&data_words)
    }

    const S_CBRANCH_EXECZ_OVER_THE_READ: u32 = 0xBF88_0003;

    #[derive(Clone, Copy, PartialEq)]
    enum Reader {
        Nobody,
        EveryLane,
        LaneZero,
    }

    fn lane_zero_writes_in_line(reader: Reader) -> NativeProgram {
        let mut data_words = vec![S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.extend([
            V_MOV_V1_ZERO,
            V_MOV_V2_S0,
            V_CMP_EQ_U32_VCC_ZERO_V0,
            S_AND_SAVEEXEC_B32_S20_VCC,
        ]);
        data_words.extend(DS_WRITE_B32_V1_V2);
        data_words.push(S_OR_B32_EXEC_S20);
        match reader {
            Reader::Nobody => data_words.push(V_MOV_V0_S1),
            Reader::EveryLane => {
                data_words.extend(DS_READ_B32_V0_V1);
                data_words.push(S_WAITCNT_LGKMCNT_0);
            }
            Reader::LaneZero => {
                data_words.extend([
                    V_MOV_V0_S1,
                    V_CMP_EQ_U32_VCC_ZERO_V0,
                    S_AND_SAVEEXEC_B32_S20_VCC,
                    S_CBRANCH_EXECZ_OVER_THE_READ,
                ]);
                data_words.extend(DS_READ_B32_V0_V1);
                data_words.extend([S_WAITCNT_LGKMCNT_0, S_OR_B32_EXEC_S20]);
            }
        }
        data_words.extend(BUFFER_STORE_DWORD_V0_S8);
        data_words.push(S_ENDPGM);
        native_of(&data_words)
    }

    fn native_of(data_words: &[u32]) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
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
                rsrc2: 5 << 1 | 1 << 15,
                threads: [32, 1, 1],
            }),
            code: data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect(),
        }
    }

    fn block_with(program: &ir::Program, name: &str) -> usize {
        program
            .blocks
            .iter()
            .position(|block| {
                block
                    .insts
                    .iter()
                    .any(|instruction| instruction.name() == name)
            })
            .unwrap_or_else(|| panic!("no {name}"))
    }

    fn meeting_blocks(native: &NativeProgram) -> (ir::Program, Vec<bool>, Vec<usize>) {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let entire = lower::all_lane_blocks(&current_state).expect("all-lane blocks");
        let meet = lower::one_wave_lds_meetings(&build_result, &current_state, Some(&entire));
        let location = meet
            .iter()
            .enumerate()
            .filter(|&(_, &item)| item)
            .map(|(index, _)| index)
            .collect();
        (build_result, entire, location)
    }

    fn emitted_barriers(native: &NativeProgram) -> usize {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resource::track");
        let io = io::raise(&build_result, native).expect("io::raise");
        let previous = lower::TEST_HOST_WAVE32.replace(Some(true));
        let (shader, operations) =
            shader::recording(|| emit(&EMPTY, native, &build_result, &current_state, &io, &res));
        lower::TEST_HOST_WAVE32.set(previous);
        let shader = shader.expect("emit");
        if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
            v.validate(&mut shader.dxil.clone())
                .expect("DXIL validation");
        }
        operations
            .iter()
            .filter(|operation| *operation == "barrier")
            .count()
    }

    fn fences(
        native: &NativeProgram,
    ) -> (
        ir::Program,
        structure::Structured,
        Vec<bool>,
        lower::WaveFences,
    ) {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let entire = lower::all_lane_blocks(&current_state).expect("all-lane blocks");
        let meet = lower::one_wave_lds_meetings(&build_result, &current_state, Some(&entire));
        let fences =
            lower::guarded_lds_fences(&build_result, &current_state, Some(&entire), &meet, true);
        (build_result, current_state, entire, fences)
    }

    fn inst_at(program: &ir::Program, name: &str) -> (usize, usize) {
        let block_with_result = block_with(program, name);
        (
            block_with_result,
            program.blocks[block_with_result]
                .insts
                .iter()
                .position(|instruction| instruction.name() == name)
                .expect(name),
        )
    }

    const V_MOV_V2_V0: u32 = 0x7E04_0300;
    const V_CMP_NE_U32_VCC_ZERO_V0: u32 = 0x7D8A_0080;
    const S_CBRANCH_VCCNZ_TO_THE_END: u32 = 0xBF87_0008;
    const S_CBRANCH_EXECZ_TO_THE_END: u32 = 0xBF88_0008;

    fn every_lane_writes_one_word(payload: u32, early_out: &[u32]) -> NativeProgram {
        let mut data_words = vec![S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.extend([V_MOV_V1_ZERO, payload]);
        data_words.extend(early_out);
        data_words.extend(DS_WRITE_B32_V1_V2);
        data_words.extend(DS_READ_B32_V0_V1);
        data_words.push(S_WAITCNT_LGKMCNT_0);
        data_words.extend(BUFFER_STORE_DWORD_V0_S8);
        data_words.push(S_ENDPGM);
        if !early_out.is_empty() {
            data_words.push(S_ENDPGM);
        }
        native_of(&data_words)
    }

    #[test]
    fn every_lane_reading_back_the_one_uniform_word_it_wrote_does_not_meet() {
        let native = every_lane_writes_one_word(V_MOV_V2_S0, &[]);
        let (_, _, _, fences) = fences(&native);
        assert!(fences.before.is_empty() && !fences.exit.contains(&true));
        assert_eq!(emitted_barriers(&native), 0);
    }

    #[test]
    fn every_lane_writing_its_own_value_to_one_word_meets_before_the_read() {
        let native = every_lane_writes_one_word(V_MOV_V2_V0, &[]);
        let (p, _, entire, fences) = fences(&native);
        let read = inst_at(&p, "ds_read_b32");
        assert!(entire[read.0], "the read runs on every lane");
        assert_eq!(fences.before.iter().copied().collect::<Vec<_>>(), [read]);
        assert_eq!(emitted_barriers(&native), 1);
    }

    #[test]
    fn a_one_thread_group_does_not_meet_itself_over_its_own_write() {
        let mut native = every_lane_writes_one_word(V_MOV_V2_V0, &[]);
        let StageIo::Cs(cs) = &mut native.io else {
            panic!("a compute program");
        };
        cs.threads = [1, 1, 1];
        assert_eq!(emitted_barriers(&native), 0);
    }

    fn widened_early_outs(native: &NativeProgram) -> (ir::Program, Vec<usize>) {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let previous = lower::TEST_HOST_WAVE32.replace(Some(true));
        let early = lower::one_wave_lds_early_outs(&build_result, &current_state, native);
        lower::TEST_HOST_WAVE32.set(previous);
        let mut early: Vec<usize> = early.into_iter().collect();
        early.sort_unstable();
        (build_result, early)
    }

    #[test]
    fn a_wave_wide_early_out_to_the_end_is_kept_so_the_lanes_left_meet() {
        for (early_out, branch) in [
            (
                &[V_CMP_EQ_U32_VCC_ZERO_V0, S_CBRANCH_VCCNZ_TO_THE_END][..],
                "s_cbranch_vccnz",
            ),
            (
                &[
                    V_CMP_NE_U32_VCC_ZERO_V0,
                    S_AND_SAVEEXEC_B32_S20_VCC,
                    S_CBRANCH_EXECZ_TO_THE_END,
                ][..],
                "s_cbranch_execz",
            ),
        ] {
            let native = every_lane_writes_one_word(V_MOV_V2_V0, early_out);
            let (p, early) = widened_early_outs(&native);
            assert_eq!(early, [block_with(&p, branch)], "{branch}");
            assert_eq!(emitted_barriers(&native), 1, "{branch}");
        }
    }

    const S_CBRANCH_VCCNZ_PAST_THE_LOOP: u32 = 0xBF87_000B;
    const S_CBRANCH_VCCZ_OUT_OF_THE_LOOP: u32 = 0xBF86_0001;
    const S_BRANCH_BACK_TO_THE_HEAD: u32 = 0xBF82_FFF8;

    fn every_lane_meets_its_word_in_a_loop_it_leaves_as_a_wave() -> NativeProgram {
        let mut data_words = vec![S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.extend([
            V_MOV_V1_ZERO,
            V_MOV_V2_V0,
            V_CMP_EQ_U32_VCC_ZERO_V0,
            S_CBRANCH_VCCNZ_PAST_THE_LOOP,
        ]);
        data_words.extend(DS_WRITE_B32_V1_V2);
        data_words.extend(DS_READ_B32_V0_V1);
        data_words.extend([
            S_WAITCNT_LGKMCNT_0,
            V_CMP_NE_U32_VCC_ZERO_V0,
            S_CBRANCH_VCCZ_OUT_OF_THE_LOOP,
            S_BRANCH_BACK_TO_THE_HEAD,
        ]);
        data_words.extend(BUFFER_STORE_DWORD_V0_S8);
        data_words.extend([S_ENDPGM, S_ENDPGM]);
        native_of(&data_words)
    }

    #[test]
    fn a_wave_wide_loop_exit_behind_an_early_out_is_kept_so_the_lanes_meet_inside() {
        let native = every_lane_meets_its_word_in_a_loop_it_leaves_as_a_wave();
        let (p, early) = widened_early_outs(&native);
        let mut expected = vec![
            block_with(&p, "s_cbranch_vccnz"),
            block_with(&p, "s_cbranch_vccz"),
        ];
        expected.sort_unstable();
        assert_eq!(early, expected);
        assert_eq!(emitted_barriers(&native), 1);
    }

    const S_CBRANCH_EXECZ_PAST_THE_WRITE: u32 = 0xBF88_0002;

    #[test]
    fn a_wave_wide_early_out_over_lds_no_lane_reads_stays_per_lane() {
        let mut data_words = vec![S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.extend([
            V_MOV_V1_ZERO,
            V_MOV_V2_V0,
            V_CMP_EQ_U32_VCC_ZERO_V0,
            S_CBRANCH_VCCNZ_TO_THE_END,
        ]);
        data_words.extend(DS_WRITE_B32_V1_V2);
        data_words.extend([
            V_CMP_NE_U32_VCC_ZERO_V0,
            S_AND_SAVEEXEC_B32_S20_VCC,
            S_CBRANCH_EXECZ_PAST_THE_WRITE,
        ]);
        data_words.extend(DS_WRITE_B32_V1_V2);
        data_words.extend([S_ENDPGM, S_ENDPGM]);
        assert_eq!(
            widened_early_outs(&native_of(&data_words)).1,
            Vec::<usize>::new()
        );
    }

    #[test]
    fn a_wave_wide_early_out_with_no_lds_hazard_behind_it_stays_per_lane() {
        let native = every_lane_writes_one_word(
            V_MOV_V2_S0,
            &[V_CMP_EQ_U32_VCC_ZERO_V0, S_CBRANCH_VCCNZ_TO_THE_END],
        );
        assert_eq!(widened_early_outs(&native).1, Vec::<usize>::new());
    }

    #[test]
    fn a_lane_guarded_lds_write_every_lane_passes_meets_before_the_next_read() {
        let native = lane_zero_writes_in_line(Reader::EveryLane);
        let (p, current_state, entire, fences) = fences(&native);
        let (wb, wi) = inst_at(&p, "ds_write_b32");
        assert!(entire[wb], "the write sits in flow every lane runs");
        assert!(current_state.guards[wb][wi].is_some(), "only lane 0 writes");
        let read = inst_at(&p, "ds_read_b32");
        assert!(entire[read.0], "the read runs on every lane");
        assert_eq!(fences.before.iter().copied().collect::<Vec<_>>(), [read]);
        assert!(!fences.exit.contains(&true));
        assert_eq!(emitted_barriers(&native), 1);
    }

    #[test]
    fn a_lane_guarded_lds_write_meets_before_the_lane_region_that_reads_it() {
        let native = lane_zero_writes_in_line(Reader::LaneZero);
        let (p, _, entire, fences) = fences(&native);
        let (wb, _) = inst_at(&p, "ds_write_b32");
        let (rb, _) = inst_at(&p, "ds_read_b32");
        assert!(!entire[rb], "the read runs in a lane region");
        assert!(fences.before.is_empty());
        let exits: Vec<usize> = (0..fences.exit.len())
            .filter(|&index| fences.exit[index])
            .collect();
        assert_eq!(exits, [wb]);
        assert_eq!(emitted_barriers(&native), 1);
    }

    #[test]
    fn a_lane_guarded_lds_write_nobody_reads_does_not_meet() {
        let native = lane_zero_writes_in_line(Reader::Nobody);
        let (_, _, _, fences) = fences(&native);
        assert!(fences.before.is_empty() && !fences.exit.contains(&true));
        assert_eq!(emitted_barriers(&native), 0);
    }

    #[test]
    fn a_lane_region_lds_write_read_after_the_merge_meets_at_the_merge() {
        let native = program(Writer::LaneZero, true);
        let (p, entire, location) = meeting_blocks(&native);
        let write = block_with(&p, "ds_write_b32");
        let read = block_with(&p, "ds_read_b32");
        assert!(!entire[write], "the write runs in a lane region");
        assert!(entire[read], "the read runs on every lane");
        assert_eq!(location, [read]);
        assert_eq!(emitted_barriers(&native), 1);
    }

    #[test]
    fn a_loop_each_lane_leaves_on_its_own_meets_after_the_loop_not_at_its_test() {
        let native = program(Writer::EachLaneOnItsWayOut, true);
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let tests = lower::own_loop_tests(&current_state).expect("own loop tests");
        let (_, entire, location) = meeting_blocks(&native);
        let test = block_with(&build_result, "s_cbranch_scc1");
        assert!(entire[test] && tests[test], "{entire:?} {tests:?}");
        assert_eq!(location, [block_with(&build_result, "ds_read_b32")]);
        assert_eq!(emitted_barriers(&native), 1);
    }

    #[test]
    fn meetings_never_land_in_a_lane_region() {
        for (writer, read_after) in [
            (Writer::LaneZero, true),
            (Writer::LaneZero, false),
            (Writer::EveryLane, true),
            (Writer::EachLaneOnItsWayOut, true),
        ] {
            let (_, entire, location) = meeting_blocks(&program(writer, read_after));
            assert!(
                location.iter().all(|&this_location| entire[this_location]),
                "{location:?}"
            );
        }
    }

    #[test]
    fn a_lane_region_lds_write_nobody_reads_does_not_meet() {
        let native = program(Writer::LaneZero, false);
        assert_eq!(meeting_blocks(&native).2, Vec::<usize>::new());
        assert_eq!(emitted_barriers(&native), 0);
    }

    #[test]
    fn an_lds_write_every_lane_makes_does_not_meet() {
        let native = program(Writer::EveryLane, true);
        assert_eq!(meeting_blocks(&native).2, Vec::<usize>::new());
        assert_eq!(emitted_barriers(&native), 0);
    }
}

mod first_lane_broadcast_tests {
    use super::super::emit;
    use super::super::{lower, shader, validator::Validator};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{Container, io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_MOV_S5_ZERO: u32 = 0xBE85_0380;
    const S_LOAD_DWORDX4_S8_S4: [u32; 2] = [0xF408_0202, 125 << 25];
    const V_MBCNT_LO_V8_EXEC: [u32; 2] = [0xD765_0008, 0x0001_007E];
    const S_MOV_B32_S14_EXEC: u32 = 0xBE8E_037E;
    const V_CMPX_EQ_U32_ZERO_V8: u32 = 0x7DA4_1080;
    const V_CMPX_EQ_U32_ZERO_V0: u32 = 0x7DA4_0080;
    const V_CMP_EQ_U32_VCC_ZERO_V8: u32 = 0x7D84_1080;
    const S_ANDN2_B32_EXEC_EXEC_VCC: u32 = 0x8A7E_6A7E;
    const S_CBRANCH_EXECZ_OVER_THE_WRITE: u32 = 0xBF88_0005;
    const V_MOV_V1_ZERO: u32 = 0x7E02_0280;
    const V_MOV_V1_FOUR: u32 = 0x7E02_0284;
    const V_MOV_V2_S0: u32 = 0x7E04_0200;
    const V_MOV_V3_S0: u32 = 0x7E06_0200;
    const DS_WRITE_B32_V1_V2: [u32; 2] = [0xD834_0000, 0x0000_0201];
    const DS_WRITE_B32_V1_V8: [u32; 2] = [0xD834_0000, 0x0000_0801];
    const S_ANDN2_B32_EXEC_S14_EXEC: u32 = 0x8A7E_7E0E;
    const S_WAITCNT_LGKMCNT_0: u32 = 0xBF8C_C07F;
    const S_MOV_B32_EXEC_S14: u32 = 0xBEFE_030E;

    const EMPTY: Container<'static> = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };

    #[derive(Clone, Copy, PartialEq)]
    enum Twist {
        None,
        SameScalar,
        LaneZeroTest,
        WriteBeforeRead,
        OtherRegister,
        OtherSlot,
        AllButTheLowestWrite,
    }

    fn program(twist: Twist) -> NativeProgram {
        let target: u32 = match twist {
            Twist::SameScalar => 3,
            Twist::OtherRegister => 8,
            _ => 2,
        };
        let mut data_words = vec![S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.extend(V_MBCNT_LO_V8_EXEC);
        data_words.push(S_MOV_B32_S14_EXEC);
        match twist {
            Twist::LaneZeroTest => data_words.push(V_CMPX_EQ_U32_ZERO_V0),
            Twist::AllButTheLowestWrite => {
                data_words.extend([V_CMP_EQ_U32_VCC_ZERO_V8, S_ANDN2_B32_EXEC_EXEC_VCC])
            }
            _ => data_words.push(V_CMPX_EQ_U32_ZERO_V8),
        }
        data_words.extend([
            S_CBRANCH_EXECZ_OVER_THE_WRITE,
            V_MOV_V1_ZERO,
            V_MOV_V2_S0,
            V_MOV_V3_S0,
        ]);
        data_words.extend(DS_WRITE_B32_V1_V2);
        data_words.push(S_ANDN2_B32_EXEC_S14_EXEC);
        data_words.push(if twist == Twist::OtherSlot {
            V_MOV_V1_FOUR
        } else {
            V_MOV_V1_ZERO
        });
        if twist == Twist::WriteBeforeRead {
            data_words.extend(DS_WRITE_B32_V1_V8);
        }
        data_words.extend([0xD8D8_0000, target << 24 | 1]);
        data_words.extend([S_WAITCNT_LGKMCNT_0, S_MOV_B32_EXEC_S14]);
        data_words.extend([0xE070_0000, 0x8002_0000 | target << 8]);
        data_words.push(S_ENDPGM);
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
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
                rsrc2: 5 << 1 | 1 << 15,
                threads: [32, 1, 1],
            }),
            code: data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect(),
        }
    }

    fn found(native: &NativeProgram) -> (ir::Program, Vec<((usize, usize), usize)>) {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let mut everything: Vec<_> =
            lower::first_lane_broadcasts(&build_result, &current_state, 128)
                .into_iter()
                .collect();
        everything.sort_unstable();
        (build_result, everything)
    }

    fn lane_reads(native: &NativeProgram) -> usize {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resource::track");
        let io = io::raise(&build_result, native).expect("io::raise");
        let previous = lower::TEST_HOST_WAVE32.replace(Some(true));
        let (shader, operations) =
            shader::recording(|| emit(&EMPTY, native, &build_result, &current_state, &io, &res));
        lower::TEST_HOST_WAVE32.set(previous);
        let shader = shader.expect("emit");
        if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
            v.validate(&mut shader.dxil.clone())
                .expect("DXIL validation");
        }
        operations
            .iter()
            .filter(|operation| *operation == "waveReadLaneAt.i32")
            .count()
    }

    fn at(program: &ir::Program, name: &str) -> (usize, usize) {
        program
            .blocks
            .iter()
            .enumerate()
            .find_map(|(index, block)| {
                block
                    .insts
                    .iter()
                    .position(|instruction| instruction.name() == name)
                    .map(|item| (index, item))
            })
            .unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn the_lowest_lane_store_read_back_by_the_others_is_a_lane_read() {
        let native = program(Twist::None);
        let (p, everything) = found(&native);
        let writer = at(&p, "v_cmpx_eq_u32").0;
        assert_eq!(everything, [(at(&p, "ds_read_b32"), writer)]);
        assert_eq!(lane_reads(&native), 1);
    }

    #[test]
    fn a_register_moved_from_the_stored_scalar_is_read_from_the_writer() {
        let native = program(Twist::SameScalar);
        let (p, everything) = found(&native);
        assert_eq!(
            everything.iter().map(|&(read, _)| read).collect::<Vec<_>>(),
            [at(&p, "ds_read_b32")]
        );
        assert_eq!(lane_reads(&native), 1);
    }

    #[test]
    fn a_store_by_lane_zero_is_not_a_lowest_lane_broadcast() {
        let native = program(Twist::LaneZeroTest);
        assert_eq!(found(&native).1, []);
        assert_eq!(lane_reads(&native), 0);
    }

    #[test]
    fn an_lds_write_before_the_read_keeps_the_load() {
        let native = program(Twist::WriteBeforeRead);
        assert_eq!(found(&native).1, []);
        assert_eq!(lane_reads(&native), 0);
    }

    #[test]
    fn a_read_into_a_register_that_never_held_the_stored_value_keeps_the_load() {
        let native = program(Twist::OtherRegister);
        assert_eq!(found(&native).1, []);
        assert_eq!(lane_reads(&native), 0);
    }

    #[test]
    fn a_read_of_a_slot_the_writer_did_not_store_keeps_the_load() {
        let native = program(Twist::OtherSlot);
        assert_eq!(found(&native).1, []);
        assert_eq!(lane_reads(&native), 0);
    }

    #[test]
    fn a_store_by_every_lane_but_the_lowest_keeps_the_load() {
        let native = program(Twist::AllButTheLowestWrite);
        assert_eq!(found(&native).1, []);
        assert_eq!(lane_reads(&native), 0);
    }
}

mod lds_or_reduction_tests {
    use super::super::emit;
    use super::super::{lower, shader, validator::Validator};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{Container, io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_MOV_S5_ZERO: u32 = 0xBE85_0380;
    const S_LOAD_DWORDX4_S8_S4: [u32; 2] = [0xF408_0202, 125 << 25];
    const S_MOV_B32_S14_EXEC: u32 = 0xBE8E_037E;
    const V_CMPX_EQ_U32_ZERO_V0: u32 = 0x7DA4_0080;
    const V_MOV_V1_ZERO: u32 = 0x7E02_0280;
    const V_MOV_V1_FOUR: u32 = 0x7E02_0284;
    const DS_WRITE_B32_V1_V1: [u32; 2] = [0xD834_0000, 0x0000_0101];
    const DS_WRITE_B32_V1_V0: [u32; 2] = [0xD834_0000, 0x0000_0001];
    const S_MOV_B32_EXEC_S14: u32 = 0xBEFE_030E;
    const V_CMP_GT_U32_VCC_SIXTEEN_V0: u32 = 0x7D88_0090;
    const S_AND_SAVEEXEC_B32_S20_VCC: u32 = 0xBE94_3C6A;
    const V_CMP_NE_U32_VCC_ZERO_V0: u32 = 0x7D8A_0080;
    const S_AND_SAVEEXEC_B32_S21_VCC: u32 = 0xBE95_3C6A;
    const DS_OR_B32_V1_V0: [u32; 2] = [0xD828_0000, 0x0000_0001];
    const S_MOV_B32_EXEC_S21: u32 = 0xBEFE_0315;
    const DS_READ_B32_V3_V1: [u32; 2] = [0xD8D8_0000, 0x0300_0001];
    const S_WAITCNT_LGKMCNT_0: u32 = 0xBF8C_C07F;
    const BUFFER_STORE_DWORD_V3_S8: [u32; 2] = [0xE070_0000, 0x8002_0300];
    const S_MOV_B32_S30_TWO: u32 = 0xBE9E_0382;
    const S_SUB_U32_S30_S30_ONE: u32 = 0x809E_811E;
    const S_CMP_LG_U32_S30_ZERO: u32 = 0xBF07_801E;
    const S_CBRANCH_SCC1: u32 = 0xBF85_0000;

    const EMPTY: Container<'static> = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };

    #[derive(Clone, Copy, PartialEq)]
    enum Twist {
        None,
        InitFromALane,
        StoreAfterTheOr,
        ReadOfAnotherSlot,
        OrOfAnotherSlot,
        InAScalarLoop,
    }

    fn program(twist: Twist) -> NativeProgram {
        let mut data_words = vec![S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.extend([S_MOV_B32_S14_EXEC, V_CMPX_EQ_U32_ZERO_V0, V_MOV_V1_ZERO]);
        data_words.extend(if twist == Twist::InitFromALane {
            DS_WRITE_B32_V1_V0
        } else {
            DS_WRITE_B32_V1_V1
        });
        data_words.extend([
            S_MOV_B32_EXEC_S14,
            V_CMP_GT_U32_VCC_SIXTEEN_V0,
            S_AND_SAVEEXEC_B32_S20_VCC,
        ]);
        let looped = twist == Twist::InAScalarLoop;
        let mut region = if looped {
            vec![S_MOV_B32_S30_TWO]
        } else {
            Vec::new()
        };
        region.extend([
            V_CMP_NE_U32_VCC_ZERO_V0,
            S_AND_SAVEEXEC_B32_S21_VCC,
            if twist == Twist::OrOfAnotherSlot {
                V_MOV_V1_FOUR
            } else {
                V_MOV_V1_ZERO
            },
        ]);
        region.extend(DS_OR_B32_V1_V0);
        if twist == Twist::StoreAfterTheOr {
            region.extend(DS_WRITE_B32_V1_V0);
        }
        region.extend([
            S_MOV_B32_EXEC_S21,
            if twist == Twist::ReadOfAnotherSlot {
                V_MOV_V1_FOUR
            } else {
                V_MOV_V1_ZERO
            },
        ]);
        region.extend(DS_READ_B32_V3_V1);
        region.push(S_WAITCNT_LGKMCNT_0);
        region.extend(BUFFER_STORE_DWORD_V3_S8);
        if looped {
            region.extend([S_SUB_U32_S30_S30_ONE, S_CMP_LG_U32_S30_ZERO]);
            region.push(S_CBRANCH_SCC1 | u32::from((-(region.len() as i16)) as u16));
        }
        data_words.push(0xBF88_0000 | region.len() as u32);
        data_words.extend(region);
        data_words.push(S_ENDPGM);
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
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
                rsrc2: 5 << 1 | 1 << 15,
                threads: [32, 1, 1],
            }),
            code: data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect(),
        }
    }

    fn found(native: &NativeProgram) -> (ir::Program, lower::OrReductions) {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let located = lower::or_reductions_of(&build_result, &current_state, [32, 1, 1], 128, 128);
        (build_result, located)
    }

    fn wave_ors(native: &NativeProgram) -> usize {
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resource::track");
        let io = io::raise(&build_result, native).expect("io::raise");
        let previous = lower::TEST_HOST_WAVE32.replace(Some(true));
        let (shader, operations) =
            shader::recording(|| emit(&EMPTY, native, &build_result, &current_state, &io, &res));
        lower::TEST_HOST_WAVE32.set(previous);
        let shader = shader.expect("emit");
        if let Ok(mut v) = Validator::load(Validator::default_path().as_deref()) {
            v.validate(&mut shader.dxil.clone())
                .expect("DXIL validation");
        }
        operations
            .iter()
            .filter(|operation| *operation == "waveActiveBit.i32")
            .count()
    }

    fn at(program: &ir::Program, name: &str) -> (usize, usize) {
        program
            .blocks
            .iter()
            .enumerate()
            .find_map(|(index, block)| {
                block
                    .insts
                    .iter()
                    .position(|instruction| instruction.name() == name)
                    .map(|item| (index, item))
            })
            .unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn a_first_thread_zero_ored_by_the_lanes_still_here_is_a_wave_or() {
        let native = program(Twist::None);
        let (p, located) = found(&native);
        assert_eq!(
            located.reads.into_iter().collect::<Vec<_>>(),
            [(at(&p, "ds_read_b32"), (0, 0))]
        );
        assert_eq!(
            located.ors.into_iter().collect::<Vec<_>>(),
            [(at(&p, "ds_or_b32"), (0, true))]
        );
        assert_eq!(wave_ors(&native), 1);
    }

    #[test]
    fn a_start_value_no_lane_is_known_to_write_keeps_the_load() {
        let native = program(Twist::InitFromALane);
        assert!(found(&native).1.reads.is_empty());
        assert_eq!(wave_ors(&native), 0);
    }

    #[test]
    fn a_store_to_the_slot_besides_the_ors_keeps_the_load() {
        let native = program(Twist::StoreAfterTheOr);
        assert!(found(&native).1.reads.is_empty());
        assert_eq!(wave_ors(&native), 0);
    }

    #[test]
    fn a_read_of_a_slot_no_lane_ored_keeps_the_load() {
        let native = program(Twist::ReadOfAnotherSlot);
        assert!(found(&native).1.reads.is_empty());
        assert_eq!(wave_ors(&native), 0);
    }

    #[test]
    fn an_or_into_another_slot_keeps_the_load() {
        let native = program(Twist::OrOfAnotherSlot);
        assert!(found(&native).1.reads.is_empty());
        assert_eq!(wave_ors(&native), 0);
    }

    #[test]
    fn ors_and_a_read_inside_a_loop_keep_the_load() {
        let native = program(Twist::InAScalarLoop);
        assert!(found(&native).1.reads.is_empty());
        assert_eq!(wave_ors(&native), 0);
    }
}

mod lane_loop_exit_tests {
    use super::super::{lower, shader};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{Container, io, ir, resource, structure};

    const EMPTY: Container<'static> = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };

    const V_MOV_V3_S5: u32 = 0x7E06_0205;
    const S_MOV_S5_ZERO: u32 = 0xBE85_0380;
    const S_LOAD_DWORDX4_S8_S4: [u32; 2] = [0xF408_0202, 125 << 25];
    const V_MOV_V2_S0: u32 = 0x7E04_0200;
    const S_MOV_B32_S14_EXEC: u32 = 0xBE8E_037E;
    const V_MOV_V5_ZERO: u32 = 0x7E0A_0280;
    const V_CMP_LT_U32_VCC_V5_V0: u32 = 0x7D82_0105;
    const S_AND_B32_EXEC_EXEC_VCC: u32 = 0x877E_6A7E;
    const S_CBRANCH_EXECZ_PAST_THE_LOOP: u32 = 0xBF88_0002;
    const V_ADD_V5_ONE: u32 = 0x4A0A_0A81;
    const S_BRANCH_BACK_TO_THE_TEST: u32 = 0xBF82_FFFB;
    const S_MOV_B32_EXEC_S14: u32 = 0xBEFE_030E;
    const V_LSHL_V1_V3_BY_9: u32 = 0x3402_0689;
    const V_LSHL_V4_V0_BY_2: u32 = 0x3408_0082;
    const DS_WRITE_B32_V1_V2: [u32; 2] = [0xD834_0000, 0x0000_0201];
    const DS_READ_B32_V0_V4: [u32; 2] = [0xD8D8_0000, 0x0000_0004];
    const S_WAITCNT_LGKMCNT_0: u32 = 0xBF8C_C07F;
    const BUFFER_STORE_DWORD_V0_S8: [u32; 2] = [0xE070_0000, 0x8002_0000];
    const S_ENDPGM: u32 = 0xBF81_0000;

    fn program(content: &[u32]) -> NativeProgram {
        let mut data_words = vec![V_MOV_V3_S5, S_MOV_S5_ZERO];
        data_words.extend(S_LOAD_DWORDX4_S8_S4);
        data_words.push(V_MOV_V2_S0);
        data_words.extend(content);
        data_words.extend(BUFFER_STORE_DWORD_V0_S8);
        data_words.push(S_ENDPGM);
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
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
                rsrc2: 5 << 1 | 1 << 7 | 1 << 15,
                threads: [32, 1, 1],
            }),
            code: data_words
                .iter()
                .flat_map(|data_word| data_word.to_le_bytes())
                .collect(),
        }
    }

    fn jump_latched_loop() -> Vec<u32> {
        vec![
            S_MOV_B32_S14_EXEC,
            V_MOV_V5_ZERO,
            V_CMP_LT_U32_VCC_V5_V0,
            S_AND_B32_EXEC_EXEC_VCC,
            S_CBRANCH_EXECZ_PAST_THE_LOOP,
            V_ADD_V5_ONE,
            S_BRANCH_BACK_TO_THE_TEST,
            S_MOV_B32_EXEC_S14,
        ]
    }

    fn group_indexed_lds() -> Vec<u32> {
        let mut content = vec![V_LSHL_V1_V3_BY_9, V_LSHL_V4_V0_BY_2];
        content.extend(DS_WRITE_B32_V1_V2);
        content.extend(DS_READ_B32_V0_V4);
        content.push(S_WAITCNT_LGKMCNT_0);
        content
    }

    fn block_with(program: &ir::Program, name: &str) -> usize {
        program
            .blocks
            .iter()
            .position(|block| {
                block
                    .insts
                    .iter()
                    .any(|instruction| instruction.name() == name)
            })
            .unwrap_or_else(|| panic!("no {name}"))
    }

    fn rpo(program: &ir::Program) -> Vec<usize> {
        let mut rpo = vec![usize::MAX; program.blocks.len()];
        for (index, b) in ir::reverse_postorder(&program.blocks)
            .into_iter()
            .enumerate()
        {
            rpo[b] = index;
        }
        rpo
    }

    #[test]
    fn a_jump_latched_lane_loop_takes_its_limit_at_its_own_exit_test() {
        let native = program(&jump_latched_loop());
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let (test, latch, output) = (
            block_with(&build_result, "s_cbranch_execz"),
            block_with(&build_result, "v_add_nc_u32"),
            block_with(&build_result, "buffer_store_dword"),
        );
        let rpo = rpo(&build_result);
        let header = (0..build_result.blocks.len())
            .find(|&index| {
                build_result.blocks[index].preds.contains(&latch) && rpo[index] <= rpo[latch]
            })
            .expect("header");
        let folds = lower::guard_exits(&current_state, &rpo, &[header]);
        assert_eq!(folds.len(), 1, "{folds:?}");
        let (&location, located) = folds.iter().next().expect("fold");
        assert_eq!(
            (location, located.as_slice()),
            (test, &[(header, output)][..])
        );
    }

    struct LaneLoop {
        st: structure::Structured,
        rpo: Vec<usize>,
        header: usize,
        test: usize,
        latch: usize,
        out: usize,
    }

    fn lane_loop() -> LaneLoop {
        let native = program(&jump_latched_loop());
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let st = structure::structure(&build_result).expect("structure");
        let (test, latch, output) = (
            block_with(&build_result, "s_cbranch_execz"),
            block_with(&build_result, "v_add_nc_u32"),
            block_with(&build_result, "buffer_store_dword"),
        );
        let rpo: Vec<usize> = rpo(&build_result)
            .into_iter()
            .map(|item| {
                if item == usize::MAX {
                    item
                } else {
                    2 * item + 2
                }
            })
            .collect();
        let header = (0..build_result.blocks.len())
            .find(|&index| {
                build_result.blocks[index].preds.contains(&latch) && rpo[index] <= rpo[latch]
            })
            .expect("header");
        assert!(matches!(st.exits[latch], structure::LaneExit::Jump(t) if t == header));
        LaneLoop {
            st,
            rpo,
            header,
            test,
            latch,
            out: output,
        }
    }

    fn add_block(lane_loop: &mut LaneLoop, exit: structure::LaneExit, rpo: usize) -> usize {
        lane_loop.st.exits.push(exit);
        lane_loop.rpo.push(rpo);
        lane_loop.st.exits.len() - 1
    }

    fn retarget(exit: &mut structure::LaneExit, origin: usize, destination: usize) {
        match exit {
            structure::LaneExit::Jump(jump) if *jump == origin => *jump = destination,
            structure::LaneExit::Branch {
                taken: claimed,
                not_taken,
                ..
            } => {
                for item in [claimed, not_taken] {
                    if *item == origin {
                        *item = destination;
                    }
                }
            }
            _ => {}
        }
    }

    fn loop_with_a_body_block(second_exit: bool) -> (LaneLoop, usize) {
        let mut lane_loop_result = lane_loop();
        let structure::LaneExit::Branch {
            taken: claimed,
            not_taken,
            ..
        } = lane_loop_result.st.exits[lane_loop_result.test]
        else {
            panic!("test exit")
        };
        let inside = if claimed == lane_loop_result.out {
            not_taken
        } else {
            claimed
        };
        let exit = if second_exit {
            structure::LaneExit::Branch {
                when: structure::Bool::TRUE,
                taken: inside,
                not_taken: lane_loop_result.out,
            }
        } else {
            structure::LaneExit::Jump(inside)
        };
        let location = lane_loop_result.rpo[inside] - 1;
        let content = add_block(&mut lane_loop_result, exit, location);
        retarget(
            &mut lane_loop_result.st.exits[lane_loop_result.test],
            inside,
            content,
        );
        (lane_loop_result, content)
    }

    fn loop_with_a_new_header(bypass: bool) -> (LaneLoop, usize) {
        let mut lane_loop_result = lane_loop();
        let previous = lane_loop_result.header;
        let exit = if bypass {
            structure::LaneExit::Branch {
                when: structure::Bool::TRUE,
                taken: previous,
                not_taken: lane_loop_result.latch,
            }
        } else {
            structure::LaneExit::Jump(previous)
        };
        let location = lane_loop_result.rpo[previous] - 1;
        let header = add_block(&mut lane_loop_result, exit, location);
        for index in (0..header).filter(|&index| {
            index != lane_loop_result.latch && lane_loop_result.rpo[index] != usize::MAX
        }) {
            retarget(&mut lane_loop_result.st.exits[index], previous, header);
        }
        lane_loop_result.st.exits[lane_loop_result.latch] = structure::LaneExit::Jump(header);
        lane_loop_result.header = header;
        (lane_loop_result, header)
    }

    #[test]
    fn a_loop_with_a_second_exit_takes_its_limit_at_the_test_that_cuts_its_latch() {
        let (plain, _) = loop_with_a_body_block(false);
        let folds = lower::guard_exits(&plain.st, &plain.rpo, &[plain.header]);
        assert_eq!(
            folds.get(&plain.test),
            Some(&vec![(plain.header, plain.out)]),
            "{folds:?}"
        );
        let (two_exits, body) = loop_with_a_body_block(true);
        assert!(
            matches!(two_exits.st.exits[two_exits.latch], structure::LaneExit::Jump(t) if t == two_exits.header)
        );
        assert!(
            matches!(two_exits.st.exits[body], structure::LaneExit::Branch { not_taken, .. } if not_taken == two_exits.out)
        );
        let folds = lower::guard_exits(&two_exits.st, &two_exits.rpo, &[two_exits.header]);
        assert_eq!(folds.len(), 1, "{folds:?}");
        assert_eq!(
            folds.get(&two_exits.test),
            Some(&vec![(two_exits.header, two_exits.out)]),
            "{folds:?}"
        );
    }

    #[test]
    fn a_loop_with_a_continue_edge_takes_its_limit_at_the_test_that_cuts_its_jump_latch() {
        let mut l = lane_loop();
        let structure::LaneExit::Branch {
            taken: claimed,
            not_taken,
            ..
        } = l.st.exits[l.test]
        else {
            panic!("test exit")
        };
        let inside = if claimed == l.out { not_taken } else { claimed };
        let location = l.rpo[inside] - 1;
        let header = l.header;
        let content = add_block(
            &mut l,
            structure::LaneExit::Branch {
                when: structure::Bool::TRUE,
                taken: header,
                not_taken: inside,
            },
            location,
        );
        retarget(&mut l.st.exits[l.test], inside, content);
        assert!(matches!(l.st.exits[l.latch], structure::LaneExit::Jump(t) if t == header));
        let folds = lower::guard_exits(&l.st, &l.rpo, &[header]);
        assert_eq!(folds.len(), 1, "{folds:?}");
        assert_eq!(
            folds.get(&l.test),
            Some(&vec![(header, l.out)]),
            "{folds:?}"
        );
    }

    #[test]
    fn a_loop_whose_latch_is_reachable_around_its_test_keeps_its_latch_guard() {
        let (through_test, _) = loop_with_a_new_header(false);
        let folds = lower::guard_exits(&through_test.st, &through_test.rpo, &[through_test.header]);
        assert_eq!(
            folds.get(&through_test.test),
            Some(&vec![(through_test.header, through_test.out)]),
            "{folds:?}"
        );
        let (around_test, header) = loop_with_a_new_header(true);
        assert_ne!(header, around_test.test);
        assert!(
            matches!(around_test.st.exits[around_test.latch], structure::LaneExit::Jump(t) if t == header)
        );
        assert!(lower::guard_exits(&around_test.st, &around_test.rpo, &[header]).is_empty());
    }

    #[test]
    fn a_loop_whose_latch_paths_each_pass_their_own_exit_test_takes_its_limit_at_every_one() {
        let mut lane_loop_result = lane_loop();
        let (previous, latch, output) = (
            lane_loop_result.header,
            lane_loop_result.latch,
            lane_loop_result.out,
        );
        let location = lane_loop_result.rpo[latch].min(lane_loop_result.rpo[output]) - 1;
        let second = add_block(
            &mut lane_loop_result,
            structure::LaneExit::Branch {
                when: structure::Bool::TRUE,
                taken: latch,
                not_taken: output,
            },
            location,
        );
        let location = lane_loop_result.rpo[previous] - 1;
        let header = add_block(
            &mut lane_loop_result,
            structure::LaneExit::Branch {
                when: structure::Bool::TRUE,
                taken: previous,
                not_taken: second,
            },
            location,
        );
        for index in
            (0..second).filter(|&index| index != latch && lane_loop_result.rpo[index] != usize::MAX)
        {
            retarget(&mut lane_loop_result.st.exits[index], previous, header);
        }
        lane_loop_result.st.exits[latch] = structure::LaneExit::Jump(header);
        let folds = lower::guard_exits(&lane_loop_result.st, &lane_loop_result.rpo, &[header]);
        assert_eq!(folds.len(), 2, "{folds:?}");
        assert_eq!(
            folds.get(&lane_loop_result.test),
            Some(&vec![(header, output)]),
            "{folds:?}"
        );
        assert_eq!(
            folds.get(&second),
            Some(&vec![(header, output)]),
            "{folds:?}"
        );
    }

    #[test]
    fn a_loop_latched_by_a_branch_keeps_its_latch_guard() {
        let lane_loop_result = lane_loop();
        let mut branch_latched = lane_loop_result.st.clone();
        branch_latched.exits[lane_loop_result.latch] = structure::LaneExit::Branch {
            taken: lane_loop_result.header,
            not_taken: lane_loop_result.out,
            when: structure::Bool::TRUE,
        };
        assert!(
            lower::guard_exits(
                &branch_latched,
                &lane_loop_result.rpo,
                &[lane_loop_result.header]
            )
            .is_empty()
        );
    }

    #[test]
    fn group_indexed_lds_addresses_are_found_and_thread_indexed_ones_are_not() {
        let native = program(&group_indexed_lds());
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let io = io::raise(&build_result, &native).expect("IO");
        let derived = lower::group_derived(&build_result, &io);
        let address = |name: &str| {
            let instruction = build_result
                .blocks
                .iter()
                .flat_map(|block| &block.insts)
                .find(|item| item.name() == name)
                .expect(name);
            let crate::gfx10::Fields::Ds {
                addr: Some(crate::gfx10::Operand::Vector { reg: register, .. }),
                ..
            } = &instruction.fields
            else {
                panic!("{name} address")
            };
            instruction
                .read(ir::Reg::V(*register))
                .expect("address value")
        };
        assert!(derived.contains(&address("ds_write_b32")));
        assert!(!derived.contains(&address("ds_read_b32")));
    }

    #[test]
    fn the_blocks_after_a_lane_loop_are_behind_it_and_the_loop_is_not() {
        let native = program(&jump_latched_loop());
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let later = lower::after_own_loops(&current_state).expect("after own loops");
        let inside = lower::own_loop_blocks(&current_state).expect("own loop blocks");
        assert!(later[block_with(&build_result, "buffer_store_dword")]);
        assert!(
            !later[block_with(&build_result, "v_add_nc_u32")]
                && inside[block_with(&build_result, "v_add_nc_u32")]
        );
        assert!(!later[0]);
    }

    #[test]
    fn nested_loops_sharing_an_exit_test_both_fold_their_guards() {
        let mut lane_loop_result = lane_loop();
        let (nested, latch, output, test) = (
            lane_loop_result.header,
            lane_loop_result.latch,
            lane_loop_result.out,
            lane_loop_result.test,
        );
        let location = lane_loop_result.rpo[nested] - 1;
        let outer = add_block(
            &mut lane_loop_result,
            structure::LaneExit::Jump(nested),
            location,
        );
        for index in
            (0..outer).filter(|&index| index != latch && lane_loop_result.rpo[index] != usize::MAX)
        {
            retarget(&mut lane_loop_result.st.exits[index], nested, outer);
        }
        let structure::LaneExit::Branch {
            taken: claimed,
            not_taken,
            ..
        } = lane_loop_result.st.exits[test]
        else {
            panic!("test exit")
        };
        let inside = if claimed == output {
            not_taken
        } else {
            claimed
        };
        let location = lane_loop_result.rpo[latch] + 1;
        let outer_latch = add_block(
            &mut lane_loop_result,
            structure::LaneExit::Jump(outer),
            location,
        );
        let location = lane_loop_result.rpo[inside] - 1;
        let side = add_block(
            &mut lane_loop_result,
            structure::LaneExit::Branch {
                when: structure::Bool::TRUE,
                taken: inside,
                not_taken: outer_latch,
            },
            location,
        );
        retarget(&mut lane_loop_result.st.exits[test], inside, side);
        let location = lane_loop_result.rpo[output];
        let [first, second] = [location + 1, location + 3]
            .map(|rpo| add_block(&mut lane_loop_result, structure::LaneExit::End, rpo));
        lane_loop_result.st.exits[output] = structure::LaneExit::Branch {
            when: structure::Bool::TRUE,
            taken: first,
            not_taken: second,
        };
        let folds = lower::guard_exits(
            &lane_loop_result.st,
            &lane_loop_result.rpo,
            &[nested, outer],
        );
        assert_eq!(folds.len(), 1, "{folds:?}");
        assert_eq!(
            folds.get(&test),
            Some(&vec![(nested, output), (outer, output)]),
            "{folds:?}"
        );
    }

    #[test]
    fn guard_exits_prefers_non_end_merge_exit_over_early_end_exit() {
        let (mut l, content) = loop_with_a_body_block(true);
        let output = l.out;
        let later = l.rpo[output] + 1;
        let finish = add_block(&mut l, structure::LaneExit::End, later);
        let location = l.rpo[output] - 1;
        let merge = add_block(
            &mut l,
            structure::LaneExit::Branch {
                when: structure::Bool::TRUE,
                taken: output,
                not_taken: finish,
            },
            location,
        );
        retarget(&mut l.st.exits[content], output, merge);
        let folds = lower::guard_exits(&l.st, &l.rpo, &[l.header]);
        assert_eq!(folds.len(), 1, "{folds:?}");
        assert_eq!(
            folds.get(&content),
            Some(&vec![(l.header, merge)]),
            "{folds:?}"
        );
    }

    #[test]
    fn pixel_shader_jump_latched_loop_folds_without_discard_abort() {
        let mut native = program(&jump_latched_loop());
        native.stage = HwStage::Ps;
        native.io = StageIo::Ps {
            inputs: Vec::new(),
            input_addr: 0,
            db_shader_control: 0,
            cb_shader_mask: 0,
            patches: Vec::new(),
        };
        let build_result = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let current_state = structure::structure(&build_result).expect("structure");
        let res = resource::track(
            &build_result,
            &native.layout,
            native.stage,
            Some(&current_state),
        )
        .expect("resource::track");
        let io = io::raise(&build_result, &native).expect("IO");
        let (shader, operations) = shader::recording(|| {
            super::super::emit(&EMPTY, &native, &build_result, &current_state, &io, &res)
        });
        shader.expect("emit");
        assert_eq!(
            operations
                .iter()
                .filter(|operation| *operation == "discard")
                .count(),
            1,
            "{operations:?}"
        );
    }
}
