// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 43ce3255529b200a (wave32, 32-bit node tests: the top level walked by the whole wave
// together, the bottom level per lane), the sun shadows (rtdirectionalshadows), the non-tiled form
// of the TemporalHQ_Tiled entry (1250): its walks with their own registers and offsets, but the
// near structure view at table +0x40 (the tiled forms read +0x60) and fewer sections. Two
// sections, each of two triples, with the two structure views loaded together at the start of each
// (the far view at table +0x20 and the near view at table +0x40: 0x1880/0x1888, 0xc710/0xc718). A
// triple is a near walk of the near view; on the lanes it committed on whose hit is not a front
// face nearer than 0.4 with record bit 13 set, a continuation of the same view from just past the
// hit; and on the lanes still without a hit, a far walk of the view at table +0x20 whose cull and
// opacity cull come per lane from a register. Each walk runs a candidate body for a non-opaque
// candidate (the alpha test: a texel of the material's mask at the hit against a record's
// threshold) and ends at the first commit, opaque or by the body. Each walk counts its passes from
// 0 and leaves at the cap 0xffff; the code after X takes a count past 0xfffe as shadowed. The
// body's material index goes through v_readfirstlane and scalar loads (the instance's node pointer
// and node offset in scalars: `Body::scalars`), so each body runs once per candidate instance
// (`Range::waterfall`). After the near walk the code reads the committed instance's contribution
// and the triangle's geometry; after the far walk the same and the primitive, through registers
// the three walks of a triple all write (each under its own lanes), so those loads take the
// pointers of whichever walk committed. The three walks of a triple form a group (`Site::group`).
// Nothing after sites 4, 5, 10 and 11 reads the hit kind, which they do not list. The far walks'
// flags register is 0x204 (ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80
// or 0 made per lane before the walks (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32
// .., 0x80, 0), which the walk reads as D3D's cull (bits 4-5) and CULL_NON_OPAQUE.
Entry {
    hash: 0x43ce_3255_529b_200a,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x40 (loaded at 0x1888); the root pointer loaded at
        // 0x1c54 from header +48. Entered at 0x1d20, the loop head; leaves to 0x2c00. Top-level
        // node test at 0x1d78, bottom-level at 0x24bc: t max v40, origin v31 v32 v33, direction
        // v25 v26 v27. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v41 <= t (0x2720) and t < t max. The body runs from 0x27a0 to the compare at
        // 0x29e4 (v64 all ones commits); it reads the candidate's t v61 and triangle pointer
        // v44 (the instance pointer is s62, a scalar). v36 counts passes from 0 (cap compare at
        // 0x2b24). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1d20,
            exit: 0x2c00,
            test: 0x1d78,
            bottom: Some(0x24bc),
            ray: [40, 31, 32, 33, 25, 26, 27],
            view: 0x1888,
            roots: &[0x1c54],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 41, test: 0x2720 },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (24, Meaning::HitKind),
                (22, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (36, Meaning::Zero),
            ],
            loads: &[
                (0x2c5c, Field::Contribution),
                (0x2c80, Field::Base),
                (0x2cb4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x27a0,
                j: 0x29e4,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (44, Meaning::Hit)],
                loads: &[
                    (0x27d0, Field::Contribution),
                    (0x280c, Field::Base),
                    (0x283c, Field::Geometry),
                    (0x2900, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1888, as site 0); the root pointer loaded at 0x2d68.
        // Entered at 0x2df0, the loop head; leaves to 0x3cc0. Top-level node test at 0x2e48,
        // bottom-level at 0x3594: t max v43, origin v42 v40 v23, direction v25 v26 v27. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v41 <= t (0x37f8) and t < t max. The body runs from 0x3878 to the compare at 0x3aac
        // (v67 all ones commits); it reads the candidate's t v64 and triangle pointer v49 (the
        // instance pointer is s65, a scalar). v36 counts passes from 0 (cap compare at 0x3bec).
        Site {
            entry: 0x2df0,
            exit: 0x3cc0,
            test: 0x2e48,
            bottom: Some(0x3594),
            ray: [43, 42, 40, 23, 25, 26, 27],
            view: 0x1888,
            roots: &[0x2d68],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 41, test: 0x37f8 },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (43, Meaning::CommittedTOrEntry),
                (24, Meaning::HitKind),
                (22, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (36, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3878,
                j: 0x3aac,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x389c, Field::Contribution),
                    (0x38d4, Field::Base),
                    (0x3904, Field::Geometry),
                    (0x39c8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (65, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v37 == 0): view at table +0x20 (loaded
        // at 0x1880); the root pointer loaded at 0x3d34. Entered at 0x3db0, the loop head;
        // leaves to 0x4cf0. Top-level node test at 0x3e08, bottom-level at 0x4564: t max v40,
        // origin v31 v32 v33, direction v25 v26 v27. Mask: +48 against 0xa0000000. Flags per
        // lane: v41 = 0x204 | v30 (0x3d14), the walk's cull from its bits 4-5 and the opacity
        // cull from v30's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v35 <= t (0x482c) and t < t max. The body runs from 0x4898 to the compare
        // at 0x4adc (v66 all ones commits); it reads the candidate's t v61 and triangle pointer
        // v48 (the instance pointer is s63, a scalar). v36 counts passes from 0 (cap compare at
        // 0x4c1c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3db0,
            exit: 0x4cf0,
            test: 0x3e08,
            bottom: Some(0x4564),
            ray: [40, 31, 32, 33, 25, 26, 27],
            view: 0x1880,
            roots: &[0x3d34],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 35, test: 0x482c },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (24, Meaning::HitKind),
                (22, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (36, Meaning::Zero),
            ],
            loads: &[
                (0x4d84, Field::Contribution),
                (0x4db0, Field::Base),
                (0x4de0, Field::Geometry),
                (0x4e14, Field::Base),
                (0x4e5c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4898,
                j: 0x4adc,
                decision: 66,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (48, Meaning::Hit)],
                loads: &[
                    (0x48c8, Field::Contribution),
                    (0x4904, Field::Base),
                    (0x4934, Field::Geometry),
                    (0x49f8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x40 (loaded at 0x1888); the root pointer loaded at
        // 0x6e94 from header +48. Entered at 0x6f50, the loop head; leaves to 0x7df0. Top-level
        // node test at 0x6fa8, bottom-level at 0x76a8: t max v43, origin v34 v35 v36, direction
        // v28 v31 v32. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v44 <= t (0x7918) and t < t max. The body runs from 0x79a0 to the compare at
        // 0x7bdc (v67 all ones commits); it reads the candidate's t v64 and triangle pointer
        // v48 (the instance pointer is s50, a scalar). v37 counts passes from 0 (cap compare at
        // 0x7d1c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x6f50,
            exit: 0x7df0,
            test: 0x6fa8,
            bottom: Some(0x76a8),
            ray: [43, 34, 35, 36, 28, 31, 32],
            view: 0x1888,
            roots: &[0x6e94],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 44, test: 0x7918 },
            outputs: &[
                (40, Meaning::Hit),
                (41, Meaning::Instance),
                (43, Meaning::CommittedTOrEntry),
                (24, Meaning::HitKind),
                (22, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (37, Meaning::Zero),
            ],
            loads: &[
                (0x7e4c, Field::Contribution),
                (0x7e70, Field::Base),
                (0x7ea4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x79a0,
                j: 0x7bdc,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (48, Meaning::Hit)],
                loads: &[
                    (0x79d0, Field::Contribution),
                    (0x7a04, Field::Base),
                    (0x7a34, Field::Geometry),
                    (0x7af8, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1888, as site 3); the root pointer loaded at 0x7f58.
        // Entered at 0x7fe0, the loop head; leaves to 0x8e70. Top-level node test at 0x8038,
        // bottom-level at 0x8770: t max v46, origin v45 v43 v24, direction v28 v31 v32. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v44 <= t (0x89f0) and t < t max. The body runs from 0x8a38 to the compare at 0x8c6c
        // (v69 all ones commits); it reads the candidate's t v67 and triangle pointer v52 (the
        // instance pointer is s54, a scalar). v37 counts passes from 0 (cap compare at 0x8d9c).
        // Nothing after X reads the hit kind.
        Site {
            entry: 0x7fe0,
            exit: 0x8e70,
            test: 0x8038,
            bottom: Some(0x8770),
            ray: [46, 45, 43, 24, 28, 31, 32],
            view: 0x1888,
            roots: &[0x7f58],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 44, test: 0x89f0 },
            outputs: &[
                (40, Meaning::Hit),
                (41, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (22, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (37, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x8a38,
                j: 0x8c6c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(67, Meaning::T), (52, Meaning::Hit)],
                loads: &[
                    (0x8a5c, Field::Contribution),
                    (0x8a94, Field::Base),
                    (0x8ac4, Field::Geometry),
                    (0x8b88, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v40 == 0): view at table +0x20 (loaded
        // at 0x1880); the root pointer loaded at 0x8ee8. Entered at 0x8f58, the loop head;
        // leaves to 0x9e30. Top-level node test at 0x8fb0, bottom-level at 0x96d0: t max v43,
        // origin v34 v35 v36, direction v28 v31 v32. Mask: +48 against 0xa0000000. Flags per
        // lane: v24 = 0x204 | v33 (0x8ecc), the walk's cull from its bits 4-5 and the opacity
        // cull from v33's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v39 <= t (0x99a4) and t < t max. The body runs from 0x99e8 to the compare
        // at 0x9c2c (v68 all ones commits); it reads the candidate's t v64 and triangle pointer
        // v51 (the instance pointer is s49, a scalar). v37 counts passes from 0 (cap compare at
        // 0x9d5c). Nothing after X reads the hit kind. After X: the committed instance's +52
        // and +60 and the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x8f58,
            exit: 0x9e30,
            test: 0x8fb0,
            bottom: Some(0x96d0),
            ray: [43, 34, 35, 36, 28, 31, 32],
            view: 0x1880,
            roots: &[0x8ee8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(24),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 39, test: 0x99a4 },
            outputs: &[
                (40, Meaning::Hit),
                (41, Meaning::Instance),
                (43, Meaning::CommittedTOrEntry),
                (22, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (37, Meaning::Zero),
            ],
            loads: &[
                (0x9ec0, Field::Contribution),
                (0x9ef0, Field::Base),
                (0x9f20, Field::Geometry),
                (0x9f54, Field::Base),
                (0x9f9c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x99e8,
                j: 0x9c2c,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x9a1c, Field::Contribution),
                    (0x9a54, Field::Base),
                    (0x9a84, Field::Geometry),
                    (0x9b48, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (49, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Triple 2, near: view at table +0x40 (loaded at 0xc718); the root pointer loaded at
        // 0xcae8 from header +48. Entered at 0xcbb0, the loop head; leaves to 0xdaa8. Top-level
        // node test at 0xcc08, bottom-level at 0xd35c: t max v34, origin v25 v26 v27, direction
        // v19 v21 v22. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v35 <= t (0xd5c0) and t < t max. The body runs from 0xd640 to the compare at
        // 0xd884 (v58 all ones commits); it reads the candidate's t v55 and triangle pointer
        // v38 (the instance pointer is s62, a scalar). v30 counts passes from 0 (cap compare at
        // 0xd9c4). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xcbb0,
            exit: 0xdaa8,
            test: 0xcc08,
            bottom: Some(0xd35c),
            ray: [34, 25, 26, 27, 19, 21, 22],
            view: 0xc718,
            roots: &[0xcae8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0xd5c0 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (18, Meaning::HitKind),
                (16, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0xdb04, Field::Contribution),
                (0xdb28, Field::Base),
                (0xdb5c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xd640,
                j: 0xd884,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0xd670, Field::Contribution),
                    (0xd6ac, Field::Base),
                    (0xd6dc, Field::Geometry),
                    (0xd7a0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Triple 2, continuation (the lanes site 6 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0xc718, as site 6); the root pointer loaded at 0xdc10.
        // Entered at 0xdc98, the loop head; leaves to 0xeb60. Top-level node test at 0xdcf0,
        // bottom-level at 0xe434: t max v37, origin v36 v34 v17, direction v19 v21 v22. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v35 <= t (0xe698) and t < t max. The body runs from 0xe718 to the compare at 0xe94c
        // (v62 all ones commits); it reads the candidate's t v59 and triangle pointer v43 (the
        // instance pointer is s62, a scalar). v30 counts passes from 0 (cap compare at 0xea8c).
        Site {
            entry: 0xdc98,
            exit: 0xeb60,
            test: 0xdcf0,
            bottom: Some(0xe434),
            ray: [37, 36, 34, 17, 19, 21, 22],
            view: 0xc718,
            roots: &[0xdc10],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0xe698 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (18, Meaning::HitKind),
                (16, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xe718,
                j: 0xe94c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (43, Meaning::Hit)],
                loads: &[
                    (0xe73c, Field::Contribution),
                    (0xe774, Field::Base),
                    (0xe7a4, Field::Geometry),
                    (0xe868, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Triple 2, far (lanes the near sites left with v31 == 0): view at table +0x20 (loaded
        // at 0xc710); the root pointer loaded at 0xebd4. Entered at 0xec50, the loop head;
        // leaves to 0xfba0. Top-level node test at 0xeca8, bottom-level at 0xf414: t max v34,
        // origin v25 v26 v27, direction v19 v21 v22. Mask: +48 against 0xa0000000. Flags per
        // lane: v35 = 0x204 | v24 (0xebb4), the walk's cull from its bits 4-5 and the opacity
        // cull from v24's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v29 <= t (0xf6dc) and t < t max. The body runs from 0xf748 to the compare
        // at 0xf98c (v60 all ones commits); it reads the candidate's t v55 and triangle pointer
        // v42 (the instance pointer is s60, a scalar). v30 counts passes from 0 (cap compare at
        // 0xfacc). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xec50,
            exit: 0xfba0,
            test: 0xeca8,
            bottom: Some(0xf414),
            ray: [34, 25, 26, 27, 19, 21, 22],
            view: 0xc710,
            roots: &[0xebd4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(35),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0xf6dc },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (18, Meaning::HitKind),
                (16, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0xfc30, Field::Contribution),
                (0xfc60, Field::Base),
                (0xfc90, Field::Geometry),
                (0xfcc4, Field::Base),
                (0xfd0c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xf748,
                j: 0xf98c,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0xf778, Field::Contribution),
                    (0xf7b4, Field::Base),
                    (0xf7e4, Field::Geometry),
                    (0xf8a8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Triple 3, near: view at table +0x40 (loaded at 0xc718); the root pointer loaded at
        // 0x11d48 from header +48. Entered at 0x11e00, the loop head; leaves to 0x12cb8.
        // Top-level node test at 0x11e58, bottom-level at 0x12570: t max v33, origin v7 v25
        // v26, direction v8 v9 v20. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v34 <= t (0x127e0) and t < t max. The body runs from
        // 0x12868 to the compare at 0x12aa4 (v58 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v38 (the instance pointer is s46, a scalar). v27 counts
        // passes from 0 (cap compare at 0x12be4). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x11e00,
            exit: 0x12cb8,
            test: 0x11e58,
            bottom: Some(0x12570),
            ray: [33, 7, 25, 26, 8, 9, 20],
            view: 0xc718,
            roots: &[0x11d48],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 34, test: 0x127e0 },
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (18, Meaning::HitKind),
                (16, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[
                (0x12d14, Field::Contribution),
                (0x12d38, Field::Base),
                (0x12d6c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x12868,
                j: 0x12aa4,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x12898, Field::Contribution),
                    (0x128cc, Field::Base),
                    (0x128fc, Field::Geometry),
                    (0x129c0, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Triple 3, continuation (the lanes site 9 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0xc718, as site 9); the root pointer loaded at 0x12e20.
        // Entered at 0x12ea8, the loop head; leaves to 0x13d38. Top-level node test at 0x12f00,
        // bottom-level at 0x1363c: t max v36, origin v35 v33 v18, direction v8 v9 v20. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v34 <= t (0x138a0) and t < t max. The body runs from 0x13900 to the compare at
        // 0x13b34 (v60 all ones commits); it reads the candidate's t v58 and triangle pointer
        // v42 (the instance pointer is s50, a scalar). v27 counts passes from 0 (cap compare at
        // 0x13c64). Nothing after X reads the hit kind.
        Site {
            entry: 0x12ea8,
            exit: 0x13d38,
            test: 0x12f00,
            bottom: Some(0x1363c),
            ray: [36, 35, 33, 18, 8, 9, 20],
            view: 0xc718,
            roots: &[0x12e20],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 34, test: 0x138a0 },
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x13900,
                j: 0x13b34,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0x13924, Field::Contribution),
                    (0x1395c, Field::Base),
                    (0x1398c, Field::Geometry),
                    (0x13a50, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Triple 3, far (lanes the near sites left with v30 == 0): view at table +0x20 (loaded
        // at 0xc710); the root pointer loaded at 0x13db0. Entered at 0x13e20, the loop head;
        // leaves to 0x14d08. Top-level node test at 0x13e78, bottom-level at 0x145a8: t max
        // v33, origin v7 v25 v26, direction v8 v9 v20. Mask: +48 against 0xa0000000. Flags per
        // lane: v18 = 0x204 | v6 (0x13d94), the walk's cull from its bits 4-5 and the opacity
        // cull from v6's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v29 <= t (0x1487c) and t < t max. The body runs from 0x148c0 to the
        // compare at 0x14b04 (v58 all ones commits); it reads the candidate's t v54 and
        // triangle pointer v41 (the instance pointer is s45, a scalar). v27 counts passes from
        // 0 (cap compare at 0x14c34). Nothing after X reads the hit kind. After X: the
        // committed instance's +52 and +60 and the triangle's +48, then +60 again and +52 or
        // +56 by the pointer's kind.
        Site {
            entry: 0x13e20,
            exit: 0x14d08,
            test: 0x13e78,
            bottom: Some(0x145a8),
            ray: [33, 7, 25, 26, 8, 9, 20],
            view: 0xc710,
            roots: &[0x13db0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(18),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x1487c },
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[
                (0x14d9c, Field::Contribution),
                (0x14dc8, Field::Base),
                (0x14df8, Field::Geometry),
                (0x14e28, Field::Base),
                (0x14e74, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x148c0,
                j: 0x14b04,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x148f4, Field::Contribution),
                    (0x1492c, Field::Base),
                    (0x1495c, Field::Geometry),
                    (0x14a20, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (45, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
    ],
}
