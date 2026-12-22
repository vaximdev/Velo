// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// c2d3fdeffa839418 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane), the sun shadows (rtdirectionalshadows), the
// non-tiled form of the TemporalHQ_OneOver2RPP_Tiled entry (ffd9): its walks with their own
// registers and offsets, but the near structure view at table +0x40 (the tiled forms read +0x60)
// and fewer sections. Two sections, each of two triples, with the two structure views loaded
// together at the start of each (the far view at table +0x20 and the near view at table +0x40:
// 0x1978/0x1980, 0xd1fc/0xd204). A triple is a near walk of the near view; on the lanes it
// committed on whose hit is not a front face nearer than 0.4 with record bit 13 set, a
// continuation of the same view from just past the hit; and on the lanes still without a hit, a
// far walk of the view at table +0x20 whose cull and opacity cull come per lane from a register.
// Each walk runs a candidate body for a non-opaque candidate (the alpha test: a texel of the
// material's mask at the hit against a record's threshold) and ends at the first commit, opaque or
// by the body. Each walk counts its passes from 0 and leaves at the cap 0xffff; the code after X
// takes a count past 0xfffe as shadowed. The body's material index goes through v_readfirstlane
// and scalar loads (the instance's node pointer and node offset in scalars: `Body::scalars`), so
// each body runs once per candidate instance (`Range::waterfall`). After the near walk the code
// reads the committed instance's contribution and the triangle's geometry; after the far walk the
// same and the primitive, through registers the three walks of a triple all write (each under its
// own lanes), so those loads take the pointers of whichever walk committed. The three walks of a
// triple form a group (`Site::group`). Nothing after sites 4, 5, 10 and 11 reads the hit kind,
// which they do not list. The far walks' flags register is 0x204 (ACCEPT_FIRST |
// SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane before the walks
// (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which the walk reads as
// D3D's cull (bits 4-5) and CULL_NON_OPAQUE.
Entry {
    hash: 0xc2d3_fdef_fa83_9418,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x40 (loaded at 0x1980); the root pointer loaded at
        // 0x1d4c from header +48. Entered at 0x1e18, the loop head; leaves to 0x2cf8. Top-level
        // node test at 0x1e70, bottom-level at 0x25b4: t max v43, origin v33 v35 v36, direction
        // v28 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v44 <= t (0x2818) and t < t max. The body runs from 0x2898 to the compare at
        // 0x2adc (v67 all ones commits); it reads the candidate's t v64 and triangle pointer
        // v47 (the instance pointer is s65, a scalar). v39 counts passes from 0 (cap compare at
        // 0x2c1c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1e18,
            exit: 0x2cf8,
            test: 0x1e70,
            bottom: Some(0x25b4),
            ray: [43, 33, 35, 36, 28, 29, 30],
            view: 0x1980,
            roots: &[0x1d4c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 44, test: 0x2818 },
            outputs: &[
                (40, Meaning::Hit),
                (41, Meaning::Instance),
                (43, Meaning::CommittedTOrEntry),
                (27, Meaning::HitKind),
                (25, Meaning::BaryI),
                (24, Meaning::BaryJ),
                (39, Meaning::Zero),
            ],
            loads: &[
                (0x2d54, Field::Contribution),
                (0x2d78, Field::Base),
                (0x2dac, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2898,
                j: 0x2adc,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (47, Meaning::Hit)],
                loads: &[
                    (0x28c8, Field::Contribution),
                    (0x2904, Field::Base),
                    (0x2934, Field::Geometry),
                    (0x29f8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (65, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1980, as site 0); the root pointer loaded at 0x2e60.
        // Entered at 0x2ee8, the loop head; leaves to 0x3db0. Top-level node test at 0x2f40,
        // bottom-level at 0x3684: t max v45, origin v46 v43 v26, direction v28 v29 v30. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v44 <= t (0x38e8) and t < t max. The body runs from 0x3968 to the compare at 0x3b9c
        // (v71 all ones commits); it reads the candidate's t v68 and triangle pointer v52 (the
        // instance pointer is s68, a scalar). v39 counts passes from 0 (cap compare at 0x3cdc).
        Site {
            entry: 0x2ee8,
            exit: 0x3db0,
            test: 0x2f40,
            bottom: Some(0x3684),
            ray: [45, 46, 43, 26, 28, 29, 30],
            view: 0x1980,
            roots: &[0x2e60],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 44, test: 0x38e8 },
            outputs: &[
                (40, Meaning::Hit),
                (41, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (27, Meaning::HitKind),
                (25, Meaning::BaryI),
                (24, Meaning::BaryJ),
                (39, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3968,
                j: 0x3b9c,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (52, Meaning::Hit)],
                loads: &[
                    (0x398c, Field::Contribution),
                    (0x39c4, Field::Base),
                    (0x39f4, Field::Geometry),
                    (0x3ab8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (68, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v40 == 0): view at table +0x20 (loaded
        // at 0x1978); the root pointer loaded at 0x3e24. Entered at 0x3ea0, the loop head;
        // leaves to 0x4de0. Top-level node test at 0x3ef8, bottom-level at 0x4654: t max v43,
        // origin v33 v35 v36, direction v28 v29 v30. Mask: +48 against 0xa0000000. Flags per
        // lane: v44 = 0x204 | v32 (0x3e04), the walk's cull from its bits 4-5 and the opacity
        // cull from v32's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v38 <= t (0x491c) and t < t max. The body runs from 0x4988 to the compare
        // at 0x4bcc (v69 all ones commits); it reads the candidate's t v64 and triangle pointer
        // v51 (the instance pointer is s66, a scalar). v39 counts passes from 0 (cap compare at
        // 0x4d0c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3ea0,
            exit: 0x4de0,
            test: 0x3ef8,
            bottom: Some(0x4654),
            ray: [43, 33, 35, 36, 28, 29, 30],
            view: 0x1978,
            roots: &[0x3e24],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(44),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 38, test: 0x491c },
            outputs: &[
                (40, Meaning::Hit),
                (41, Meaning::Instance),
                (43, Meaning::CommittedTOrEntry),
                (27, Meaning::HitKind),
                (25, Meaning::BaryI),
                (24, Meaning::BaryJ),
                (39, Meaning::Zero),
            ],
            loads: &[
                (0x4e74, Field::Contribution),
                (0x4ea0, Field::Base),
                (0x4ed0, Field::Geometry),
                (0x4f04, Field::Base),
                (0x4f4c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4988,
                j: 0x4bcc,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x49b8, Field::Contribution),
                    (0x49f4, Field::Base),
                    (0x4a24, Field::Geometry),
                    (0x4ae8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (66, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x40 (loaded at 0x1980); the root pointer loaded at
        // 0x6fa8 from header +48. Entered at 0x7068, the loop head; leaves to 0x7f38. Top-level
        // node test at 0x70c0, bottom-level at 0x77f8: t max v49, origin v40 v41 v42, direction
        // v34 v37 v38. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v50 <= t (0x7a60) and t < t max. The body runs from 0x7ae4 to the compare at
        // 0x7d24 (v74 all ones commits); it reads the candidate's t v71 and triangle pointer
        // v54 (the instance pointer is s56, a scalar). v43 counts passes from 0 (cap compare at
        // 0x7e64). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x7068,
            exit: 0x7f38,
            test: 0x70c0,
            bottom: Some(0x77f8),
            ray: [49, 40, 41, 42, 34, 37, 38],
            view: 0x1980,
            roots: &[0x6fa8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0x7a60 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (27, Meaning::HitKind),
                (25, Meaning::BaryI),
                (24, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x7f94, Field::Contribution),
                (0x7fb8, Field::Base),
                (0x7fec, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x7ae4,
                j: 0x7d24,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(71, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x7b18, Field::Contribution),
                    (0x7b4c, Field::Base),
                    (0x7b7c, Field::Geometry),
                    (0x7c40, Field::InstanceId),
                ],
                scalars: &[(14, Meaning::Offset), (22, Meaning::Offset), (23, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1980, as site 3); the root pointer loaded at 0x8098.
        // Entered at 0x8118, the loop head; leaves to 0x8fa8. Top-level node test at 0x8178,
        // bottom-level at 0x88a8: t max v27, origin v52 v51 v49, direction v34 v37 v38. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v50 <= t (0x8b10) and t < t max. The body runs from 0x8b70 to the compare at 0x8da4
        // (v72 all ones commits); it reads the candidate's t v70 and triangle pointer v55 (the
        // instance pointer is s62, a scalar). v43 counts passes from 0 (cap compare at 0x8ed4).
        // Nothing after X reads the hit kind.
        Site {
            entry: 0x8118,
            exit: 0x8fa8,
            test: 0x8178,
            bottom: Some(0x88a8),
            ray: [27, 52, 51, 49, 34, 37, 38],
            view: 0x1980,
            roots: &[0x8098],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0x8b10 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (27, Meaning::CommittedTOrEntry),
                (25, Meaning::BaryI),
                (24, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x8b70,
                j: 0x8da4,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (55, Meaning::Hit)],
                loads: &[
                    (0x8b94, Field::Contribution),
                    (0x8bcc, Field::Base),
                    (0x8bfc, Field::Geometry),
                    (0x8cc0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v46 == 0): view at table +0x20 (loaded
        // at 0x1978); the root pointer loaded at 0x9020. Entered at 0x9090, the loop head;
        // leaves to 0x9f90. Top-level node test at 0x90e8, bottom-level at 0x9838: t max v49,
        // origin v40 v41 v42, direction v34 v37 v38. Mask: +48 against 0xa0000000. Flags per
        // lane: v27 = 0x204 | v39 (0x9004), the walk's cull from its bits 4-5 and the opacity
        // cull from v39's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v45 <= t (0x9b04) and t < t max. The body runs from 0x9b48 to the compare
        // at 0x9d8c (v74 all ones commits); it reads the candidate's t v70 and triangle pointer
        // v57 (the instance pointer is s47, a scalar). v43 counts passes from 0 (cap compare at
        // 0x9ebc). Nothing after X reads the hit kind. After X: the committed instance's +52
        // and +60 and the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x9090,
            exit: 0x9f90,
            test: 0x90e8,
            bottom: Some(0x9838),
            ray: [49, 40, 41, 42, 34, 37, 38],
            view: 0x1978,
            roots: &[0x9020],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(27),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x9b04 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (25, Meaning::BaryI),
                (24, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xa020, Field::Contribution),
                (0xa050, Field::Base),
                (0xa080, Field::Geometry),
                (0xa0b4, Field::Base),
                (0xa0fc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x9b48,
                j: 0x9d8c,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (57, Meaning::Hit)],
                loads: &[
                    (0x9b7c, Field::Contribution),
                    (0x9bb4, Field::Base),
                    (0x9be4, Field::Geometry),
                    (0x9ca8, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Triple 2, near: view at table +0x40 (loaded at 0xd204); the root pointer loaded at
        // 0xd5d4 from header +48. Entered at 0xd698, the loop head; leaves to 0xe590. Top-level
        // node test at 0xd6f0, bottom-level at 0xde44: t max v33, origin v23 v25 v26, direction
        // v18 v19 v20. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v34 <= t (0xe0a8) and t < t max. The body runs from 0xe128 to the compare at
        // 0xe36c (v57 all ones commits); it reads the candidate's t v54 and triangle pointer
        // v37 (the instance pointer is s62, a scalar). v29 counts passes from 0 (cap compare at
        // 0xe4ac). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xd698,
            exit: 0xe590,
            test: 0xd6f0,
            bottom: Some(0xde44),
            ray: [33, 23, 25, 26, 18, 19, 20],
            view: 0xd204,
            roots: &[0xd5d4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 34, test: 0xe0a8 },
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (8, Meaning::BaryJ),
                (29, Meaning::Zero),
            ],
            loads: &[
                (0xe5ec, Field::Contribution),
                (0xe610, Field::Base),
                (0xe644, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xe128,
                j: 0xe36c,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (37, Meaning::Hit)],
                loads: &[
                    (0xe158, Field::Contribution),
                    (0xe194, Field::Base),
                    (0xe1c4, Field::Geometry),
                    (0xe288, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Triple 2, continuation (the lanes site 6 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0xd204, as site 6); the root pointer loaded at 0xe6f0.
        // Entered at 0xe780, the loop head; leaves to 0xf648. Top-level node test at 0xe7d8,
        // bottom-level at 0xef1c: t max v37, origin v35 v33 v16, direction v18 v19 v20. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v34 <= t (0xf180) and t < t max. The body runs from 0xf200 to the compare at 0xf434
        // (v61 all ones commits); it reads the candidate's t v58 and triangle pointer v42 (the
        // instance pointer is s62, a scalar). v29 counts passes from 0 (cap compare at 0xf574).
        Site {
            entry: 0xe780,
            exit: 0xf648,
            test: 0xe7d8,
            bottom: Some(0xef1c),
            ray: [37, 35, 33, 16, 18, 19, 20],
            view: 0xd204,
            roots: &[0xe6f0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 34, test: 0xf180 },
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (8, Meaning::BaryJ),
                (29, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xf200,
                j: 0xf434,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0xf224, Field::Contribution),
                    (0xf25c, Field::Base),
                    (0xf28c, Field::Geometry),
                    (0xf350, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Triple 2, far (lanes the near sites left with v30 == 0): view at table +0x20 (loaded
        // at 0xd1fc); the root pointer loaded at 0xf6bc. Entered at 0xf738, the loop head;
        // leaves to 0x10688. Top-level node test at 0xf790, bottom-level at 0xfefc: t max v33,
        // origin v23 v25 v26, direction v18 v19 v20. Mask: +48 against 0xa0000000. Flags per
        // lane: v34 = 0x204 | v22 (0xf69c), the walk's cull from its bits 4-5 and the opacity
        // cull from v22's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v28 <= t (0x101c4) and t < t max. The body runs from 0x10230 to the
        // compare at 0x10474 (v59 all ones commits); it reads the candidate's t v54 and
        // triangle pointer v41 (the instance pointer is s60, a scalar). v29 counts passes from
        // 0 (cap compare at 0x105b4). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xf738,
            exit: 0x10688,
            test: 0xf790,
            bottom: Some(0xfefc),
            ray: [33, 23, 25, 26, 18, 19, 20],
            view: 0xd1fc,
            roots: &[0xf6bc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(34),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 28, test: 0x101c4 },
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (8, Meaning::BaryJ),
                (29, Meaning::Zero),
            ],
            loads: &[
                (0x1071c, Field::Contribution),
                (0x10748, Field::Base),
                (0x10778, Field::Geometry),
                (0x107ac, Field::Base),
                (0x107f4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x10230,
                j: 0x10474,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x10260, Field::Contribution),
                    (0x1029c, Field::Base),
                    (0x102cc, Field::Geometry),
                    (0x10390, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Triple 3, near: view at table +0x40 (loaded at 0xd204); the root pointer loaded at
        // 0x1285c from header +48. Entered at 0x12918, the loop head; leaves to 0x137d0.
        // Top-level node test at 0x12970, bottom-level at 0x13088: t max v39, origin v30 v31
        // v32, direction v24 v27 v28. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v40 <= t (0x132f8) and t < t max. The body runs from
        // 0x1337c to the compare at 0x135bc (v64 all ones commits); it reads the candidate's t
        // v61 and triangle pointer v44 (the instance pointer is s46, a scalar). v33 counts
        // passes from 0 (cap compare at 0x136fc). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x12918,
            exit: 0x137d0,
            test: 0x12970,
            bottom: Some(0x13088),
            ray: [39, 30, 31, 32, 24, 27, 28],
            view: 0xd204,
            roots: &[0x1285c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 40, test: 0x132f8 },
            outputs: &[
                (36, Meaning::Hit),
                (37, Meaning::Instance),
                (39, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (8, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0x1382c, Field::Contribution),
                (0x13850, Field::Base),
                (0x13884, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x1337c,
                j: 0x135bc,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (44, Meaning::Hit)],
                loads: &[
                    (0x133b0, Field::Contribution),
                    (0x133e4, Field::Base),
                    (0x13414, Field::Geometry),
                    (0x134d8, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Triple 3, continuation (the lanes site 9 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0xd204, as site 9); the root pointer loaded at 0x13930.
        // Entered at 0x139c0, the loop head; leaves to 0x14850. Top-level node test at 0x13a18,
        // bottom-level at 0x14150: t max v17, origin v42 v41 v39, direction v24 v27 v28. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v40 <= t (0x143b8) and t < t max. The body runs from 0x14418 to the compare at
        // 0x1464c (v66 all ones commits); it reads the candidate's t v64 and triangle pointer
        // v48 (the instance pointer is s50, a scalar). v33 counts passes from 0 (cap compare at
        // 0x1477c). Nothing after X reads the hit kind.
        Site {
            entry: 0x139c0,
            exit: 0x14850,
            test: 0x13a18,
            bottom: Some(0x14150),
            ray: [17, 42, 41, 39, 24, 27, 28],
            view: 0xd204,
            roots: &[0x13930],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 40, test: 0x143b8 },
            outputs: &[
                (36, Meaning::Hit),
                (37, Meaning::Instance),
                (17, Meaning::CommittedTOrEntry),
                (15, Meaning::BaryI),
                (8, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x14418,
                j: 0x1464c,
                decision: 66,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (48, Meaning::Hit)],
                loads: &[
                    (0x1443c, Field::Contribution),
                    (0x14474, Field::Base),
                    (0x144a4, Field::Geometry),
                    (0x14568, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Triple 3, far (lanes the near sites left with v36 == 0): view at table +0x20 (loaded
        // at 0xd1fc); the root pointer loaded at 0x148c8. Entered at 0x14938, the loop head;
        // leaves to 0x15848. Top-level node test at 0x14990, bottom-level at 0x150f0: t max
        // v39, origin v30 v31 v32, direction v24 v27 v28. Mask: +48 against 0xa0000000. Flags
        // per lane: v17 = 0x204 | v29 (0x148ac), the walk's cull from its bits 4-5 and the
        // opacity cull from v29's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v35 <= t (0x153bc) and t < t max. The body runs from 0x15400 to
        // the compare at 0x15644 (v64 all ones commits); it reads the candidate's t v60 and
        // triangle pointer v47 (the instance pointer is s46, a scalar). v33 counts passes from
        // 0 (cap compare at 0x15774). Nothing after X reads the hit kind. After X: the
        // committed instance's +52 and +60 and the triangle's +48, then +60 again and +52 or
        // +56 by the pointer's kind.
        Site {
            entry: 0x14938,
            exit: 0x15848,
            test: 0x14990,
            bottom: Some(0x150f0),
            ray: [39, 30, 31, 32, 24, 27, 28],
            view: 0xd1fc,
            roots: &[0x148c8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(17),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 35, test: 0x153bc },
            outputs: &[
                (36, Meaning::Hit),
                (37, Meaning::Instance),
                (39, Meaning::CommittedTOrEntry),
                (15, Meaning::BaryI),
                (8, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0x158d8, Field::Contribution),
                (0x15908, Field::Base),
                (0x15938, Field::Geometry),
                (0x1596c, Field::Base),
                (0x159b4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x15400,
                j: 0x15644,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(60, Meaning::T), (47, Meaning::Hit)],
                loads: &[
                    (0x15434, Field::Contribution),
                    (0x1546c, Field::Base),
                    (0x1549c, Field::Geometry),
                    (0x15560, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
    ],
}
