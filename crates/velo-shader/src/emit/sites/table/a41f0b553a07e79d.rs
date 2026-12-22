// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// a41f0b553a07e79d (wave32, 32-bit node tests: the top level
// walked by the whole wave together, the bottom level per lane), the sun shadows of the far
// cascade alone. The far walks of the OneOver2RPP_Tiled entry (ffd9) without its near walks and
// their continuations, with their own registers and offsets: three sections (the view at table
// +0x20 loaded at 0x1b54, 0xcf5c, 0x182a8), each of four far walks, two of one register allocation
// and two of another. Each walk is the template's far walk: mask 0xa0; flags 0x204 (ACCEPT_FIRST |
// SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane before the walk
// (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which the walk reads as
// D3D's cull (bits 4-5) and CULL_NON_OPAQUE; a candidate body for a non-opaque candidate (the
// alpha test: a texel of the material's mask at the hit against a record's threshold); the end of
// the walk at the first commit, opaque or by the body. After each walk the code reads the
// committed instance's contribution and the triangle's geometry and primitive through the pointers
// that walk leaves, before another walk writes them: each walk is alone (no `Site::group`). Each
// walk counts its passes from 0 and leaves at the cap 0xffff; the code after X takes a count past
// 0xfffe as shadowed. The body's material index goes through v_readfirstlane and scalar loads (the
// instance's node pointer and node offset in scalars: `Body::scalars`), so each body runs once per
// candidate instance (`Range::waterfall`).
Entry {
    hash: 0xa41f_0b55_3a07_e79d,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1b54); the root pointer loaded at
        // 0x1ee8 from header +48. Entered at 0x1fb0, the loop head; leaves to 0x2ec0. Top-level
        // node test at 0x2008, bottom-level at 0x2760: t max v33, origin v40 v41 v42, direction
        // v31 v32 v29. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 | v26
        // (0x1ef8), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0x2a2c) and t < t max. The body runs from 0x2a70 to the compare at 0x2cb4 (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s46, a scalar). v43 counts passes from 0 (cap compare at 0x2de4).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1fb0,
            exit: 0x2ec0,
            test: 0x2008,
            bottom: Some(0x2760),
            ray: [33, 40, 41, 42, 31, 32, 29],
            view: 0x1b54,
            roots: &[0x1ee8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0x2a2c },
            outputs: &[
                (34, Meaning::Hit),
                (35, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x2f54, Field::Contribution),
                (0x2f80, Field::Base),
                (0x2fb0, Field::Geometry),
                (0x2fe4, Field::Base),
                (0x302c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2a70,
                j: 0x2cb4,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x2aa4, Field::Contribution),
                    (0x2adc, Field::Base),
                    (0x2b0c, Field::Geometry),
                    (0x2bd0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x1b54); the root pointer loaded at
        // 0x3c68 from header +48. Entered at 0x3d30, the loop head; leaves to 0x4c50. Top-level
        // node test at 0x3d88, bottom-level at 0x44f4: t max v33, origin v40 v41 v42, direction
        // v31 v32 v29. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 | v26
        // (0x3c44), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0x47bc) and t < t max. The body runs from 0x4800 to the compare at 0x4a44 (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s47, a scalar). v43 counts passes from 0 (cap compare at 0x4b74).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3d30,
            exit: 0x4c50,
            test: 0x3d88,
            bottom: Some(0x44f4),
            ray: [33, 40, 41, 42, 31, 32, 29],
            view: 0x1b54,
            roots: &[0x3c68],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0x47bc },
            outputs: &[
                (34, Meaning::Hit),
                (35, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x4ce4, Field::Contribution),
                (0x4d10, Field::Base),
                (0x4d40, Field::Geometry),
                (0x4d74, Field::Base),
                (0x4dbc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4800,
                j: 0x4a44,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x4834, Field::Contribution),
                    (0x486c, Field::Base),
                    (0x489c, Field::Geometry),
                    (0x4960, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0x1b54); the root pointer loaded at
        // 0x6f68 from header +48. Entered at 0x7030, the loop head; leaves to 0x7f30. Top-level
        // node test at 0x7088, bottom-level at 0x77dc: t max v41, origin v52 v53 v54, direction
        // v40 v36 v39. Mask: +48 against 0xa0000000. Flags per lane: v47 = 0x204 | v28
        // (0x6f88), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0x7aa4) and t < t max. The body runs from 0x7ae8 to the compare at 0x7d2c (v74
        // all ones commits); it reads the candidate's t v70 and triangle pointer v56 (the
        // instance pointer is s62, a scalar). v43 counts passes from 0 (cap compare at 0x7e5c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x7030,
            exit: 0x7f30,
            test: 0x7088,
            bottom: Some(0x77dc),
            ray: [41, 52, 53, 54, 40, 36, 39],
            view: 0x1b54,
            roots: &[0x6f68],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(47),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x7aa4 },
            outputs: &[
                (42, Meaning::Hit),
                (45, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x7fc4, Field::Contribution),
                (0x7ff0, Field::Base),
                (0x8020, Field::Geometry),
                (0x8054, Field::Base),
                (0x809c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x7ae8,
                j: 0x7d2c,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x7b1c, Field::Contribution),
                    (0x7b54, Field::Base),
                    (0x7b84, Field::Geometry),
                    (0x7c48, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0x1b54); the root pointer loaded at
        // 0x8c44 from header +48. Entered at 0x8d10, the loop head; leaves to 0x9bf8. Top-level
        // node test at 0x8d68, bottom-level at 0x9498: t max v41, origin v52 v53 v54, direction
        // v40 v36 v39. Mask: +48 against 0xa0000000. Flags per lane: v47 = 0x204 | v28
        // (0x8c64), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0x976c) and t < t max. The body runs from 0x97b0 to the compare at 0x99f4 (v74
        // all ones commits); it reads the candidate's t v70 and triangle pointer v56 (the
        // instance pointer is s47, a scalar). v43 counts passes from 0 (cap compare at 0x9b24).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x8d10,
            exit: 0x9bf8,
            test: 0x8d68,
            bottom: Some(0x9498),
            ray: [41, 52, 53, 54, 40, 36, 39],
            view: 0x1b54,
            roots: &[0x8c44],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(47),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x976c },
            outputs: &[
                (42, Meaning::Hit),
                (44, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x9c8c, Field::Contribution),
                (0x9cb8, Field::Base),
                (0x9ce8, Field::Geometry),
                (0x9d18, Field::Base),
                (0x9d64, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x97b0,
                j: 0x99f4,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x97e4, Field::Contribution),
                    (0x981c, Field::Base),
                    (0x984c, Field::Geometry),
                    (0x9910, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 4, far: view at table +0x20 (loaded at 0xcf5c); the root pointer loaded at
        // 0xd2f0 from header +48. Entered at 0xd3b8, the loop head; leaves to 0xe2c8. Top-level
        // node test at 0xd410, bottom-level at 0xdb68: t max v33, origin v40 v41 v42, direction
        // v29 v31 v32. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 | v26
        // (0xd300), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0xde34) and t < t max. The body runs from 0xde78 to the compare at 0xe0bc (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s46, a scalar). v43 counts passes from 0 (cap compare at 0xe1ec).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xd3b8,
            exit: 0xe2c8,
            test: 0xd410,
            bottom: Some(0xdb68),
            ray: [33, 40, 41, 42, 29, 31, 32],
            view: 0xcf5c,
            roots: &[0xd2f0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0xde34 },
            outputs: &[
                (34, Meaning::Hit),
                (37, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xe35c, Field::Contribution),
                (0xe388, Field::Base),
                (0xe3b8, Field::Geometry),
                (0xe3ec, Field::Base),
                (0xe434, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xde78,
                j: 0xe0bc,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0xdeac, Field::Contribution),
                    (0xdee4, Field::Base),
                    (0xdf14, Field::Geometry),
                    (0xdfd8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 5, far: view at table +0x20 (loaded at 0xcf5c); the root pointer loaded at
        // 0xf060 from header +48. Entered at 0xf128, the loop head; leaves to 0x10038.
        // Top-level node test at 0xf180, bottom-level at 0xf8dc: t max v33, origin v40 v41 v42,
        // direction v29 v31 v32. Mask: +48 against 0xa0000000. Flags per lane: v39 = 0x204 |
        // v26 (0xf03c), the walk's cull from its bits 4-5 and the opacity cull from v26's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v44
        // <= t (0xfba4) and t < t max. The body runs from 0xfbe8 to the compare at 0xfe2c (v67
        // all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s47, a scalar). v43 counts passes from 0 (cap compare at 0xff5c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xf128,
            exit: 0x10038,
            test: 0xf180,
            bottom: Some(0xf8dc),
            ray: [33, 40, 41, 42, 29, 31, 32],
            view: 0xcf5c,
            roots: &[0xf060],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(39),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 44, test: 0xfba4 },
            outputs: &[
                (34, Meaning::Hit),
                (35, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x100cc, Field::Contribution),
                (0x100f8, Field::Base),
                (0x10128, Field::Geometry),
                (0x1015c, Field::Base),
                (0x101a4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xfbe8,
                j: 0xfe2c,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0xfc1c, Field::Contribution),
                    (0xfc54, Field::Base),
                    (0xfc84, Field::Geometry),
                    (0xfd48, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 6, far: view at table +0x20 (loaded at 0xcf5c); the root pointer loaded at
        // 0x1234c from header +48. Entered at 0x12418, the loop head; leaves to 0x13318.
        // Top-level node test at 0x12470, bottom-level at 0x12bc4: t max v41, origin v52 v53
        // v54, direction v36 v39 v40. Mask: +48 against 0xa0000000. Flags per lane: v47 = 0x204
        // | v28 (0x1236c), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0x12e8c) and t < t max. The body runs from 0x12ed0 to the compare at 0x13114
        // (v74 all ones commits); it reads the candidate's t v70 and triangle pointer v56 (the
        // instance pointer is s57, a scalar). v43 counts passes from 0 (cap compare at
        // 0x13244). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x12418,
            exit: 0x13318,
            test: 0x12470,
            bottom: Some(0x12bc4),
            ray: [41, 52, 53, 54, 36, 39, 40],
            view: 0xcf5c,
            roots: &[0x1234c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(47),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x12e8c },
            outputs: &[
                (42, Meaning::Hit),
                (45, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x133ac, Field::Contribution),
                (0x133d8, Field::Base),
                (0x13408, Field::Geometry),
                (0x1343c, Field::Base),
                (0x13484, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x12ed0,
                j: 0x13114,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x12f04, Field::Contribution),
                    (0x12f3c, Field::Base),
                    (0x12f6c, Field::Geometry),
                    (0x13030, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (57, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 7, far: view at table +0x20 (loaded at 0xcf5c); the root pointer loaded at
        // 0x1402c from header +48. Entered at 0x140f8, the loop head; leaves to 0x14fd0.
        // Top-level node test at 0x14150, bottom-level at 0x14870: t max v41, origin v52 v53
        // v54, direction v36 v39 v40. Mask: +48 against 0xa0000000. Flags per lane: v47 = 0x204
        // | v28 (0x1404c), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0x14b44) and t < t max. The body runs from 0x14b88 to the compare at 0x14dcc
        // (v74 all ones commits); it reads the candidate's t v70 and triangle pointer v56 (the
        // instance pointer is s47, a scalar). v43 counts passes from 0 (cap compare at
        // 0x14efc). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x140f8,
            exit: 0x14fd0,
            test: 0x14150,
            bottom: Some(0x14870),
            ray: [41, 52, 53, 54, 36, 39, 40],
            view: 0xcf5c,
            roots: &[0x1402c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(47),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x14b44 },
            outputs: &[
                (42, Meaning::Hit),
                (44, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x15064, Field::Contribution),
                (0x15090, Field::Base),
                (0x150c0, Field::Geometry),
                (0x150f0, Field::Base),
                (0x1513c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x14b88,
                j: 0x14dcc,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x14bbc, Field::Contribution),
                    (0x14bf4, Field::Base),
                    (0x14c24, Field::Geometry),
                    (0x14ce8, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 8, far: view at table +0x20 (loaded at 0x182a8); the root pointer loaded at
        // 0x1863c from header +48. Entered at 0x18700, the loop head; leaves to 0x19610.
        // Top-level node test at 0x18758, bottom-level at 0x18eb0: t max v22, origin v29 v30
        // v31, direction v18 v20 v21. Mask: +48 against 0xa0000000. Flags per lane: v28 = 0x204
        // | v15 (0x1864c), the walk's cull from its bits 4-5 and the opacity cull from v15's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v33
        // <= t (0x1917c) and t < t max. The body runs from 0x191c0 to the compare at 0x19404
        // (v56 all ones commits); it reads the candidate's t v52 and triangle pointer v38 (the
        // instance pointer is s46, a scalar). v32 counts passes from 0 (cap compare at
        // 0x19534). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x18700,
            exit: 0x19610,
            test: 0x18758,
            bottom: Some(0x18eb0),
            ray: [22, 29, 30, 31, 18, 20, 21],
            view: 0x182a8,
            roots: &[0x1863c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 33, test: 0x1917c },
            outputs: &[
                (23, Meaning::Hit),
                (27, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x196a4, Field::Contribution),
                (0x196d0, Field::Base),
                (0x19700, Field::Geometry),
                (0x19734, Field::Base),
                (0x1977c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x191c0,
                j: 0x19404,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x191f4, Field::Contribution),
                    (0x1922c, Field::Base),
                    (0x1925c, Field::Geometry),
                    (0x19320, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 9, far: view at table +0x20 (loaded at 0x182a8); the root pointer loaded at
        // 0x1a3a8 from header +48. Entered at 0x1a470, the loop head; leaves to 0x1b380.
        // Top-level node test at 0x1a4c8, bottom-level at 0x1ac24: t max v22, origin v29 v30
        // v31, direction v18 v20 v21. Mask: +48 against 0xa0000000. Flags per lane: v28 = 0x204
        // | v15 (0x1a384), the walk's cull from its bits 4-5 and the opacity cull from v15's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v33
        // <= t (0x1aeec) and t < t max. The body runs from 0x1af30 to the compare at 0x1b174
        // (v56 all ones commits); it reads the candidate's t v52 and triangle pointer v38 (the
        // instance pointer is s47, a scalar). v32 counts passes from 0 (cap compare at
        // 0x1b2a4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1a470,
            exit: 0x1b380,
            test: 0x1a4c8,
            bottom: Some(0x1ac24),
            ray: [22, 29, 30, 31, 18, 20, 21],
            view: 0x182a8,
            roots: &[0x1a3a8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 33, test: 0x1aeec },
            outputs: &[
                (23, Meaning::Hit),
                (26, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x1b414, Field::Contribution),
                (0x1b440, Field::Base),
                (0x1b470, Field::Geometry),
                (0x1b4a4, Field::Base),
                (0x1b4ec, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1af30,
                j: 0x1b174,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x1af64, Field::Contribution),
                    (0x1af9c, Field::Base),
                    (0x1afcc, Field::Geometry),
                    (0x1b090, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 10, far: view at table +0x20 (loaded at 0x182a8); the root pointer loaded at
        // 0x1d6a0 from header +48. Entered at 0x1d760, the loop head; leaves to 0x1e660.
        // Top-level node test at 0x1d7b8, bottom-level at 0x1df0c: t max v30, origin v41 v42
        // v43, direction v29 v25 v28. Mask: +48 against 0xa0000000. Flags per lane: v36 = 0x204
        // | v17 (0x1d6b8), the walk's cull from its bits 4-5 and the opacity cull from v17's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v37
        // <= t (0x1e1d4) and t < t max. The body runs from 0x1e218 to the compare at 0x1e45c
        // (v63 all ones commits); it reads the candidate's t v59 and triangle pointer v45 (the
        // instance pointer is s50, a scalar). v32 counts passes from 0 (cap compare at
        // 0x1e58c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1d760,
            exit: 0x1e660,
            test: 0x1d7b8,
            bottom: Some(0x1df0c),
            ray: [30, 41, 42, 43, 29, 25, 28],
            view: 0x182a8,
            roots: &[0x1d6a0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(36),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 37, test: 0x1e1d4 },
            outputs: &[
                (31, Meaning::Hit),
                (33, Meaning::Instance),
                (30, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x1e6f4, Field::Contribution),
                (0x1e720, Field::Base),
                (0x1e750, Field::Geometry),
                (0x1e780, Field::Base),
                (0x1e7cc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1e218,
                j: 0x1e45c,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x1e24c, Field::Contribution),
                    (0x1e284, Field::Base),
                    (0x1e2b4, Field::Geometry),
                    (0x1e378, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 11, far: view at table +0x20 (loaded at 0x182a8); the root pointer loaded at
        // 0x1f37c from header +48. Entered at 0x1f440, the loop head; leaves to 0x20318.
        // Top-level node test at 0x1f498, bottom-level at 0x1fbb8: t max v30, origin v41 v42
        // v43, direction v29 v25 v28. Mask: +48 against 0xa0000000. Flags per lane: v36 = 0x204
        // | v17 (0x1f394), the walk's cull from its bits 4-5 and the opacity cull from v17's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v37
        // <= t (0x1fe8c) and t < t max. The body runs from 0x1fed0 to the compare at 0x20114
        // (v63 all ones commits); it reads the candidate's t v59 and triangle pointer v45 (the
        // instance pointer is s41, a scalar). v32 counts passes from 0 (cap compare at
        // 0x20244). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1f440,
            exit: 0x20318,
            test: 0x1f498,
            bottom: Some(0x1fbb8),
            ray: [30, 41, 42, 43, 29, 25, 28],
            view: 0x182a8,
            roots: &[0x1f37c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(36),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 37, test: 0x1fe8c },
            outputs: &[
                (31, Meaning::Hit),
                (33, Meaning::Instance),
                (30, Meaning::CommittedTOrEntry),
                (16, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x203ac, Field::Contribution),
                (0x203d8, Field::Base),
                (0x20408, Field::Geometry),
                (0x20438, Field::Base),
                (0x20484, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1fed0,
                j: 0x20114,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x1ff04, Field::Contribution),
                    (0x1ff3c, Field::Base),
                    (0x1ff6c, Field::Geometry),
                    (0x20030, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (41, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
