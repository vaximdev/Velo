// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// b1e1f8b58b12a8bb (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane), the sun shadows of the far cascade alone, the
// non-tiled form of the TemporalHQ_TiledFarOnly entry (8137): two sections, each of two far walks
// of the view at table +0x20 loaded once at its start (0x188c, 0x8648). Each walk is the tiled
// entry's far walk with its own registers and offsets: mask 0xa0; flags 0x204 (ACCEPT_FIRST |
// SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane before the walk
// (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which the walk reads as
// D3D's cull (bits 4-5) and CULL_NON_OPAQUE; a candidate body for a non-opaque candidate (the
// alpha test: a texel of the material's mask at the hit against a record's threshold); the end of
// the walk at the first commit, opaque or by the body. After each walk the code reads the
// committed instance's contribution and the triangle's geometry and primitive through the pointers
// that walk leaves, before another walk writes them: each walk is alone (no `Site::group`).
// Nothing after X reads the hit kind. Each walk counts its passes from 0 and leaves at the cap
// 0xffff; the code after X takes a count past 0xfffe as shadowed. The body's material index goes
// through v_readfirstlane and scalar loads (the instance's node pointer and node offset in
// scalars: `Body::scalars`), so each body runs once per candidate instance (`Range::waterfall`).
Entry {
    hash: 0xb1e1_f8b5_8b12_a8bb,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x188c); the root pointer loaded at
        // 0x1c58 from header +48. Entered at 0x1d20, the loop head; leaves to 0x2c30. Top-level
        // node test at 0x1d78, bottom-level at 0x24d4: t max v29, origin v35 v36 v37, direction
        // v24 v25 v26. Mask: +48 against 0xa0000000. Flags per lane: v34 = 0x204 | v22
        // (0x1cac), the walk's cull from its bits 4-5 and the opacity cull from v22's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v39
        // <= t (0x279c) and t < t max. The body runs from 0x27e0 to the compare at 0x2a24 (v62
        // all ones commits); it reads the candidate's t v58 and triangle pointer v44 (the
        // instance pointer is s62, a scalar). v38 counts passes from 0 (cap compare at 0x2b54).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1d20,
            exit: 0x2c30,
            test: 0x1d78,
            bottom: Some(0x24d4),
            ray: [29, 35, 36, 37, 24, 25, 26],
            view: 0x188c,
            roots: &[0x1c58],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(34),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 39, test: 0x279c },
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (29, Meaning::CommittedTOrEntry),
                (23, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (38, Meaning::Zero),
            ],
            loads: &[
                (0x2cc4, Field::Contribution),
                (0x2cf0, Field::Base),
                (0x2d20, Field::Geometry),
                (0x2d54, Field::Base),
                (0x2d9c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x27e0,
                j: 0x2a24,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (44, Meaning::Hit)],
                loads: &[
                    (0x2814, Field::Contribution),
                    (0x284c, Field::Base),
                    (0x287c, Field::Geometry),
                    (0x2940, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x188c); the root pointer loaded at
        // 0x4dcc from header +48. Entered at 0x4e90, the loop head; leaves to 0x5d68. Top-level
        // node test at 0x4ee8, bottom-level at 0x5608: t max v32, origin v44 v45 v46, direction
        // v27 v30 v31. Mask: +48 against 0xa0000000. Flags per lane: v38 = 0x204 | v43
        // (0x4de4), the walk's cull from its bits 4-5 and the opacity cull from v43's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v39
        // <= t (0x58dc) and t < t max. The body runs from 0x5920 to the compare at 0x5b64 (v66
        // all ones commits); it reads the candidate's t v62 and triangle pointer v48 (the
        // instance pointer is s48, a scalar). v34 counts passes from 0 (cap compare at 0x5c94).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x4e90,
            exit: 0x5d68,
            test: 0x4ee8,
            bottom: Some(0x5608),
            ray: [32, 44, 45, 46, 27, 30, 31],
            view: 0x188c,
            roots: &[0x4dcc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(38),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 39, test: 0x58dc },
            outputs: &[
                (33, Meaning::Hit),
                (35, Meaning::Instance),
                (32, Meaning::CommittedTOrEntry),
                (23, Meaning::BaryI),
                (21, Meaning::BaryJ),
                (34, Meaning::Zero),
            ],
            loads: &[
                (0x5dfc, Field::Contribution),
                (0x5e28, Field::Base),
                (0x5e58, Field::Geometry),
                (0x5e88, Field::Base),
                (0x5ed4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x5920,
                j: 0x5b64,
                decision: 66,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(62, Meaning::T), (48, Meaning::Hit)],
                loads: &[
                    (0x5954, Field::Contribution),
                    (0x598c, Field::Base),
                    (0x59bc, Field::Geometry),
                    (0x5a80, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (48, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0x8648); the root pointer loaded at
        // 0x8a14 from header +48. Entered at 0x8ad8, the loop head; leaves to 0x99f8. Top-level
        // node test at 0x8b30, bottom-level at 0x929c: t max v23, origin v29 v30 v31, direction
        // v18 v19 v20. Mask: +48 against 0xa0000000. Flags per lane: v28 = 0x204 | v16
        // (0x8a2c), the walk's cull from its bits 4-5 and the opacity cull from v16's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v33
        // <= t (0x9564) and t < t max. The body runs from 0x95a8 to the compare at 0x97ec (v56
        // all ones commits); it reads the candidate's t v52 and triangle pointer v38 (the
        // instance pointer is s56, a scalar). v32 counts passes from 0 (cap compare at 0x991c).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x8ad8,
            exit: 0x99f8,
            test: 0x8b30,
            bottom: Some(0x929c),
            ray: [23, 29, 30, 31, 18, 19, 20],
            view: 0x8648,
            roots: &[0x8a14],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 33, test: 0x9564 },
            outputs: &[
                (24, Meaning::Hit),
                (25, Meaning::Instance),
                (23, Meaning::CommittedTOrEntry),
                (17, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x9a8c, Field::Contribution),
                (0x9ab8, Field::Base),
                (0x9ae8, Field::Geometry),
                (0x9b1c, Field::Base),
                (0x9b64, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x95a8,
                j: 0x97ec,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x95dc, Field::Contribution),
                    (0x9614, Field::Base),
                    (0x9644, Field::Geometry),
                    (0x9708, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0x8648); the root pointer loaded at
        // 0xbb94 from header +48. Entered at 0xbc58, the loop head; leaves to 0xcb40. Top-level
        // node test at 0xbcb0, bottom-level at 0xc3e0: t max v24, origin v7 v35 v36, direction
        // v8 v9 v21. Mask: +48 against 0xa0000000. Flags per lane: v30 = 0x204 | v6 (0xbbac),
        // the walk's cull from its bits 4-5 and the opacity cull from v6's 0x40/0x80, as D3D's;
        // allocateRayQuery keeps accept-first. A triangle is taken at v31 <= t (0xc6b4) and t <
        // t max. The body runs from 0xc6f8 to the compare at 0xc93c (v56 all ones commits); it
        // reads the candidate's t v52 and triangle pointer v38 (the instance pointer is s41, a
        // scalar). v26 counts passes from 0 (cap compare at 0xca6c). Nothing after X reads the
        // hit kind. After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xbc58,
            exit: 0xcb40,
            test: 0xbcb0,
            bottom: Some(0xc3e0),
            ray: [24, 7, 35, 36, 8, 9, 21],
            view: 0x8648,
            roots: &[0xbb94],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(30),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 31, test: 0xc6b4 },
            outputs: &[
                (25, Meaning::Hit),
                (27, Meaning::Instance),
                (24, Meaning::CommittedTOrEntry),
                (17, Meaning::BaryI),
                (13, Meaning::BaryJ),
                (26, Meaning::Zero),
            ],
            loads: &[
                (0xcbd4, Field::Contribution),
                (0xcc00, Field::Base),
                (0xcc30, Field::Geometry),
                (0xcc60, Field::Base),
                (0xccac, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xc6f8,
                j: 0xc93c,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0xc72c, Field::Contribution),
                    (0xc764, Field::Base),
                    (0xc794, Field::Geometry),
                    (0xc858, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (41, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
