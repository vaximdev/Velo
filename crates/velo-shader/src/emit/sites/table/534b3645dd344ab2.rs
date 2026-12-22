// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 534b3645dd344ab2 (wave32, 32-bit node tests: the top level walked by the whole
// wave together, the bottom level per lane), the sun shadows of the far cascade alone. The far
// walks of the HQ_Tiled entry (fb51) without its near walks and their continuations, with their
// own registers and offsets: three sections (the view at table +0x20 loaded at 0x1a50, 0xbd7c,
// 0x1600c), each of four far walks, two of one register allocation and two of another. Each walk
// is the template's far walk: mask 0xa0; flags 0x204 (ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES)
// or'd with 32 or 16 and 0x80 or 0 made per lane before the walk (v_cndmask_b32 .., 32, 16, then
// or'd with a v_cndmask_b32 .., 0x80, 0), which the walk reads as D3D's cull (bits 4-5) and
// CULL_NON_OPAQUE; a candidate body for a non-opaque candidate (the alpha test: a texel of the
// material's mask at the hit against a record's threshold); the end of the walk at the first
// commit, opaque or by the body. After each walk the code reads the committed instance's
// contribution and the triangle's geometry and primitive through the pointers that walk leaves,
// before another walk writes them: each walk is alone (no `Site::group`). Each walk counts its
// passes from 0 and leaves at the cap 0xffff; the code after X takes a count past 0xfffe as
// shadowed. The body's material index goes through v_readfirstlane and scalar loads (the
// instance's node pointer and node offset in scalars: `Body::scalars`), so each body runs once per
// candidate instance (`Range::waterfall`).
Entry {
    hash: 0x534b_3645_dd34_4ab2,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1a50); the root pointer loaded at
        // 0x1de8 from header +48. Entered at 0x1eb0, the loop head; leaves to 0x2dc0. Top-level
        // node test at 0x1f08, bottom-level at 0x2664: t max v34, origin v40 v41 v42, direction
        // v29 v32 v33. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 | v26
        // (0x1e3c), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0x292c) and t < t max. The body runs from 0x2970 to the compare at 0x2bb4 (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s47, a scalar). v43 counts passes from 0 (cap compare at 0x2ce4).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1eb0,
            exit: 0x2dc0,
            test: 0x1f08,
            bottom: Some(0x2664),
            ray: [34, 40, 41, 42, 29, 32, 33],
            view: 0x1a50,
            roots: &[0x1de8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0x292c },
            outputs: &[
                (35, Meaning::Hit),
                (37, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x2e54, Field::Contribution),
                (0x2e80, Field::Base),
                (0x2eb0, Field::Geometry),
                (0x2ee4, Field::Base),
                (0x2f2c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2970,
                j: 0x2bb4,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x29a4, Field::Contribution),
                    (0x29dc, Field::Base),
                    (0x2a0c, Field::Geometry),
                    (0x2ad0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x1a50); the root pointer loaded at
        // 0x3b50 from header +48. Entered at 0x3c18, the loop head; leaves to 0x4b38. Top-level
        // node test at 0x3c70, bottom-level at 0x43dc: t max v34, origin v40 v41 v42, direction
        // v29 v32 v33. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 | v26
        // (0x3ba4), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0x46a4) and t < t max. The body runs from 0x46e8 to the compare at 0x492c (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s46, a scalar). v43 counts passes from 0 (cap compare at 0x4a5c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3c18,
            exit: 0x4b38,
            test: 0x3c70,
            bottom: Some(0x43dc),
            ray: [34, 40, 41, 42, 29, 32, 33],
            view: 0x1a50,
            roots: &[0x3b50],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0x46a4 },
            outputs: &[
                (35, Meaning::Hit),
                (38, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x4bcc, Field::Contribution),
                (0x4bf8, Field::Base),
                (0x4c28, Field::Geometry),
                (0x4c5c, Field::Base),
                (0x4ca4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x46e8,
                j: 0x492c,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x471c, Field::Contribution),
                    (0x4754, Field::Base),
                    (0x4784, Field::Geometry),
                    (0x4848, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0x1a50); the root pointer loaded at
        // 0x6e48 from header +48. Entered at 0x6f08, the loop head; leaves to 0x7de0. Top-level
        // node test at 0x6f60, bottom-level at 0x7680: t max v35, origin v46 v47 v48, direction
        // v27 v28 v30. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v25
        // (0x6e6c), the walk's cull from its bits 4-5 and the opacity cull from v25's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v42
        // <= t (0x7954) and t < t max. The body runs from 0x7998 to the compare at 0x7bdc (v68
        // all ones commits); it reads the candidate's t v64 and triangle pointer v50 (the
        // instance pointer is s53, a scalar). v38 counts passes from 0 (cap compare at 0x7d0c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x6f08,
            exit: 0x7de0,
            test: 0x6f60,
            bottom: Some(0x7680),
            ray: [35, 46, 47, 48, 27, 28, 30],
            view: 0x1a50,
            roots: &[0x6e48],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x7954 },
            outputs: &[
                (36, Meaning::Hit),
                (37, Meaning::Instance),
                (35, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (38, Meaning::Zero),
            ],
            loads: &[
                (0x7e5c, Field::Contribution),
                (0x7e88, Field::Base),
                (0x7eb8, Field::Geometry),
                (0x7eec, Field::Base),
                (0x7f34, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x7998,
                j: 0x7bdc,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0x79cc, Field::Contribution),
                    (0x7a04, Field::Base),
                    (0x7a34, Field::Geometry),
                    (0x7af8, Field::InstanceId),
                ],
                scalars: &[(32, Meaning::Offset), (33, Meaning::Offset), (53, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0x1a50); the root pointer loaded at
        // 0x8ad8 from header +48. Entered at 0x8b98, the loop head; leaves to 0x9a80. Top-level
        // node test at 0x8bf0, bottom-level at 0x9320: t max v35, origin v46 v47 v48, direction
        // v27 v28 v30. Mask: +48 against 0xa0000000. Flags per lane: v40 = 0x204 | v25
        // (0x8b20), the walk's cull from its bits 4-5 and the opacity cull from v25's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v41
        // <= t (0x95f4) and t < t max. The body runs from 0x9638 to the compare at 0x987c (v68
        // all ones commits); it reads the candidate's t v64 and triangle pointer v50 (the
        // instance pointer is s41, a scalar). v38 counts passes from 0 (cap compare at 0x99ac).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x8b98,
            exit: 0x9a80,
            test: 0x8bf0,
            bottom: Some(0x9320),
            ray: [35, 46, 47, 48, 27, 28, 30],
            view: 0x1a50,
            roots: &[0x8ad8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(40),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 41, test: 0x95f4 },
            outputs: &[
                (36, Meaning::Hit),
                (42, Meaning::Instance),
                (35, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (38, Meaning::Zero),
            ],
            loads: &[
                (0x9afc, Field::Contribution),
                (0x9b28, Field::Base),
                (0x9b58, Field::Geometry),
                (0x9b8c, Field::Base),
                (0x9bd4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x9638,
                j: 0x987c,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0x966c, Field::Contribution),
                    (0x96a4, Field::Base),
                    (0x96d4, Field::Geometry),
                    (0x9798, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (41, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 4, far: view at table +0x20 (loaded at 0xbd7c); the root pointer loaded at
        // 0xc114 from header +48. Entered at 0xc1d8, the loop head; leaves to 0xd0e8. Top-level
        // node test at 0xc230, bottom-level at 0xc98c: t max v34, origin v40 v41 v42, direction
        // v32 v33 v29. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 | v26
        // (0xc168), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0xcc54) and t < t max. The body runs from 0xcc98 to the compare at 0xcedc (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s47, a scalar). v43 counts passes from 0 (cap compare at 0xd00c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xc1d8,
            exit: 0xd0e8,
            test: 0xc230,
            bottom: Some(0xc98c),
            ray: [34, 40, 41, 42, 32, 33, 29],
            view: 0xbd7c,
            roots: &[0xc114],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0xcc54 },
            outputs: &[
                (35, Meaning::Hit),
                (36, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xd17c, Field::Contribution),
                (0xd1a8, Field::Base),
                (0xd1d8, Field::Geometry),
                (0xd20c, Field::Base),
                (0xd254, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xcc98,
                j: 0xcedc,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0xcccc, Field::Contribution),
                    (0xcd04, Field::Base),
                    (0xcd34, Field::Geometry),
                    (0xcdf8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 5, far: view at table +0x20 (loaded at 0xbd7c); the root pointer loaded at
        // 0xde78 from header +48. Entered at 0xdf40, the loop head; leaves to 0xee50. Top-level
        // node test at 0xdf98, bottom-level at 0xe6f4: t max v34, origin v40 v41 v42, direction
        // v32 v33 v29. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 | v26
        // (0xdecc), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0xe9bc) and t < t max. The body runs from 0xea00 to the compare at 0xec44 (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s46, a scalar). v43 counts passes from 0 (cap compare at 0xed74).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xdf40,
            exit: 0xee50,
            test: 0xdf98,
            bottom: Some(0xe6f4),
            ray: [34, 40, 41, 42, 32, 33, 29],
            view: 0xbd7c,
            roots: &[0xde78],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0xe9bc },
            outputs: &[
                (35, Meaning::Hit),
                (38, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xeee4, Field::Contribution),
                (0xef10, Field::Base),
                (0xef40, Field::Geometry),
                (0xef74, Field::Base),
                (0xefbc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xea00,
                j: 0xec44,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0xea34, Field::Contribution),
                    (0xea6c, Field::Base),
                    (0xea9c, Field::Geometry),
                    (0xeb60, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 6, far: view at table +0x20 (loaded at 0xbd7c); the root pointer loaded at
        // 0x1115c from header +48. Entered at 0x11220, the loop head; leaves to 0x120f8.
        // Top-level node test at 0x11278, bottom-level at 0x11998: t max v35, origin v46 v47
        // v48, direction v28 v30 v27. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204
        // | v25 (0x11174), the walk's cull from its bits 4-5 and the opacity cull from v25's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v42
        // <= t (0x11c6c) and t < t max. The body runs from 0x11cb0 to the compare at 0x11ef4
        // (v68 all ones commits); it reads the candidate's t v64 and triangle pointer v50 (the
        // instance pointer is s52, a scalar). v37 counts passes from 0 (cap compare at
        // 0x12024). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x11220,
            exit: 0x120f8,
            test: 0x11278,
            bottom: Some(0x11998),
            ray: [35, 46, 47, 48, 28, 30, 27],
            view: 0xbd7c,
            roots: &[0x1115c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x11c6c },
            outputs: &[
                (36, Meaning::Hit),
                (38, Meaning::Instance),
                (35, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (37, Meaning::Zero),
            ],
            loads: &[
                (0x12174, Field::Contribution),
                (0x121a0, Field::Base),
                (0x121d0, Field::Geometry),
                (0x12204, Field::Base),
                (0x1224c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x11cb0,
                j: 0x11ef4,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0x11ce4, Field::Contribution),
                    (0x11d1c, Field::Base),
                    (0x11d4c, Field::Geometry),
                    (0x11e10, Field::InstanceId),
                ],
                scalars: &[(32, Meaning::Offset), (33, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 7, far: view at table +0x20 (loaded at 0xbd7c); the root pointer loaded at
        // 0x12dec from header +48. Entered at 0x12eb0, the loop head; leaves to 0x13d88.
        // Top-level node test at 0x12f08, bottom-level at 0x13628: t max v35, origin v46 v47
        // v48, direction v28 v30 v27. Mask: +48 against 0xa0000000. Flags per lane: v40 = 0x204
        // | v25 (0x12e38), the walk's cull from its bits 4-5 and the opacity cull from v25's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v41
        // <= t (0x138fc) and t < t max. The body runs from 0x13940 to the compare at 0x13b84
        // (v68 all ones commits); it reads the candidate's t v64 and triangle pointer v50 (the
        // instance pointer is s41, a scalar). v37 counts passes from 0 (cap compare at
        // 0x13cb4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x12eb0,
            exit: 0x13d88,
            test: 0x12f08,
            bottom: Some(0x13628),
            ray: [35, 46, 47, 48, 28, 30, 27],
            view: 0xbd7c,
            roots: &[0x12dec],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(40),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 41, test: 0x138fc },
            outputs: &[
                (36, Meaning::Hit),
                (42, Meaning::Instance),
                (35, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (37, Meaning::Zero),
            ],
            loads: &[
                (0x13e04, Field::Contribution),
                (0x13e30, Field::Base),
                (0x13e60, Field::Geometry),
                (0x13e94, Field::Base),
                (0x13edc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x13940,
                j: 0x13b84,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0x13974, Field::Contribution),
                    (0x139ac, Field::Base),
                    (0x139dc, Field::Geometry),
                    (0x13aa0, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (41, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 8, far: view at table +0x20 (loaded at 0x1600c); the root pointer loaded at
        // 0x163a4 from header +48. Entered at 0x16468, the loop head; leaves to 0x17378.
        // Top-level node test at 0x164c0, bottom-level at 0x16c1c: t max v24, origin v14 v32
        // v33, direction v21 v22 v23. Mask: +48 against 0xa0000000. Flags per lane: v29 = 0x204
        // | v13 (0x16388), the walk's cull from its bits 4-5 and the opacity cull from v13's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v31
        // <= t (0x16ee4) and t < t max. The body runs from 0x16f28 to the compare at 0x1716c
        // (v56 all ones commits); it reads the candidate's t v52 and triangle pointer v38 (the
        // instance pointer is s49, a scalar). v30 counts passes from 0 (cap compare at
        // 0x1729c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x16468,
            exit: 0x17378,
            test: 0x164c0,
            bottom: Some(0x16c1c),
            ray: [24, 14, 32, 33, 21, 22, 23],
            view: 0x1600c,
            roots: &[0x163a4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(29),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 31, test: 0x16ee4 },
            outputs: &[
                (25, Meaning::Hit),
                (26, Meaning::Instance),
                (24, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x1740c, Field::Contribution),
                (0x17438, Field::Base),
                (0x17468, Field::Geometry),
                (0x17498, Field::Base),
                (0x174e4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x16f28,
                j: 0x1716c,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x16f5c, Field::Contribution),
                    (0x16f94, Field::Base),
                    (0x16fc4, Field::Geometry),
                    (0x17088, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (49, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 9, far: view at table +0x20 (loaded at 0x1600c); the root pointer loaded at
        // 0x18108 from header +48. Entered at 0x181d0, the loop head; leaves to 0x190e0.
        // Top-level node test at 0x18228, bottom-level at 0x18984: t max v24, origin v14 v32
        // v33, direction v21 v22 v23. Mask: +48 against 0xa0000000. Flags per lane: v29 = 0x204
        // | v13 (0x18118), the walk's cull from its bits 4-5 and the opacity cull from v13's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v31
        // <= t (0x18c4c) and t < t max. The body runs from 0x18c90 to the compare at 0x18ed4
        // (v56 all ones commits); it reads the candidate's t v52 and triangle pointer v38 (the
        // instance pointer is s48, a scalar). v30 counts passes from 0 (cap compare at
        // 0x19004). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x181d0,
            exit: 0x190e0,
            test: 0x18228,
            bottom: Some(0x18984),
            ray: [24, 14, 32, 33, 21, 22, 23],
            view: 0x1600c,
            roots: &[0x18108],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(29),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 31, test: 0x18c4c },
            outputs: &[
                (25, Meaning::Hit),
                (26, Meaning::Instance),
                (24, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x19174, Field::Contribution),
                (0x191a0, Field::Base),
                (0x191d0, Field::Geometry),
                (0x19200, Field::Base),
                (0x1924c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x18c90,
                j: 0x18ed4,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x18cc4, Field::Contribution),
                    (0x18cfc, Field::Base),
                    (0x18d2c, Field::Geometry),
                    (0x18df0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (48, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 10, far: view at table +0x20 (loaded at 0x1600c); the root pointer loaded at
        // 0x1b3e4 from header +48. Entered at 0x1b4a8, the loop head; leaves to 0x1c380.
        // Top-level node test at 0x1b500, bottom-level at 0x1bc20: t max v15, origin v7 v19
        // v33, direction v8 v9 v10. Mask: +48 against 0xa0000000. Flags per lane: v28 = 0x204 |
        // v6 (0x1b404), the walk's cull from its bits 4-5 and the opacity cull from v6's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v29
        // <= t (0x1bef4) and t < t max. The body runs from 0x1bf38 to the compare at 0x1c17c
        // (v53 all ones commits); it reads the candidate's t v49 and triangle pointer v35 (the
        // instance pointer is s48, a scalar). v24 counts passes from 0 (cap compare at
        // 0x1c2ac). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1b4a8,
            exit: 0x1c380,
            test: 0x1b500,
            bottom: Some(0x1bc20),
            ray: [15, 7, 19, 33, 8, 9, 10],
            view: 0x1600c,
            roots: &[0x1b3e4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x1bef4 },
            outputs: &[
                (20, Meaning::Hit),
                (25, Meaning::Instance),
                (15, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (24, Meaning::Zero),
            ],
            loads: &[
                (0x1c3fc, Field::Contribution),
                (0x1c428, Field::Base),
                (0x1c458, Field::Geometry),
                (0x1c488, Field::Base),
                (0x1c4d4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1bf38,
                j: 0x1c17c,
                decision: 53,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(49, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0x1bf6c, Field::Contribution),
                    (0x1bfa4, Field::Base),
                    (0x1bfd4, Field::Geometry),
                    (0x1c098, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (48, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 11, far: view at table +0x20 (loaded at 0x1600c); the root pointer loaded at
        // 0x1d080 from header +48. Entered at 0x1d140, the loop head; leaves to 0x1e018.
        // Top-level node test at 0x1d198, bottom-level at 0x1d8b8: t max v15, origin v7 v19
        // v33, direction v8 v9 v10. Mask: +48 against 0xa0000000. Flags per lane: v28 = 0x204 |
        // v6 (0x1d0a4), the walk's cull from its bits 4-5 and the opacity cull from v6's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v29
        // <= t (0x1db8c) and t < t max. The body runs from 0x1dbd0 to the compare at 0x1de14
        // (v53 all ones commits); it reads the candidate's t v49 and triangle pointer v35 (the
        // instance pointer is s44, a scalar). v24 counts passes from 0 (cap compare at
        // 0x1df44). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1d140,
            exit: 0x1e018,
            test: 0x1d198,
            bottom: Some(0x1d8b8),
            ray: [15, 7, 19, 33, 8, 9, 10],
            view: 0x1600c,
            roots: &[0x1d080],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x1db8c },
            outputs: &[
                (20, Meaning::Hit),
                (27, Meaning::Instance),
                (15, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (24, Meaning::Zero),
            ],
            loads: &[
                (0x1e094, Field::Contribution),
                (0x1e0c0, Field::Base),
                (0x1e0f0, Field::Geometry),
                (0x1e120, Field::Base),
                (0x1e16c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1dbd0,
                j: 0x1de14,
                decision: 53,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(49, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0x1dc04, Field::Contribution),
                    (0x1dc3c, Field::Base),
                    (0x1dc6c, Field::Geometry),
                    (0x1dd30, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (44, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
