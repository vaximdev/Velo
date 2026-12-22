// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 9ad3577822ed8af2 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane), the sun shadows (rtdirectionalshadows), the
// non-tiled form of the TemporalHQ_OneOver4RPP_Tiled entry (693d): its walks with their own
// registers and offsets, but the near structure view at table +0x40 (the tiled forms read +0x60)
// and fewer sections. Two sections, each of one triple of walks; the near view (table +0x40) is
// loaded before the near walk (at 0x1bbc and 0x90a8) and the far view (table +0x20) again just
// before the far walk (at 0x3bd4 and 0xb0e4). A triple is a near walk of the near view; on the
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
    hash: 0x9ad3_5778_22ed_8af2,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x40 (loaded at 0x1bbc); the root pointer loaded at
        // 0x1c6c from header +48. Entered at 0x1d08, the loop head; leaves to 0x2b80. Top-level
        // node test at 0x1d60, bottom-level at 0x2470: t max v46, origin v35 v36 v37, direction
        // v29 v30 v31. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v47 <= t (0x26e0) and t < t max. The body runs from 0x2764 to the compare at
        // 0x2964 (v70 all ones commits); it reads the candidate's t v67 and triangle pointer
        // v51 (the instance pointer is s66, a scalar). v42 counts passes from 0 (cap compare at
        // 0x2aa4). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1d08,
            exit: 0x2b80,
            test: 0x1d60,
            bottom: Some(0x2470),
            ray: [46, 35, 36, 37, 29, 30, 31],
            view: 0x1bbc,
            roots: &[0x1c6c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0x26e0 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (48, Meaning::HitKind),
                (38, Meaning::BaryI),
                (39, Meaning::BaryJ),
                (42, Meaning::Zero),
            ],
            loads: &[
                (0x2bdc, Field::Contribution),
                (0x2c00, Field::Base),
                (0x2c34, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2764,
                j: 0x2964,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(67, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x2798, Field::Contribution),
                    (0x27cc, Field::Base),
                    (0x27fc, Field::Geometry),
                    (0x2890, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (66, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1bbc, as site 0); the root pointer loaded at 0x2cdc.
        // Entered at 0x2d60, the loop head; leaves to 0x3ba8. Top-level node test at 0x2db8,
        // bottom-level at 0x34c8: t max v49, origin v48 v46 v33, direction v29 v30 v31. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v47 <= t (0x3750) and t < t max. The body runs from 0x3798 to the compare at 0x39a4
        // (v72 all ones commits); it reads the candidate's t v70 and triangle pointer v55 (the
        // instance pointer is s69, a scalar). v42 counts passes from 0 (cap compare at 0x3ad4).
        // Nothing after X reads the hit kind.
        Site {
            entry: 0x2d60,
            exit: 0x3ba8,
            test: 0x2db8,
            bottom: Some(0x34c8),
            ray: [49, 48, 46, 33, 29, 30, 31],
            view: 0x1bbc,
            roots: &[0x2cdc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0x3750 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (38, Meaning::BaryI),
                (39, Meaning::BaryJ),
                (42, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3798,
                j: 0x39a4,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (55, Meaning::Hit)],
                loads: &[
                    (0x37bc, Field::Contribution),
                    (0x37f4, Field::Base),
                    (0x3824, Field::Geometry),
                    (0x38b8, Field::InstanceId),
                ],
                scalars: &[(38, Meaning::Offset), (39, Meaning::Offset), (69, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v43 == 0): view at table +0x20 (loaded
        // at 0x3bd4); the root pointer loaded at 0x3c24. Entered at 0x3ca0, the loop head;
        // leaves to 0x4b70. Top-level node test at 0x3cf8, bottom-level at 0x444c: t max v46,
        // origin v35 v36 v37, direction v29 v30 v31. Mask: +48 against 0xa0000000. Flags per
        // lane: v47 = 0x204 | v34 (0x3bf0), the walk's cull from its bits 4-5 and the opacity
        // cull from v34's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v40 <= t (0x4714) and t < t max. The body runs from 0x4758 to the compare
        // at 0x496c (v71 all ones commits); it reads the candidate's t v67 and triangle pointer
        // v54 (the instance pointer is s68, a scalar). v42 counts passes from 0 (cap compare at
        // 0x4a9c). Nothing after X reads the hit kind. After X: the committed instance's +52
        // and +60 and the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3ca0,
            exit: 0x4b70,
            test: 0x3cf8,
            bottom: Some(0x444c),
            ray: [46, 35, 36, 37, 29, 30, 31],
            view: 0x3bd4,
            roots: &[0x3c24],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(47),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x4714 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (38, Meaning::BaryI),
                (39, Meaning::BaryJ),
                (42, Meaning::Zero),
            ],
            loads: &[
                (0x4c04, Field::Contribution),
                (0x4c30, Field::Base),
                (0x4c60, Field::Geometry),
                (0x4c90, Field::Base),
                (0x4cdc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4758,
                j: 0x496c,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(67, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x478c, Field::Contribution),
                    (0x47c4, Field::Base),
                    (0x47f4, Field::Geometry),
                    (0x4888, Field::InstanceId),
                ],
                scalars: &[(36, Meaning::Offset), (37, Meaning::Offset), (68, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x40 (loaded at 0x90a8); the root pointer loaded at
        // 0x9160 from header +48. Entered at 0x91f0, the loop head; leaves to 0xa078. Top-level
        // node test at 0x9248, bottom-level at 0x9960: t max v36, origin v25 v26 v27, direction
        // v7 v20 v21. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v37 <= t (0x9bd0) and t < t max. The body runs from 0x9c54 to the compare at
        // 0x9e54 (v61 all ones commits); it reads the candidate's t v58 and triangle pointer
        // v41 (the instance pointer is s61, a scalar). v32 counts passes from 0 (cap compare at
        // 0x9f94). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x91f0,
            exit: 0xa078,
            test: 0x9248,
            bottom: Some(0x9960),
            ray: [36, 25, 26, 27, 7, 20, 21],
            view: 0x90a8,
            roots: &[0x9160],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x9bd0 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (38, Meaning::HitKind),
                (29, Meaning::BaryI),
                (28, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0xa0d4, Field::Contribution),
                (0xa0f8, Field::Base),
                (0xa12c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x9c54,
                j: 0x9e54,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x9c88, Field::Contribution),
                    (0x9cbc, Field::Base),
                    (0x9cec, Field::Geometry),
                    (0x9d80, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (61, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x90a8, as site 3); the root pointer loaded at 0xa1d4.
        // Entered at 0xa258, the loop head; leaves to 0xb0b8. Top-level node test at 0xa2b0,
        // bottom-level at 0xa9ec: t max v40, origin v38 v36 v23, direction v7 v20 v21. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v37 <= t (0xac50) and t < t max. The body runs from 0xacb0 to the compare at 0xaeb4
        // (v63 all ones commits); it reads the candidate's t v61 and triangle pointer v45 (the
        // instance pointer is s65, a scalar). v32 counts passes from 0 (cap compare at 0xafe4).
        // Nothing after X reads the hit kind.
        Site {
            entry: 0xa258,
            exit: 0xb0b8,
            test: 0xa2b0,
            bottom: Some(0xa9ec),
            ray: [40, 38, 36, 23, 7, 20, 21],
            view: 0x90a8,
            roots: &[0xa1d4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0xac50 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (29, Meaning::BaryI),
                (28, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xacb0,
                j: 0xaeb4,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0xacd4, Field::Contribution),
                    (0xad0c, Field::Base),
                    (0xad3c, Field::Geometry),
                    (0xadd0, Field::InstanceId),
                ],
                scalars: &[(34, Meaning::Offset), (35, Meaning::Offset), (65, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v33 == 0): view at table +0x20 (loaded
        // at 0xb0e4); the root pointer loaded at 0xb134. Entered at 0xb1b0, the loop head;
        // leaves to 0xc090. Top-level node test at 0xb208, bottom-level at 0xb96c: t max v36,
        // origin v25 v26 v27, direction v7 v20 v21. Mask: +48 against 0xa0000000. Flags per
        // lane: v37 = 0x204 | v24 (0xb100), the walk's cull from its bits 4-5 and the opacity
        // cull from v24's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v30 <= t (0xbc34) and t < t max. The body runs from 0xbc78 to the compare
        // at 0xbe8c (v61 all ones commits); it reads the candidate's t v57 and triangle pointer
        // v44 (the instance pointer is s63, a scalar). v32 counts passes from 0 (cap compare at
        // 0xbfbc). Nothing after X reads the hit kind. After X: the committed instance's +52
        // and +60 and the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xb1b0,
            exit: 0xc090,
            test: 0xb208,
            bottom: Some(0xb96c),
            ray: [36, 25, 26, 27, 7, 20, 21],
            view: 0xb0e4,
            roots: &[0xb134],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(37),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 30, test: 0xbc34 },
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (29, Meaning::BaryI),
                (28, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0xc124, Field::Contribution),
                (0xc150, Field::Base),
                (0xc180, Field::Geometry),
                (0xc1b4, Field::Base),
                (0xc1fc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xbc78,
                j: 0xbe8c,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (44, Meaning::Hit)],
                loads: &[
                    (0xbcac, Field::Contribution),
                    (0xbce4, Field::Base),
                    (0xbd14, Field::Geometry),
                    (0xbda8, Field::InstanceId),
                ],
                scalars: &[(36, Meaning::Offset), (37, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
    ],
}
