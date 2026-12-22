// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 1250dc0656b3c091 (wave32, 32-bit node tests: the top level walked by the whole
// wave together, the bottom level per lane), the sun shadows (rtdirectionalshadows). The code of
// the OneOver2RPP_Tiled entry's template with its own registers and offsets. Three sections
// (structure views loaded at 0x1a58/0x1a60, 0x146a8/0x146b0, 0x271f4/0x271fc), each of four
// triples of one walk: a near walk of the view at table +0x60; on the lanes it committed on whose
// hit is not a front face nearer than 0.4 with record bit 13 set, a continuation of the same view
// from just past the hit; and on the lanes still without a hit, a far walk of the view at table
// +0x20 whose cull and opacity cull come per lane from a register. Each walk runs a candidate body
// for a non-opaque candidate (the alpha test: a texel of the material's mask at the hit against a
// record's threshold) and ends at the first commit, opaque or by the body. After the near walk the
// code reads the committed instance's contribution and the triangle's geometry; after the far walk
// the same and the primitive, through registers the three walks of a triple all write (each under
// its own lanes), so those loads take the pointers of whichever walk committed. Each walk counts
// its passes from 0 and leaves at the cap 0xffff; the code after X takes a count past 0xfffe as
// shadowed. The body's material index goes through v_readfirstlane and scalar loads (the
// instance's node pointer and node offset in scalars: `Body::scalars`), so each body runs once per
// candidate instance (`Range::waterfall`). The three walks of a triple form a group
// (`Site::group`). The far walks' flags register is 0x204 (ACCEPT_FIRST |
// SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane before the walks
// (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which the walk reads as
// D3D's cull (bits 4-5) and CULL_NON_OPAQUE.
Entry {
    hash: 0x1250_dc06_56b3_c091,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x60 (loaded at 0x1a60); the root pointer loaded at
        // 0x1df4 from header +48. Entered at 0x1eb8, the loop head; leaves to 0x2d98. Top-level
        // node test at 0x1f10, bottom-level at 0x2650: t max v47, origin v38 v39 v40, direction
        // v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v48 <= t (0x28b8) and t < t max. The body runs from 0x2938 to the compare at
        // 0x2b7c (v71 all ones commits); it reads the candidate's t v68 and triangle pointer
        // v51 (the instance pointer is s51, a scalar). v43 counts passes from 0 (cap compare at
        // 0x2cbc). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1eb8,
            exit: 0x2d98,
            test: 0x1f10,
            bottom: Some(0x2650),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x1a60,
            roots: &[0x1df4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x28b8 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x2df4, Field::Contribution),
                (0x2e18, Field::Base),
                (0x2e4c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2938,
                j: 0x2b7c,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x2968, Field::Contribution),
                    (0x29a4, Field::Base),
                    (0x29d4, Field::Geometry),
                    (0x2a98, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit; v44
        // and v45 are set to 0 before E): view at table +0x60 (loaded at 0x1a60, as site 0);
        // the root pointer loaded at 0x2f00. Entered at 0x2f88, the loop head; leaves to
        // 0x3e58. Top-level node test at 0x2fe0, bottom-level at 0x3728: t max v49, origin v50
        // v47 v28, direction v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v48 <= t (0x3990) and t < t max. The body runs from
        // 0x3a10 to the compare at 0x3c44 (v74 all ones commits); it reads the candidate's t
        // v71 and triangle pointer v56 (the instance pointer is s60, a scalar). v43 counts
        // passes from 0 (cap compare at 0x3d84).
        Site {
            entry: 0x2f88,
            exit: 0x3e58,
            test: 0x2fe0,
            bottom: Some(0x3728),
            ray: [49, 50, 47, 28, 31, 35, 36],
            view: 0x1a60,
            roots: &[0x2f00],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x3990 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3a10,
                j: 0x3c44,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(71, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x3a34, Field::Contribution),
                    (0x3a6c, Field::Base),
                    (0x3a9c, Field::Geometry),
                    (0x3b60, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v44 == 0): view at table +0x20 (loaded
        // at 0x1a58); the root pointer loaded at 0x3ecc. Entered at 0x3f48, the loop head;
        // leaves to 0x4e88. Top-level node test at 0x3fa0, bottom-level at 0x46f8: t max v47,
        // origin v38 v39 v40, direction v31 v35 v36. Mask: +48 against 0xa0000000. Flags per
        // lane: v48 = 0x204 | v37 (0x3eac), the walk's cull from its bits 4-5 and the opacity
        // cull from v37's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v42 <= t (0x49c4) and t < t max. The body runs from 0x4a30 to the compare
        // at 0x4c74 (v73 all ones commits); it reads the candidate's t v68 and triangle pointer
        // v55 (the instance pointer is s54, a scalar). v43 counts passes from 0 (cap compare at
        // 0x4db4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3f48,
            exit: 0x4e88,
            test: 0x3fa0,
            bottom: Some(0x46f8),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x1a58,
            roots: &[0x3ecc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x49c4 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x4f1c, Field::Contribution),
                (0x4f48, Field::Base),
                (0x4f78, Field::Geometry),
                (0x4fac, Field::Base),
                (0x4ff4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4a30,
                j: 0x4c74,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[
                    (0x4a60, Field::Contribution),
                    (0x4a9c, Field::Base),
                    (0x4acc, Field::Geometry),
                    (0x4b90, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x60 (loaded at 0x1a60); the root pointer loaded at
        // 0x5c34 from header +48. Entered at 0x5cf8, the loop head; leaves to 0x6bf0. Top-level
        // node test at 0x5d50, bottom-level at 0x64a4: t max v47, origin v38 v39 v40, direction
        // v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v48 <= t (0x6708) and t < t max. The body runs from 0x6788 to the compare at
        // 0x69cc (v71 all ones commits); it reads the candidate's t v68 and triangle pointer
        // v51 (the instance pointer is s50, a scalar). v43 counts passes from 0 (cap compare at
        // 0x6b0c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x5cf8,
            exit: 0x6bf0,
            test: 0x5d50,
            bottom: Some(0x64a4),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x1a60,
            roots: &[0x5c34],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x6708 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x6c4c, Field::Contribution),
                (0x6c70, Field::Base),
                (0x6ca4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x6788,
                j: 0x69cc,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x67b8, Field::Contribution),
                    (0x67f4, Field::Base),
                    (0x6824, Field::Geometry),
                    (0x68e8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit; v44
        // and v45 are set to 0 before E): view at table +0x60 (loaded at 0x1a60, as site 3);
        // the root pointer loaded at 0x6d58. Entered at 0x6de0, the loop head; leaves to
        // 0x7cb0. Top-level node test at 0x6e38, bottom-level at 0x7584: t max v49, origin v50
        // v47 v28, direction v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v48 <= t (0x77e8) and t < t max. The body runs from
        // 0x7868 to the compare at 0x7a9c (v74 all ones commits); it reads the candidate's t
        // v71 and triangle pointer v56 (the instance pointer is s55, a scalar). v43 counts
        // passes from 0 (cap compare at 0x7bdc).
        Site {
            entry: 0x6de0,
            exit: 0x7cb0,
            test: 0x6e38,
            bottom: Some(0x7584),
            ray: [49, 50, 47, 28, 31, 35, 36],
            view: 0x1a60,
            roots: &[0x6d58],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x77e8 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x7868,
                j: 0x7a9c,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(71, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x788c, Field::Contribution),
                    (0x78c4, Field::Base),
                    (0x78f4, Field::Geometry),
                    (0x79b8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v44 == 0): view at table +0x20 (loaded
        // at 0x1a58); the root pointer loaded at 0x7d24. Entered at 0x7da0, the loop head;
        // leaves to 0x8cf0. Top-level node test at 0x7df8, bottom-level at 0x8564: t max v47,
        // origin v38 v39 v40, direction v31 v35 v36. Mask: +48 against 0xa0000000. Flags per
        // lane: v48 = 0x204 | v37 (0x7d04), the walk's cull from its bits 4-5 and the opacity
        // cull from v37's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v42 <= t (0x882c) and t < t max. The body runs from 0x8898 to the compare
        // at 0x8adc (v73 all ones commits); it reads the candidate's t v68 and triangle pointer
        // v55 (the instance pointer is s51, a scalar). v43 counts passes from 0 (cap compare at
        // 0x8c1c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x7da0,
            exit: 0x8cf0,
            test: 0x7df8,
            bottom: Some(0x8564),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x1a58,
            roots: &[0x7d24],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x882c },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x8d84, Field::Contribution),
                (0x8db0, Field::Base),
                (0x8de0, Field::Geometry),
                (0x8e14, Field::Base),
                (0x8e5c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x8898,
                j: 0x8adc,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[
                    (0x88c8, Field::Contribution),
                    (0x8904, Field::Base),
                    (0x8934, Field::Geometry),
                    (0x89f8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Triple 2, near: view at table +0x60 (loaded at 0x1a60); the root pointer loaded at
        // 0xb00c from header +48. Entered at 0xb0d0, the loop head; leaves to 0xbfa0. Top-level
        // node test at 0xb128, bottom-level at 0xb864: t max v49, origin v40 v41 v42, direction
        // v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v50 <= t (0xbac8) and t < t max. The body runs from 0xbb50 to the compare at
        // 0xbd8c (v73 all ones commits); it reads the candidate's t v70 and triangle pointer
        // v53 (the instance pointer is s62, a scalar). v43 counts passes from 0 (cap compare at
        // 0xbecc). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xb0d0,
            exit: 0xbfa0,
            test: 0xb128,
            bottom: Some(0xb864),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x1a60,
            roots: &[0xb00c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0xbac8 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xbffc, Field::Contribution),
                (0xc020, Field::Base),
                (0xc054, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xbb50,
                j: 0xbd8c,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0xbb80, Field::Contribution),
                    (0xbbb4, Field::Base),
                    (0xbbe4, Field::Geometry),
                    (0xbca8, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (28, Meaning::Offset), (29, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Triple 2, continuation (the lanes site 6 committed on, from just past its hit; v46
        // and v47 are set to 0 before E): view at table +0x60 (loaded at 0x1a60, as site 6);
        // the root pointer loaded at 0xc108. Entered at 0xc190, the loop head; leaves to
        // 0xd020. Top-level node test at 0xc1e8, bottom-level at 0xc924: t max v52, origin v49
        // v30 v29, direction v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v50 <= t (0xcb88) and t < t max. The body runs from
        // 0xcbe8 to the compare at 0xce1c (v74 all ones commits); it reads the candidate's t
        // v72 and triangle pointer v57 (the instance pointer is s61, a scalar). v43 counts
        // passes from 0 (cap compare at 0xcf4c).
        Site {
            entry: 0xc190,
            exit: 0xd020,
            test: 0xc1e8,
            bottom: Some(0xc924),
            ray: [52, 49, 30, 29, 32, 33, 38],
            view: 0x1a60,
            roots: &[0xc108],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0xcb88 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xcbe8,
                j: 0xce1c,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (57, Meaning::Hit)],
                loads: &[
                    (0xcc0c, Field::Contribution),
                    (0xcc44, Field::Base),
                    (0xcc74, Field::Geometry),
                    (0xcd38, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (61, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Triple 2, far (lanes the near sites left with v46 == 0): view at table +0x20 (loaded
        // at 0x1a58); the root pointer loaded at 0xd09c. Entered at 0xd110, the loop head;
        // leaves to 0xe010. Top-level node test at 0xd168, bottom-level at 0xd8bc: t max v49,
        // origin v40 v41 v42, direction v32 v33 v38. Mask: +48 against 0xa0000000. Flags per
        // lane: v29 = 0x204 | v39 (0xd080), the walk's cull from its bits 4-5 and the opacity
        // cull from v39's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v45 <= t (0xdb84) and t < t max. The body runs from 0xdbc8 to the compare
        // at 0xde0c (v73 all ones commits); it reads the candidate's t v69 and triangle pointer
        // v56 (the instance pointer is s63, a scalar). v43 counts passes from 0 (cap compare at
        // 0xdf3c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xd110,
            exit: 0xe010,
            test: 0xd168,
            bottom: Some(0xd8bc),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x1a58,
            roots: &[0xd09c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(29),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0xdb84 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xe0a0, Field::Contribution),
                (0xe0d0, Field::Base),
                (0xe100, Field::Geometry),
                (0xe130, Field::Base),
                (0xe17c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xdbc8,
                j: 0xde0c,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0xdbfc, Field::Contribution),
                    (0xdc34, Field::Base),
                    (0xdc64, Field::Geometry),
                    (0xdd28, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Triple 3, near: view at table +0x60 (loaded at 0x1a60); the root pointer loaded at
        // 0xed28 from header +48. Entered at 0xede8, the loop head; leaves to 0xfca0. Top-level
        // node test at 0xee40, bottom-level at 0xf558: t max v49, origin v40 v41 v42, direction
        // v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v50 <= t (0xf7c8) and t < t max. The body runs from 0xf850 to the compare at
        // 0xfa8c (v73 all ones commits); it reads the candidate's t v70 and triangle pointer
        // v53 (the instance pointer is s62, a scalar). v43 counts passes from 0 (cap compare at
        // 0xfbcc). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xede8,
            exit: 0xfca0,
            test: 0xee40,
            bottom: Some(0xf558),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x1a60,
            roots: &[0xed28],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0xf7c8 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xfcfc, Field::Contribution),
                (0xfd20, Field::Base),
                (0xfd54, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xf850,
                j: 0xfa8c,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0xf880, Field::Contribution),
                    (0xf8b4, Field::Base),
                    (0xf8e4, Field::Geometry),
                    (0xf9a8, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Triple 3, continuation (the lanes site 9 committed on, from just past its hit; v46
        // and v47 are set to 0 before E): view at table +0x60 (loaded at 0x1a60, as site 9);
        // the root pointer loaded at 0xfe08. Entered at 0xfe90, the loop head; leaves to
        // 0x10d00. Top-level node test at 0xfee8, bottom-level at 0x105f8: t max v51, origin
        // v49 v30 v29, direction v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v50 <= t (0x10868) and t < t max. The body runs
        // from 0x108c8 to the compare at 0x10afc (v74 all ones commits); it reads the
        // candidate's t v72 and triangle pointer v57 (the instance pointer is s56, a scalar).
        // v43 counts passes from 0 (cap compare at 0x10c2c).
        Site {
            entry: 0xfe90,
            exit: 0x10d00,
            test: 0xfee8,
            bottom: Some(0x105f8),
            ray: [51, 49, 30, 29, 32, 33, 38],
            view: 0x1a60,
            roots: &[0xfe08],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0x10868 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (51, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x108c8,
                j: 0x10afc,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (57, Meaning::Hit)],
                loads: &[
                    (0x108ec, Field::Contribution),
                    (0x10924, Field::Base),
                    (0x10954, Field::Geometry),
                    (0x10a18, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Triple 3, far (lanes the near sites left with v46 == 0): view at table +0x20 (loaded
        // at 0x1a58); the root pointer loaded at 0x10d78. Entered at 0x10de8, the loop head;
        // leaves to 0x11cc8. Top-level node test at 0x10e40, bottom-level at 0x11560: t max
        // v49, origin v40 v41 v42, direction v32 v33 v38. Mask: +48 against 0xa0000000. Flags
        // per lane: v29 = 0x204 | v39 (0x10d5c), the walk's cull from its bits 4-5 and the
        // opacity cull from v39's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v45 <= t (0x11834) and t < t max. The body runs from 0x11878 to
        // the compare at 0x11abc (v73 all ones commits); it reads the candidate's t v69 and
        // triangle pointer v56 (the instance pointer is s52, a scalar). v43 counts passes from
        // 0 (cap compare at 0x11bec). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x10de8,
            exit: 0x11cc8,
            test: 0x10e40,
            bottom: Some(0x11560),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x1a58,
            roots: &[0x10d78],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(29),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x11834 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x11d58, Field::Contribution),
                (0x11d88, Field::Base),
                (0x11db8, Field::Geometry),
                (0x11de8, Field::Base),
                (0x11e34, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x11878,
                j: 0x11abc,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x118ac, Field::Contribution),
                    (0x118e4, Field::Base),
                    (0x11914, Field::Geometry),
                    (0x119d8, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
        // Triple 4, near: view at table +0x60 (loaded at 0x146b0); the root pointer loaded at
        // 0x14a44 from header +48. Entered at 0x14b08, the loop head; leaves to 0x159e8.
        // Top-level node test at 0x14b60, bottom-level at 0x152a0: t max v47, origin v38 v39
        // v40, direction v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v48 <= t (0x15508) and t < t max. The body runs from
        // 0x15588 to the compare at 0x157cc (v71 all ones commits); it reads the candidate's t
        // v68 and triangle pointer v51 (the instance pointer is s51, a scalar). v43 counts
        // passes from 0 (cap compare at 0x1590c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x14b08,
            exit: 0x159e8,
            test: 0x14b60,
            bottom: Some(0x152a0),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x146b0,
            roots: &[0x14a44],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x15508 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x15a44, Field::Contribution),
                (0x15a68, Field::Base),
                (0x15a9c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x15588,
                j: 0x157cc,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x155b8, Field::Contribution),
                    (0x155f4, Field::Base),
                    (0x15624, Field::Geometry),
                    (0x156e8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[13, 14],
        },
        // Triple 4, continuation (the lanes site 12 committed on, from just past its hit; v44
        // and v45 are set to 0 before E): view at table +0x60 (loaded at 0x146b0, as site 12);
        // the root pointer loaded at 0x15b50. Entered at 0x15bd8, the loop head; leaves to
        // 0x16aa0. Top-level node test at 0x15c30, bottom-level at 0x16370: t max v49, origin
        // v50 v47 v28, direction v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v48 <= t (0x165d8) and t < t max. The body runs
        // from 0x16658 to the compare at 0x1688c (v75 all ones commits); it reads the
        // candidate's t v72 and triangle pointer v56 (the instance pointer is s60, a scalar).
        // v43 counts passes from 0 (cap compare at 0x169cc).
        Site {
            entry: 0x15bd8,
            exit: 0x16aa0,
            test: 0x15c30,
            bottom: Some(0x16370),
            ray: [49, 50, 47, 28, 31, 35, 36],
            view: 0x146b0,
            roots: &[0x15b50],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x165d8 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x16658,
                j: 0x1688c,
                decision: 75,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x1667c, Field::Contribution),
                    (0x166b4, Field::Base),
                    (0x166e4, Field::Geometry),
                    (0x167a8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[12, 14],
        },
        // Triple 4, far (lanes the near sites left with v44 == 0): view at table +0x20 (loaded
        // at 0x146a8); the root pointer loaded at 0x16b14. Entered at 0x16b90, the loop head;
        // leaves to 0x17ad0. Top-level node test at 0x16be8, bottom-level at 0x17340: t max
        // v47, origin v38 v39 v40, direction v31 v35 v36. Mask: +48 against 0xa0000000. Flags
        // per lane: v48 = 0x204 | v37 (0x16af4), the walk's cull from its bits 4-5 and the
        // opacity cull from v37's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v42 <= t (0x1760c) and t < t max. The body runs from 0x17678 to
        // the compare at 0x178bc (v73 all ones commits); it reads the candidate's t v68 and
        // triangle pointer v55 (the instance pointer is s54, a scalar). v43 counts passes from
        // 0 (cap compare at 0x179fc). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x16b90,
            exit: 0x17ad0,
            test: 0x16be8,
            bottom: Some(0x17340),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x146a8,
            roots: &[0x16b14],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x1760c },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x17b64, Field::Contribution),
                (0x17b90, Field::Base),
                (0x17bc0, Field::Geometry),
                (0x17bf4, Field::Base),
                (0x17c3c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x17678,
                j: 0x178bc,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[
                    (0x176a8, Field::Contribution),
                    (0x176e4, Field::Base),
                    (0x17714, Field::Geometry),
                    (0x177d8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[12, 13],
        },
        // Triple 5, near: view at table +0x60 (loaded at 0x146b0); the root pointer loaded at
        // 0x1887c from header +48. Entered at 0x18940, the loop head; leaves to 0x19820.
        // Top-level node test at 0x18998, bottom-level at 0x190dc: t max v47, origin v38 v39
        // v40, direction v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v48 <= t (0x19340) and t < t max. The body runs from
        // 0x193c0 to the compare at 0x19604 (v71 all ones commits); it reads the candidate's t
        // v68 and triangle pointer v51 (the instance pointer is s50, a scalar). v43 counts
        // passes from 0 (cap compare at 0x19744). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x18940,
            exit: 0x19820,
            test: 0x18998,
            bottom: Some(0x190dc),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x146b0,
            roots: &[0x1887c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x19340 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x1987c, Field::Contribution),
                (0x198a0, Field::Base),
                (0x198d4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x193c0,
                j: 0x19604,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x193f0, Field::Contribution),
                    (0x1942c, Field::Base),
                    (0x1945c, Field::Geometry),
                    (0x19520, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[16, 17],
        },
        // Triple 5, continuation (the lanes site 15 committed on, from just past its hit; v44
        // and v45 are set to 0 before E): view at table +0x60 (loaded at 0x146b0, as site 15);
        // the root pointer loaded at 0x19988. Entered at 0x19a10, the loop head; leaves to
        // 0x1a8d8. Top-level node test at 0x19a68, bottom-level at 0x1a1ac: t max v50, origin
        // v49 v47 v28, direction v31 v35 v36. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v48 <= t (0x1a410) and t < t max. The body runs
        // from 0x1a490 to the compare at 0x1a6c4 (v75 all ones commits); it reads the
        // candidate's t v72 and triangle pointer v56 (the instance pointer is s55, a scalar).
        // v43 counts passes from 0 (cap compare at 0x1a804).
        Site {
            entry: 0x19a10,
            exit: 0x1a8d8,
            test: 0x19a68,
            bottom: Some(0x1a1ac),
            ray: [50, 49, 47, 28, 31, 35, 36],
            view: 0x146b0,
            roots: &[0x19988],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x1a410 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (50, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x1a490,
                j: 0x1a6c4,
                decision: 75,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x1a4b4, Field::Contribution),
                    (0x1a4ec, Field::Base),
                    (0x1a51c, Field::Geometry),
                    (0x1a5e0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[15, 17],
        },
        // Triple 5, far (lanes the near sites left with v44 == 0): view at table +0x20 (loaded
        // at 0x146a8); the root pointer loaded at 0x1a94c. Entered at 0x1a9c8, the loop head;
        // leaves to 0x1b908. Top-level node test at 0x1aa20, bottom-level at 0x1b17c: t max
        // v47, origin v38 v39 v40, direction v31 v35 v36. Mask: +48 against 0xa0000000. Flags
        // per lane: v48 = 0x204 | v37 (0x1a92c), the walk's cull from its bits 4-5 and the
        // opacity cull from v37's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v42 <= t (0x1b444) and t < t max. The body runs from 0x1b4b0 to
        // the compare at 0x1b6f4 (v73 all ones commits); it reads the candidate's t v68 and
        // triangle pointer v55 (the instance pointer is s51, a scalar). v43 counts passes from
        // 0 (cap compare at 0x1b834). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1a9c8,
            exit: 0x1b908,
            test: 0x1aa20,
            bottom: Some(0x1b17c),
            ray: [47, 38, 39, 40, 31, 35, 36],
            view: 0x146a8,
            roots: &[0x1a94c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x1b444 },
            outputs: &[
                (44, Meaning::Hit),
                (45, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x1b99c, Field::Contribution),
                (0x1b9c8, Field::Base),
                (0x1b9f8, Field::Geometry),
                (0x1ba2c, Field::Base),
                (0x1ba74, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1b4b0,
                j: 0x1b6f4,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[
                    (0x1b4e0, Field::Contribution),
                    (0x1b51c, Field::Base),
                    (0x1b54c, Field::Geometry),
                    (0x1b610, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[15, 16],
        },
        // Triple 6, near: view at table +0x60 (loaded at 0x146b0); the root pointer loaded at
        // 0x1dc14 from header +48. Entered at 0x1dcd8, the loop head; leaves to 0x1eba8.
        // Top-level node test at 0x1dd30, bottom-level at 0x1e46c: t max v49, origin v40 v41
        // v42, direction v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v50 <= t (0x1e6d0) and t < t max. The body runs from
        // 0x1e758 to the compare at 0x1e994 (v73 all ones commits); it reads the candidate's t
        // v70 and triangle pointer v53 (the instance pointer is s57, a scalar). v43 counts
        // passes from 0 (cap compare at 0x1ead4). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x1dcd8,
            exit: 0x1eba8,
            test: 0x1dd30,
            bottom: Some(0x1e46c),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x146b0,
            roots: &[0x1dc14],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0x1e6d0 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x1ec04, Field::Contribution),
                (0x1ec28, Field::Base),
                (0x1ec5c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x1e758,
                j: 0x1e994,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x1e788, Field::Contribution),
                    (0x1e7bc, Field::Base),
                    (0x1e7ec, Field::Geometry),
                    (0x1e8b0, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (28, Meaning::Offset), (29, Meaning::Offset), (57, Meaning::Instance)],
            }),
            group: &[19, 20],
        },
        // Triple 6, continuation (the lanes site 18 committed on, from just past its hit; v46
        // and v47 are set to 0 before E): view at table +0x60 (loaded at 0x146b0, as site 18);
        // the root pointer loaded at 0x1ed10. Entered at 0x1ed98, the loop head; leaves to
        // 0x1fc28. Top-level node test at 0x1edf0, bottom-level at 0x1f52c: t max v29, origin
        // v51 v49 v30, direction v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v50 <= t (0x1f790) and t < t max. The body runs
        // from 0x1f7f0 to the compare at 0x1fa24 (v74 all ones commits); it reads the
        // candidate's t v72 and triangle pointer v57 (the instance pointer is s60, a scalar).
        // v43 counts passes from 0 (cap compare at 0x1fb54).
        Site {
            entry: 0x1ed98,
            exit: 0x1fc28,
            test: 0x1edf0,
            bottom: Some(0x1f52c),
            ray: [29, 51, 49, 30, 32, 33, 38],
            view: 0x146b0,
            roots: &[0x1ed10],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0x1f790 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (29, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x1f7f0,
                j: 0x1fa24,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (57, Meaning::Hit)],
                loads: &[
                    (0x1f814, Field::Contribution),
                    (0x1f84c, Field::Base),
                    (0x1f87c, Field::Geometry),
                    (0x1f940, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[18, 20],
        },
        // Triple 6, far (lanes the near sites left with v46 == 0): view at table +0x20 (loaded
        // at 0x146a8); the root pointer loaded at 0x1fca4. Entered at 0x1fd18, the loop head;
        // leaves to 0x20c18. Top-level node test at 0x1fd70, bottom-level at 0x204c4: t max
        // v49, origin v40 v41 v42, direction v32 v33 v38. Mask: +48 against 0xa0000000. Flags
        // per lane: v29 = 0x204 | v39 (0x1fc88), the walk's cull from its bits 4-5 and the
        // opacity cull from v39's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v45 <= t (0x2078c) and t < t max. The body runs from 0x207d0 to
        // the compare at 0x20a14 (v73 all ones commits); it reads the candidate's t v69 and
        // triangle pointer v56 (the instance pointer is s63, a scalar). v43 counts passes from
        // 0 (cap compare at 0x20b44). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1fd18,
            exit: 0x20c18,
            test: 0x1fd70,
            bottom: Some(0x204c4),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x146a8,
            roots: &[0x1fca4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(29),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x2078c },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x20ca8, Field::Contribution),
                (0x20cd8, Field::Base),
                (0x20d08, Field::Geometry),
                (0x20d38, Field::Base),
                (0x20d84, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x207d0,
                j: 0x20a14,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x20804, Field::Contribution),
                    (0x2083c, Field::Base),
                    (0x2086c, Field::Geometry),
                    (0x20930, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[18, 19],
        },
        // Triple 7, near: view at table +0x60 (loaded at 0x146b0); the root pointer loaded at
        // 0x21920 from header +48. Entered at 0x219e0, the loop head; leaves to 0x22888.
        // Top-level node test at 0x21a38, bottom-level at 0x22140: t max v49, origin v40 v41
        // v42, direction v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v50 <= t (0x223b0) and t < t max. The body runs from
        // 0x22438 to the compare at 0x22674 (v73 all ones commits); it reads the candidate's t
        // v70 and triangle pointer v53 (the instance pointer is s62, a scalar). v43 counts
        // passes from 0 (cap compare at 0x227b4). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x219e0,
            exit: 0x22888,
            test: 0x21a38,
            bottom: Some(0x22140),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x146b0,
            roots: &[0x21920],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0x223b0 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x228e4, Field::Contribution),
                (0x22908, Field::Base),
                (0x2293c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x22438,
                j: 0x22674,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x22468, Field::Contribution),
                    (0x2249c, Field::Base),
                    (0x224cc, Field::Geometry),
                    (0x22590, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[22, 23],
        },
        // Triple 7, continuation (the lanes site 21 committed on, from just past its hit; v46
        // and v47 are set to 0 before E): view at table +0x60 (loaded at 0x146b0, as site 21);
        // the root pointer loaded at 0x229f0. Entered at 0x22a78, the loop head; leaves to
        // 0x238e8. Top-level node test at 0x22ad0, bottom-level at 0x231e0: t max v52, origin
        // v49 v30 v29, direction v32 v33 v38. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v50 <= t (0x23450) and t < t max. The body runs
        // from 0x234b0 to the compare at 0x236e4 (v74 all ones commits); it reads the
        // candidate's t v72 and triangle pointer v57 (the instance pointer is s55, a scalar).
        // v43 counts passes from 0 (cap compare at 0x23814).
        Site {
            entry: 0x22a78,
            exit: 0x238e8,
            test: 0x22ad0,
            bottom: Some(0x231e0),
            ray: [52, 49, 30, 29, 32, 33, 38],
            view: 0x146b0,
            roots: &[0x229f0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 50, test: 0x23450 },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x234b0,
                j: 0x236e4,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (57, Meaning::Hit)],
                loads: &[
                    (0x234d4, Field::Contribution),
                    (0x2350c, Field::Base),
                    (0x2353c, Field::Geometry),
                    (0x23600, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[21, 23],
        },
        // Triple 7, far (lanes the near sites left with v46 == 0): view at table +0x20 (loaded
        // at 0x146a8); the root pointer loaded at 0x23960. Entered at 0x239d0, the loop head;
        // leaves to 0x248a8. Top-level node test at 0x23a28, bottom-level at 0x24148: t max
        // v49, origin v40 v41 v42, direction v32 v33 v38. Mask: +48 against 0xa0000000. Flags
        // per lane: v29 = 0x204 | v39 (0x23944), the walk's cull from its bits 4-5 and the
        // opacity cull from v39's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v45 <= t (0x2441c) and t < t max. The body runs from 0x24460 to
        // the compare at 0x246a4 (v73 all ones commits); it reads the candidate's t v69 and
        // triangle pointer v56 (the instance pointer is s45, a scalar). v43 counts passes from
        // 0 (cap compare at 0x247d4). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x239d0,
            exit: 0x248a8,
            test: 0x23a28,
            bottom: Some(0x24148),
            ray: [49, 40, 41, 42, 32, 33, 38],
            view: 0x146a8,
            roots: &[0x23960],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(29),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x2441c },
            outputs: &[
                (46, Meaning::Hit),
                (47, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x24938, Field::Contribution),
                (0x24968, Field::Base),
                (0x24998, Field::Geometry),
                (0x249c8, Field::Base),
                (0x24a14, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x24460,
                j: 0x246a4,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x24494, Field::Contribution),
                    (0x244cc, Field::Base),
                    (0x244fc, Field::Geometry),
                    (0x245c0, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (45, Meaning::Instance)],
            }),
            group: &[21, 22],
        },
        // Triple 8, near: view at table +0x60 (loaded at 0x271fc); the root pointer loaded at
        // 0x27590 from header +48. Entered at 0x27658, the loop head; leaves to 0x28538.
        // Top-level node test at 0x276b0, bottom-level at 0x27df0: t max v36, origin v27 v28
        // v29, direction v24 v25 v21. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v37 <= t (0x28058) and t < t max. The body runs from
        // 0x280d8 to the compare at 0x2831c (v60 all ones commits); it reads the candidate's t
        // v57 and triangle pointer v40 (the instance pointer is s47, a scalar). v32 counts
        // passes from 0 (cap compare at 0x2845c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x27658,
            exit: 0x28538,
            test: 0x276b0,
            bottom: Some(0x27df0),
            ray: [36, 27, 28, 29, 24, 25, 21],
            view: 0x271fc,
            roots: &[0x27590],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x28058 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x28594, Field::Contribution),
                (0x285b8, Field::Base),
                (0x285ec, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x280d8,
                j: 0x2831c,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (40, Meaning::Hit)],
                loads: &[
                    (0x28108, Field::Contribution),
                    (0x28144, Field::Base),
                    (0x28174, Field::Geometry),
                    (0x28238, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[25, 26],
        },
        // Triple 8, continuation (the lanes site 24 committed on, from just past its hit; v33
        // and v34 are set to 0 before E): view at table +0x60 (loaded at 0x271fc, as site 24);
        // the root pointer loaded at 0x286a0. Entered at 0x28728, the loop head; leaves to
        // 0x295f0. Top-level node test at 0x28780, bottom-level at 0x28ec0: t max v38, origin
        // v39 v36 v13, direction v24 v25 v21. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v37 <= t (0x29128) and t < t max. The body runs
        // from 0x291a8 to the compare at 0x293dc (v64 all ones commits); it reads the
        // candidate's t v61 and triangle pointer v45 (the instance pointer is s56, a scalar).
        // v32 counts passes from 0 (cap compare at 0x2951c).
        Site {
            entry: 0x28728,
            exit: 0x295f0,
            test: 0x28780,
            bottom: Some(0x28ec0),
            ray: [38, 39, 36, 13, 24, 25, 21],
            view: 0x271fc,
            roots: &[0x286a0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x29128 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x291a8,
                j: 0x293dc,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x291cc, Field::Contribution),
                    (0x29204, Field::Base),
                    (0x29234, Field::Geometry),
                    (0x292f8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[24, 26],
        },
        // Triple 8, far (lanes the near sites left with v33 == 0): view at table +0x20 (loaded
        // at 0x271f4); the root pointer loaded at 0x29664. Entered at 0x296e0, the loop head;
        // leaves to 0x2a620. Top-level node test at 0x29738, bottom-level at 0x29e90: t max
        // v36, origin v27 v28 v29, direction v24 v25 v21. Mask: +48 against 0xa0000000. Flags
        // per lane: v37 = 0x204 | v26 (0x29644), the walk's cull from its bits 4-5 and the
        // opacity cull from v26's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v31 <= t (0x2a15c) and t < t max. The body runs from 0x2a1c8 to
        // the compare at 0x2a40c (v62 all ones commits); it reads the candidate's t v57 and
        // triangle pointer v44 (the instance pointer is s50, a scalar). v32 counts passes from
        // 0 (cap compare at 0x2a54c). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x296e0,
            exit: 0x2a620,
            test: 0x29738,
            bottom: Some(0x29e90),
            ray: [36, 27, 28, 29, 24, 25, 21],
            view: 0x271f4,
            roots: &[0x29664],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(37),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 31, test: 0x2a15c },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x2a6b0, Field::Contribution),
                (0x2a6e0, Field::Base),
                (0x2a710, Field::Geometry),
                (0x2a744, Field::Base),
                (0x2a78c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2a1c8,
                j: 0x2a40c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (44, Meaning::Hit)],
                loads: &[
                    (0x2a1f8, Field::Contribution),
                    (0x2a234, Field::Base),
                    (0x2a264, Field::Geometry),
                    (0x2a328, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[24, 25],
        },
        // Triple 9, near: view at table +0x60 (loaded at 0x271fc); the root pointer loaded at
        // 0x2b3b4 from header +48. Entered at 0x2b480, the loop head; leaves to 0x2c360.
        // Top-level node test at 0x2b4d8, bottom-level at 0x2bc1c: t max v36, origin v27 v28
        // v29, direction v24 v25 v21. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v37 <= t (0x2be80) and t < t max. The body runs from
        // 0x2bf00 to the compare at 0x2c144 (v60 all ones commits); it reads the candidate's t
        // v57 and triangle pointer v40 (the instance pointer is s46, a scalar). v32 counts
        // passes from 0 (cap compare at 0x2c284). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x2b480,
            exit: 0x2c360,
            test: 0x2b4d8,
            bottom: Some(0x2bc1c),
            ray: [36, 27, 28, 29, 24, 25, 21],
            view: 0x271fc,
            roots: &[0x2b3b4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x2be80 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x2c3bc, Field::Contribution),
                (0x2c3e0, Field::Base),
                (0x2c414, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2bf00,
                j: 0x2c144,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (40, Meaning::Hit)],
                loads: &[
                    (0x2bf30, Field::Contribution),
                    (0x2bf6c, Field::Base),
                    (0x2bf9c, Field::Geometry),
                    (0x2c060, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[28, 29],
        },
        // Triple 9, continuation (the lanes site 27 committed on, from just past its hit; v33
        // and v34 are set to 0 before E): view at table +0x60 (loaded at 0x271fc, as site 27);
        // the root pointer loaded at 0x2c4c8. Entered at 0x2c550, the loop head; leaves to
        // 0x2d418. Top-level node test at 0x2c5a8, bottom-level at 0x2ccec: t max v39, origin
        // v38 v36 v13, direction v24 v25 v21. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v37 <= t (0x2cf50) and t < t max. The body runs
        // from 0x2cfd0 to the compare at 0x2d204 (v64 all ones commits); it reads the
        // candidate's t v61 and triangle pointer v45 (the instance pointer is s51, a scalar).
        // v32 counts passes from 0 (cap compare at 0x2d344).
        Site {
            entry: 0x2c550,
            exit: 0x2d418,
            test: 0x2c5a8,
            bottom: Some(0x2ccec),
            ray: [39, 38, 36, 13, 24, 25, 21],
            view: 0x271fc,
            roots: &[0x2c4c8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x2cf50 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (39, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2cfd0,
                j: 0x2d204,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x2cff4, Field::Contribution),
                    (0x2d02c, Field::Base),
                    (0x2d05c, Field::Geometry),
                    (0x2d120, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[27, 29],
        },
        // Triple 9, far (lanes the near sites left with v33 == 0): view at table +0x20 (loaded
        // at 0x271f4); the root pointer loaded at 0x2d48c. Entered at 0x2d508, the loop head;
        // leaves to 0x2e448. Top-level node test at 0x2d560, bottom-level at 0x2dcbc: t max
        // v36, origin v27 v28 v29, direction v24 v25 v21. Mask: +48 against 0xa0000000. Flags
        // per lane: v37 = 0x204 | v26 (0x2d46c), the walk's cull from its bits 4-5 and the
        // opacity cull from v26's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v31 <= t (0x2df84) and t < t max. The body runs from 0x2dff0 to
        // the compare at 0x2e234 (v62 all ones commits); it reads the candidate's t v57 and
        // triangle pointer v44 (the instance pointer is s47, a scalar). v32 counts passes from
        // 0 (cap compare at 0x2e374). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x2d508,
            exit: 0x2e448,
            test: 0x2d560,
            bottom: Some(0x2dcbc),
            ray: [36, 27, 28, 29, 24, 25, 21],
            view: 0x271f4,
            roots: &[0x2d48c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(37),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 31, test: 0x2df84 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x2e4d8, Field::Contribution),
                (0x2e508, Field::Base),
                (0x2e538, Field::Geometry),
                (0x2e56c, Field::Base),
                (0x2e5b4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2dff0,
                j: 0x2e234,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (44, Meaning::Hit)],
                loads: &[
                    (0x2e020, Field::Contribution),
                    (0x2e05c, Field::Base),
                    (0x2e08c, Field::Geometry),
                    (0x2e150, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[27, 28],
        },
        // Triple 10, near: view at table +0x60 (loaded at 0x271fc); the root pointer loaded at
        // 0x30750 from header +48. Entered at 0x30810, the loop head; leaves to 0x316c0.
        // Top-level node test at 0x30868, bottom-level at 0x30f78: t max v34, origin v20 v22
        // v27, direction v10 v8 v9. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x311e8) and t < t max. The body runs from
        // 0x31270 to the compare at 0x314ac (v58 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v38 (the instance pointer is s52, a scalar). v28 counts
        // passes from 0 (cap compare at 0x315ec). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x30810,
            exit: 0x316c0,
            test: 0x30868,
            bottom: Some(0x30f78),
            ray: [34, 20, 22, 27, 10, 8, 9],
            view: 0x271fc,
            roots: &[0x30750],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x311e8 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[
                (0x3171c, Field::Contribution),
                (0x31740, Field::Base),
                (0x31774, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x31270,
                j: 0x314ac,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x312a0, Field::Contribution),
                    (0x312d4, Field::Base),
                    (0x31304, Field::Geometry),
                    (0x313c8, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (32, Meaning::Offset), (33, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[31, 32],
        },
        // Triple 10, continuation (the lanes site 30 committed on, from just past its hit; v31
        // and v32 are set to 0 before E): view at table +0x60 (loaded at 0x271fc, as site 30);
        // the root pointer loaded at 0x31828. Entered at 0x318b0, the loop head; leaves to
        // 0x32740. Top-level node test at 0x31908, bottom-level at 0x32044: t max v36, origin
        // v34 v14 v6, direction v10 v8 v9. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x322a8) and t < t max. The body runs from
        // 0x32308 to the compare at 0x3253c (v60 all ones commits); it reads the candidate's t
        // v58 and triangle pointer v42 (the instance pointer is s56, a scalar). v28 counts
        // passes from 0 (cap compare at 0x3266c).
        Site {
            entry: 0x318b0,
            exit: 0x32740,
            test: 0x31908,
            bottom: Some(0x32044),
            ray: [36, 34, 14, 6, 10, 8, 9],
            view: 0x271fc,
            roots: &[0x31828],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x322a8 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x32308,
                j: 0x3253c,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0x3232c, Field::Contribution),
                    (0x32364, Field::Base),
                    (0x32394, Field::Geometry),
                    (0x32458, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[30, 32],
        },
        // Triple 10, far (lanes the near sites left with v31 == 0): view at table +0x20 (loaded
        // at 0x271f4); the root pointer loaded at 0x327bc. Entered at 0x32830, the loop head;
        // leaves to 0x33730. Top-level node test at 0x32888, bottom-level at 0x32fdc: t max
        // v34, origin v20 v22 v27, direction v10 v8 v9. Mask: +48 against 0xa0000000. Flags per
        // lane: v14 = 0x204 | v7 (0x327a0), the walk's cull from its bits 4-5 and the opacity
        // cull from v7's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v30 <= t (0x332a4) and t < t max. The body runs from 0x332e8 to the
        // compare at 0x3352c (v58 all ones commits); it reads the candidate's t v54 and
        // triangle pointer v41 (the instance pointer is s54, a scalar). v28 counts passes from
        // 0 (cap compare at 0x3365c). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x32830,
            exit: 0x33730,
            test: 0x32888,
            bottom: Some(0x32fdc),
            ray: [34, 20, 22, 27, 10, 8, 9],
            view: 0x271f4,
            roots: &[0x327bc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(14),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 30, test: 0x332a4 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[
                (0x337c4, Field::Contribution),
                (0x337f0, Field::Base),
                (0x33820, Field::Geometry),
                (0x33850, Field::Base),
                (0x3389c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x332e8,
                j: 0x3352c,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x3331c, Field::Contribution),
                    (0x33354, Field::Base),
                    (0x33384, Field::Geometry),
                    (0x33448, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[30, 31],
        },
        // Triple 11, near: view at table +0x60 (loaded at 0x271fc); the root pointer loaded at
        // 0x3443c from header +48. Entered at 0x344f8, the loop head; leaves to 0x353a8.
        // Top-level node test at 0x34550, bottom-level at 0x34c60: t max v34, origin v20 v22
        // v27, direction v10 v8 v9. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x34ed0) and t < t max. The body runs from
        // 0x34f58 to the compare at 0x35194 (v58 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v38 (the instance pointer is s63, a scalar). v28 counts
        // passes from 0 (cap compare at 0x352d4). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x344f8,
            exit: 0x353a8,
            test: 0x34550,
            bottom: Some(0x34c60),
            ray: [34, 20, 22, 27, 10, 8, 9],
            view: 0x271fc,
            roots: &[0x3443c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x34ed0 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[
                (0x35404, Field::Contribution),
                (0x35428, Field::Base),
                (0x3545c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x34f58,
                j: 0x35194,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x34f88, Field::Contribution),
                    (0x34fbc, Field::Base),
                    (0x34fec, Field::Geometry),
                    (0x350b0, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[34, 35],
        },
        // Triple 11, continuation (the lanes site 33 committed on, from just past its hit; v31
        // and v32 are set to 0 before E): view at table +0x60 (loaded at 0x271fc, as site 33);
        // the root pointer loaded at 0x35510. Entered at 0x35598, the loop head; leaves to
        // 0x36400. Top-level node test at 0x355f0, bottom-level at 0x35cf8: t max v36, origin
        // v34 v14 v6, direction v10 v8 v9. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x35f68) and t < t max. The body runs from
        // 0x35fc8 to the compare at 0x361fc (v60 all ones commits); it reads the candidate's t
        // v58 and triangle pointer v42 (the instance pointer is s51, a scalar). v28 counts
        // passes from 0 (cap compare at 0x3632c).
        Site {
            entry: 0x35598,
            exit: 0x36400,
            test: 0x355f0,
            bottom: Some(0x35cf8),
            ray: [36, 34, 14, 6, 10, 8, 9],
            view: 0x271fc,
            roots: &[0x35510],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x35f68 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x35fc8,
                j: 0x361fc,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0x35fec, Field::Contribution),
                    (0x36024, Field::Base),
                    (0x36054, Field::Geometry),
                    (0x36118, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[33, 35],
        },
        // Triple 11, far (lanes the near sites left with v31 == 0): view at table +0x20 (loaded
        // at 0x271f4); the root pointer loaded at 0x36478. Entered at 0x364e8, the loop head;
        // leaves to 0x373b0. Top-level node test at 0x36540, bottom-level at 0x36c50: t max
        // v34, origin v20 v22 v27, direction v10 v8 v9. Mask: +48 against 0xa0000000. Flags per
        // lane: v14 = 0x204 | v7 (0x3645c), the walk's cull from its bits 4-5 and the opacity
        // cull from v7's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v30 <= t (0x36f24) and t < t max. The body runs from 0x36f68 to the
        // compare at 0x371ac (v58 all ones commits); it reads the candidate's t v54 and
        // triangle pointer v41 (the instance pointer is s63, a scalar). v28 counts passes from
        // 0 (cap compare at 0x372dc). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x364e8,
            exit: 0x373b0,
            test: 0x36540,
            bottom: Some(0x36c50),
            ray: [34, 20, 22, 27, 10, 8, 9],
            view: 0x271f4,
            roots: &[0x36478],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(14),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 30, test: 0x36f24 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[
                (0x37444, Field::Contribution),
                (0x37470, Field::Base),
                (0x374a0, Field::Geometry),
                (0x374d0, Field::Base),
                (0x3751c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x36f68,
                j: 0x371ac,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x36f9c, Field::Contribution),
                    (0x36fd4, Field::Base),
                    (0x37004, Field::Geometry),
                    (0x370c8, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[33, 34],
        },
    ],
}
