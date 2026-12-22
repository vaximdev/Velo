// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// d50c03da6d935d87 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane), the sun shadows (rtdirectionalshadows), the
// non-tiled form of the TemporalHQ_OneOver8RPP_Tiled entry (7ec1): its walks with their own
// registers and offsets, but the near structure view at table +0x40 (the tiled forms read +0x60)
// and fewer sections. Two sections, each of one triple of walks; the near view (table +0x40) is
// loaded before the near walk (at 0x1c70 and 0xb3f0) and the far view (table +0x20) again just
// before the far walk (at 0x3cfc and 0xd48c). A triple is a near walk of the near view; on the
// lanes it committed on whose hit is not a front face nearer than 0.4 with record bit 13 set, a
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
// triple form a group (`Site::group`). Nothing after sites 1, 2, 4 and 5 reads the hit kind, which
// they do not list. The far walks' flags register is 0x204 (ACCEPT_FIRST |
// SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane before the walks
// (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which the walk reads as
// D3D's cull (bits 4-5) and CULL_NON_OPAQUE.
Entry {
    hash: 0xd50c_03da_6d93_5d87,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x40 (loaded at 0x1c70); the root pointer loaded at
        // 0x1d20 from header +48. Entered at 0x1da8, the loop head; leaves to 0x2c58. Top-level
        // node test at 0x1e00, bottom-level at 0x2510: t max v54, origin v43 v44 v45, direction
        // v38 v39 v40. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v55 <= t (0x2780) and t < t max. The body runs from 0x2804 to the compare at
        // 0x2a3c (v78 all ones commits); it reads the candidate's t v75 and triangle pointer
        // v59 (the instance pointer is s55, a scalar). v50 counts passes from 0 (cap compare at
        // 0x2b7c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1da8,
            exit: 0x2c58,
            test: 0x1e00,
            bottom: Some(0x2510),
            ray: [54, 43, 44, 45, 38, 39, 40],
            view: 0x1c70,
            roots: &[0x1d20],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 55, test: 0x2780 },
            outputs: &[
                (51, Meaning::Hit),
                (52, Meaning::Instance),
                (54, Meaning::CommittedTOrEntry),
                (56, Meaning::HitKind),
                (48, Meaning::BaryI),
                (46, Meaning::BaryJ),
                (50, Meaning::Zero),
            ],
            loads: &[
                (0x2cb4, Field::Contribution),
                (0x2cd8, Field::Base),
                (0x2d0c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2804,
                j: 0x2a3c,
                decision: 78,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(75, Meaning::T), (59, Meaning::Hit)],
                loads: &[
                    (0x2838, Field::Contribution),
                    (0x286c, Field::Base),
                    (0x289c, Field::Geometry),
                    (0x2960, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1c70, as site 0); the root pointer loaded at 0x2dc0.
        // Entered at 0x2e48, the loop head; leaves to 0x3cd0. Top-level node test at 0x2ea0,
        // bottom-level at 0x35dc: t max v58, origin v56 v54 v37, direction v38 v39 v40. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v55 <= t (0x3858) and t < t max. The body runs from 0x38a0 to the compare at 0x3acc
        // (v80 all ones commits); it reads the candidate's t v78 and triangle pointer v63 (the
        // instance pointer is s62, a scalar). v50 counts passes from 0 (cap compare at 0x3bfc).
        // Nothing after X reads the hit kind.
        Site {
            entry: 0x2e48,
            exit: 0x3cd0,
            test: 0x2ea0,
            bottom: Some(0x35dc),
            ray: [58, 56, 54, 37, 38, 39, 40],
            view: 0x1c70,
            roots: &[0x2dc0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 55, test: 0x3858 },
            outputs: &[
                (51, Meaning::Hit),
                (52, Meaning::Instance),
                (58, Meaning::CommittedTOrEntry),
                (48, Meaning::BaryI),
                (46, Meaning::BaryJ),
                (50, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x38a0,
                j: 0x3acc,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(78, Meaning::T), (63, Meaning::Hit)],
                loads: &[
                    (0x38c4, Field::Contribution),
                    (0x38fc, Field::Base),
                    (0x392c, Field::Geometry),
                    (0x39f0, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v51 == 0): view at table +0x20 (loaded
        // at 0x3cfc); the root pointer loaded at 0x3d4c. Entered at 0x3dc8, the loop head;
        // leaves to 0x4cc0. Top-level node test at 0x3e20, bottom-level at 0x4574: t max v54,
        // origin v43 v44 v45, direction v38 v39 v40. Mask: +48 against 0xa0000000. Flags per
        // lane: v55 = 0x204 | v42 (0x3d18), the walk's cull from its bits 4-5 and the opacity
        // cull from v42's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v47 <= t (0x483c) and t < t max. The body runs from 0x4880 to the compare
        // at 0x4abc (v79 all ones commits); it reads the candidate's t v75 and triangle pointer
        // v62 (the instance pointer is s57, a scalar). v50 counts passes from 0 (cap compare at
        // 0x4bec). Nothing after X reads the hit kind. After X: the committed instance's +52
        // and +60 and the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3dc8,
            exit: 0x4cc0,
            test: 0x3e20,
            bottom: Some(0x4574),
            ray: [54, 43, 44, 45, 38, 39, 40],
            view: 0x3cfc,
            roots: &[0x3d4c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(55),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 47, test: 0x483c },
            outputs: &[
                (51, Meaning::Hit),
                (52, Meaning::Instance),
                (54, Meaning::CommittedTOrEntry),
                (48, Meaning::BaryI),
                (46, Meaning::BaryJ),
                (50, Meaning::Zero),
            ],
            loads: &[
                (0x4d54, Field::Contribution),
                (0x4d80, Field::Base),
                (0x4db0, Field::Geometry),
                (0x4de0, Field::Base),
                (0x4e2c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4880,
                j: 0x4abc,
                decision: 79,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(75, Meaning::T), (62, Meaning::Hit)],
                loads: &[
                    (0x48b4, Field::Contribution),
                    (0x48ec, Field::Base),
                    (0x491c, Field::Geometry),
                    (0x49e0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (57, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x40 (loaded at 0xb3f0); the root pointer loaded at
        // 0xb4a0 from header +48. Entered at 0xb528, the loop head; leaves to 0xc3e8. Top-level
        // node test at 0xb580, bottom-level at 0xbc98: t max v44, origin v33 v34 v35, direction
        // v28 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v45 <= t (0xbf08) and t < t max. The body runs from 0xbf8c to the compare at
        // 0xc1c4 (v69 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v49 (the instance pointer is s49, a scalar). v40 counts passes from 0 (cap compare at
        // 0xc304). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xb528,
            exit: 0xc3e8,
            test: 0xb580,
            bottom: Some(0xbc98),
            ray: [44, 33, 34, 35, 28, 29, 30],
            view: 0xb3f0,
            roots: &[0xb4a0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 45, test: 0xbf08 },
            outputs: &[
                (41, Meaning::Hit),
                (42, Meaning::Instance),
                (44, Meaning::CommittedTOrEntry),
                (46, Meaning::HitKind),
                (36, Meaning::BaryI),
                (37, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0xc444, Field::Contribution),
                (0xc468, Field::Base),
                (0xc49c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xbf8c,
                j: 0xc1c4,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0xbfc0, Field::Contribution),
                    (0xbff4, Field::Base),
                    (0xc024, Field::Geometry),
                    (0xc0e8, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (49, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0xb3f0, as site 3); the root pointer loaded at 0xc550.
        // Entered at 0xc5d8, the loop head; leaves to 0xd460. Top-level node test at 0xc630,
        // bottom-level at 0xcd6c: t max v46, origin v47 v44 v7, direction v28 v29 v30. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v45 <= t (0xcfd0) and t < t max. The body runs from 0xd030 to the compare at 0xd25c
        // (v71 all ones commits); it reads the candidate's t v69 and triangle pointer v53 (the
        // instance pointer is s53, a scalar). v40 counts passes from 0 (cap compare at 0xd38c).
        // Nothing after X reads the hit kind.
        Site {
            entry: 0xc5d8,
            exit: 0xd460,
            test: 0xc630,
            bottom: Some(0xcd6c),
            ray: [46, 47, 44, 7, 28, 29, 30],
            view: 0xb3f0,
            roots: &[0xc550],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 45, test: 0xcfd0 },
            outputs: &[
                (41, Meaning::Hit),
                (42, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (36, Meaning::BaryI),
                (37, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xd030,
                j: 0xd25c,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0xd054, Field::Contribution),
                    (0xd08c, Field::Base),
                    (0xd0bc, Field::Geometry),
                    (0xd180, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (53, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v41 == 0): view at table +0x20 (loaded
        // at 0xd48c); the root pointer loaded at 0xd4dc. Entered at 0xd558, the loop head;
        // leaves to 0xe460. Top-level node test at 0xd5b0, bottom-level at 0xdd14: t max v44,
        // origin v33 v34 v35, direction v28 v29 v30. Mask: +48 against 0xa0000000. Flags per
        // lane: v45 = 0x204 | v32 (0xd4a8), the walk's cull from its bits 4-5 and the opacity
        // cull from v32's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v38 <= t (0xdfdc) and t < t max. The body runs from 0xe020 to the compare
        // at 0xe25c (v69 all ones commits); it reads the candidate's t v65 and triangle pointer
        // v52 (the instance pointer is s51, a scalar). v40 counts passes from 0 (cap compare at
        // 0xe38c). Nothing after X reads the hit kind. After X: the committed instance's +52
        // and +60 and the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xd558,
            exit: 0xe460,
            test: 0xd5b0,
            bottom: Some(0xdd14),
            ray: [44, 33, 34, 35, 28, 29, 30],
            view: 0xd48c,
            roots: &[0xd4dc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(45),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 38, test: 0xdfdc },
            outputs: &[
                (41, Meaning::Hit),
                (42, Meaning::Instance),
                (44, Meaning::CommittedTOrEntry),
                (36, Meaning::BaryI),
                (37, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0xe4f4, Field::Contribution),
                (0xe520, Field::Base),
                (0xe550, Field::Geometry),
                (0xe584, Field::Base),
                (0xe5cc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xe020,
                j: 0xe25c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (52, Meaning::Hit)],
                loads: &[
                    (0xe054, Field::Contribution),
                    (0xe08c, Field::Base),
                    (0xe0bc, Field::Geometry),
                    (0xe180, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
    ],
}
