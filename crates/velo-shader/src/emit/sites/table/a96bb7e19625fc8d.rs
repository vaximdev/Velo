// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// a96bb7e19625fc8d (wave32, 32-bit node tests: the top level walked
// by the whole wave together, the bottom level per lane), the sun shadows of the far cascade
// alone, the non-tiled form of the TemporalHQ_OneOver2RPP_TiledFarOnly entry (a41f): two sections,
// each of two far walks of the view at table +0x20 loaded once at its start (0x1978, 0x9104). Each
// walk is the tiled entry's far walk with its own registers and offsets: mask 0xa0; flags 0x204
// (ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane
// before the walk (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which
// the walk reads as D3D's cull (bits 4-5) and CULL_NON_OPAQUE; a candidate body for a non-opaque
// candidate (the alpha test: a texel of the material's mask at the hit against a record's
// threshold); the end of the walk at the first commit, opaque or by the body. After each walk the
// code reads the committed instance's contribution and the triangle's geometry and primitive
// through the pointers that walk leaves, before another walk writes them: each walk is alone (no
// `Site::group`). Nothing after X reads the hit kind. Each walk counts its passes from 0 and
// leaves at the cap 0xffff; the code after X takes a count past 0xfffe as shadowed. The body's
// material index goes through v_readfirstlane and scalar loads (the instance's node pointer and
// node offset in scalars: `Body::scalars`), so each body runs once per candidate instance
// (`Range::waterfall`).
Entry {
    hash: 0xa96b_b7e1_9625_fc8d,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1978); the root pointer loaded at
        // 0x1d44 from header +48. Entered at 0x1e08, the loop head; leaves to 0x2d18. Top-level
        // node test at 0x1e60, bottom-level at 0x25bc: t max v31, origin v38 v39 v40, direction
        // v27 v28 v29. Mask: +48 against 0xa0000000. Flags per lane: v37 = 0x204 | v24
        // (0x1d20), the walk's cull from its bits 4-5 and the opacity cull from v24's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v42
        // <= t (0x2884) and t < t max. The body runs from 0x28c8 to the compare at 0x2b0c (v65
        // all ones commits); it reads the candidate's t v61 and triangle pointer v47 (the
        // instance pointer is s61, a scalar). v41 counts passes from 0 (cap compare at 0x2c3c).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1e08,
            exit: 0x2d18,
            test: 0x1e60,
            bottom: Some(0x25bc),
            ray: [31, 38, 39, 40, 27, 28, 29],
            view: 0x1978,
            roots: &[0x1d44],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(37),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x2884 },
            outputs: &[
                (32, Meaning::Hit),
                (35, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x2dac, Field::Contribution),
                (0x2dd8, Field::Base),
                (0x2e08, Field::Geometry),
                (0x2e3c, Field::Base),
                (0x2e84, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x28c8,
                j: 0x2b0c,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (47, Meaning::Hit)],
                loads: &[
                    (0x28fc, Field::Contribution),
                    (0x2934, Field::Base),
                    (0x2964, Field::Geometry),
                    (0x2a28, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (61, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x1978); the root pointer loaded at
        // 0x4ed4 from header +48. Entered at 0x4fa0, the loop head; leaves to 0x5ea0. Top-level
        // node test at 0x4ff8, bottom-level at 0x5748: t max v38, origin v50 v51 v52, direction
        // v33 v36 v37. Mask: +48 against 0xa0000000. Flags per lane: v44 = 0x204 | v49
        // (0x4ef4), the walk's cull from its bits 4-5 and the opacity cull from v49's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v45
        // <= t (0x5a14) and t < t max. The body runs from 0x5a58 to the compare at 0x5c9c (v72
        // all ones commits); it reads the candidate's t v68 and triangle pointer v54 (the
        // instance pointer is s45, a scalar). v40 counts passes from 0 (cap compare at 0x5dcc).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x4fa0,
            exit: 0x5ea0,
            test: 0x4ff8,
            bottom: Some(0x5748),
            ray: [38, 50, 51, 52, 33, 36, 37],
            view: 0x1978,
            roots: &[0x4ed4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(44),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x5a14 },
            outputs: &[
                (39, Meaning::Hit),
                (42, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x5f34, Field::Contribution),
                (0x5f60, Field::Base),
                (0x5f90, Field::Geometry),
                (0x5fc4, Field::Base),
                (0x600c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x5a58,
                j: 0x5c9c,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x5a8c, Field::Contribution),
                    (0x5ac4, Field::Base),
                    (0x5af4, Field::Geometry),
                    (0x5bb8, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (45, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0x9104); the root pointer loaded at
        // 0x94d0 from header +48. Entered at 0x9598, the loop head; leaves to 0xa4b8. Top-level
        // node test at 0x95f0, bottom-level at 0x9d5c: t max v21, origin v28 v29 v30, direction
        // v17 v18 v19. Mask: +48 against 0xa0000000. Flags per lane: v27 = 0x204 | v8 (0x94ac),
        // the walk's cull from its bits 4-5 and the opacity cull from v8's 0x40/0x80, as D3D's;
        // allocateRayQuery keeps accept-first. A triangle is taken at v32 <= t (0xa024) and t <
        // t max. The body runs from 0xa068 to the compare at 0xa2ac (v55 all ones commits); it
        // reads the candidate's t v51 and triangle pointer v37 (the instance pointer is s56, a
        // scalar). v31 counts passes from 0 (cap compare at 0xa3dc). Nothing after X reads the
        // hit kind. After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x9598,
            exit: 0xa4b8,
            test: 0x95f0,
            bottom: Some(0x9d5c),
            ray: [21, 28, 29, 30, 17, 18, 19],
            view: 0x9104,
            roots: &[0x94d0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(27),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 32, test: 0xa024 },
            outputs: &[
                (22, Meaning::Hit),
                (24, Meaning::Instance),
                (21, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (15, Meaning::BaryJ),
                (31, Meaning::Zero),
            ],
            loads: &[
                (0xa54c, Field::Contribution),
                (0xa578, Field::Base),
                (0xa5a8, Field::Geometry),
                (0xa5dc, Field::Base),
                (0xa624, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xa068,
                j: 0xa2ac,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(51, Meaning::T), (37, Meaning::Hit)],
                loads: &[
                    (0xa09c, Field::Contribution),
                    (0xa0d4, Field::Base),
                    (0xa104, Field::Geometry),
                    (0xa1c8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0x9104); the root pointer loaded at
        // 0xc680 from header +48. Entered at 0xc740, the loop head; leaves to 0xd650. Top-level
        // node test at 0xc798, bottom-level at 0xcef8: t max v28, origin v40 v41 v42, direction
        // v23 v26 v27. Mask: +48 against 0xa0000000. Flags per lane: v34 = 0x204 | v39
        // (0xc698), the walk's cull from its bits 4-5 and the opacity cull from v39's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v35
        // <= t (0xd1c4) and t < t max. The body runs from 0xd208 to the compare at 0xd44c (v62
        // all ones commits); it reads the candidate's t v58 and triangle pointer v44 (the
        // instance pointer is s47, a scalar). v30 counts passes from 0 (cap compare at 0xd57c).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xc740,
            exit: 0xd650,
            test: 0xc798,
            bottom: Some(0xcef8),
            ray: [28, 40, 41, 42, 23, 26, 27],
            view: 0x9104,
            roots: &[0xc680],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(34),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 35, test: 0xd1c4 },
            outputs: &[
                (29, Meaning::Hit),
                (31, Meaning::Instance),
                (28, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (15, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0xd6e4, Field::Contribution),
                (0xd710, Field::Base),
                (0xd740, Field::Geometry),
                (0xd770, Field::Base),
                (0xd7bc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xd208,
                j: 0xd44c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (44, Meaning::Hit)],
                loads: &[
                    (0xd23c, Field::Contribution),
                    (0xd274, Field::Base),
                    (0xd2a4, Field::Geometry),
                    (0xd368, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
