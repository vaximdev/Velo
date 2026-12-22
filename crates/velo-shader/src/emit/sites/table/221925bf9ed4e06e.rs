// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 221925bf9ed4e06e (wave32, 32-bit node tests: the top level
// walked by the whole wave together, the bottom level per lane), the sun shadows of the far
// cascade alone. The far walks of the OneOver8RPP_Tiled entry (7ec1) without its near walks and
// their continuations, with their own registers and offsets: six far walks (sites 0 to 3 of one
// register allocation but t max's register, 4 and 5 of another), each of the view at table +0x20
// loaded just before it (at 0x1de8, 0x3ac4, 0xb23c, 0xcef4, 0x14678, 0x1639c). Each walk is the
// template's far walk: mask 0xa0; flags 0x204 (ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES) or'd
// with 32 or 16 and 0x80 or 0 made per lane before the walk (v_cndmask_b32 .., 32, 16, then or'd
// with a v_cndmask_b32 .., 0x80, 0), which the walk reads as D3D's cull (bits 4-5) and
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
    hash: 0x2219_25bf_9ed4_e06e,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1de8); the root pointer loaded at
        // 0x1ea0 from header +48. Entered at 0x1f20, the loop head; leaves to 0x2df8. Top-level
        // node test at 0x1f78, bottom-level at 0x26cc: t max v45, origin v43 v52 v53, direction
        // v42 v40 v41. Mask: +48 against 0xa0000000. Flags per lane: v49 = 0x204 | v38
        // (0x1e28), the walk's cull from its bits 4-5 and the opacity cull from v38's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0x2994) and t < t max. The body runs from 0x29d8 to the compare at 0x2bec (v78
        // all ones commits); it reads the candidate's t v74 and triangle pointer v60 (the
        // instance pointer is s78, a scalar). v51 counts passes from 0 (cap compare at 0x2d1c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1f20,
            exit: 0x2df8,
            test: 0x1f78,
            bottom: Some(0x26cc),
            ray: [45, 43, 52, 53, 42, 40, 41],
            view: 0x1de8,
            roots: &[0x1ea0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(49),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x2994 },
            outputs: &[
                (47, Meaning::Hit),
                (50, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (46, Meaning::BaryI),
                (44, Meaning::BaryJ),
                (51, Meaning::Zero),
            ],
            loads: &[
                (0x2e8c, Field::Contribution),
                (0x2eb8, Field::Base),
                (0x2ee8, Field::Geometry),
                (0x2f1c, Field::Base),
                (0x2f64, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x29d8,
                j: 0x2bec,
                decision: 78,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(74, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0x2a0c, Field::Contribution),
                    (0x2a44, Field::Base),
                    (0x2a74, Field::Geometry),
                    (0x2b08, Field::InstanceId),
                ],
                scalars: &[(36, Meaning::Offset), (37, Meaning::Offset), (78, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x3ac4); the root pointer loaded at
        // 0x3b7c from header +48. Entered at 0x3bf8, the loop head; leaves to 0x4b08. Top-level
        // node test at 0x3c50, bottom-level at 0x43b4: t max v45, origin v43 v52 v53, direction
        // v42 v40 v41. Mask: +48 against 0xa0000000. Flags per lane: v49 = 0x204 | v38
        // (0x3b04), the walk's cull from its bits 4-5 and the opacity cull from v38's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0x467c) and t < t max. The body runs from 0x46c0 to the compare at 0x48fc (v78
        // all ones commits); it reads the candidate's t v74 and triangle pointer v60 (the
        // instance pointer is s41, a scalar). v51 counts passes from 0 (cap compare at 0x4a2c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3bf8,
            exit: 0x4b08,
            test: 0x3c50,
            bottom: Some(0x43b4),
            ray: [45, 43, 52, 53, 42, 40, 41],
            view: 0x3ac4,
            roots: &[0x3b7c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(49),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x467c },
            outputs: &[
                (47, Meaning::Hit),
                (50, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (46, Meaning::BaryI),
                (44, Meaning::BaryJ),
                (51, Meaning::Zero),
            ],
            loads: &[
                (0x4b9c, Field::Contribution),
                (0x4bc8, Field::Base),
                (0x4bf8, Field::Geometry),
                (0x4c2c, Field::Base),
                (0x4c74, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x46c0,
                j: 0x48fc,
                decision: 78,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(74, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0x46f4, Field::Contribution),
                    (0x472c, Field::Base),
                    (0x475c, Field::Geometry),
                    (0x4820, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (41, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0xb23c); the root pointer loaded at
        // 0xb2f4 from header +48. Entered at 0xb378, the loop head; leaves to 0xc228. Top-level
        // node test at 0xb3d0, bottom-level at 0xbaf0: t max v45, origin v42 v52 v53, direction
        // v40 v41 v43. Mask: +48 against 0xa0000000. Flags per lane: v49 = 0x204 | v38
        // (0xb27c), the walk's cull from its bits 4-5 and the opacity cull from v38's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0xbdc4) and t < t max. The body runs from 0xbe08 to the compare at 0xc01c (v78
        // all ones commits); it reads the candidate's t v74 and triangle pointer v60 (the
        // instance pointer is s69, a scalar). v51 counts passes from 0 (cap compare at 0xc14c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xb378,
            exit: 0xc228,
            test: 0xb3d0,
            bottom: Some(0xbaf0),
            ray: [45, 42, 52, 53, 40, 41, 43],
            view: 0xb23c,
            roots: &[0xb2f4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(49),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0xbdc4 },
            outputs: &[
                (47, Meaning::Hit),
                (50, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (46, Meaning::BaryI),
                (44, Meaning::BaryJ),
                (51, Meaning::Zero),
            ],
            loads: &[
                (0xc2bc, Field::Contribution),
                (0xc2e8, Field::Base),
                (0xc318, Field::Geometry),
                (0xc34c, Field::Base),
                (0xc394, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xbe08,
                j: 0xc01c,
                decision: 78,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(74, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0xbe3c, Field::Contribution),
                    (0xbe74, Field::Base),
                    (0xbea4, Field::Geometry),
                    (0xbf38, Field::InstanceId),
                ],
                scalars: &[(40, Meaning::Offset), (41, Meaning::Offset), (69, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0xcef4); the root pointer loaded at
        // 0xcfac from header +48. Entered at 0xd028, the loop head; leaves to 0xdf28. Top-level
        // node test at 0xd080, bottom-level at 0xd7d4: t max v45, origin v42 v52 v53, direction
        // v40 v41 v43. Mask: +48 against 0xa0000000. Flags per lane: v49 = 0x204 | v38
        // (0xcf34), the walk's cull from its bits 4-5 and the opacity cull from v38's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v48
        // <= t (0xda9c) and t < t max. The body runs from 0xdae0 to the compare at 0xdd1c (v78
        // all ones commits); it reads the candidate's t v74 and triangle pointer v60 (the
        // instance pointer is s41, a scalar). v51 counts passes from 0 (cap compare at 0xde4c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xd028,
            exit: 0xdf28,
            test: 0xd080,
            bottom: Some(0xd7d4),
            ray: [45, 42, 52, 53, 40, 41, 43],
            view: 0xcef4,
            roots: &[0xcfac],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(49),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0xda9c },
            outputs: &[
                (47, Meaning::Hit),
                (50, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (46, Meaning::BaryI),
                (44, Meaning::BaryJ),
                (51, Meaning::Zero),
            ],
            loads: &[
                (0xdfbc, Field::Contribution),
                (0xdfe8, Field::Base),
                (0xe018, Field::Geometry),
                (0xe04c, Field::Base),
                (0xe094, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xdae0,
                j: 0xdd1c,
                decision: 78,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(74, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0xdb14, Field::Contribution),
                    (0xdb4c, Field::Base),
                    (0xdb7c, Field::Geometry),
                    (0xdc40, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (41, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 4, far: view at table +0x20 (loaded at 0x14678); the root pointer loaded at
        // 0x14730 from header +48. Entered at 0x147b0, the loop head; leaves to 0x156b0.
        // Top-level node test at 0x14808, bottom-level at 0x14f5c: t max v34, origin v32 v41
        // v42, direction v29 v30 v31. Mask: +48 against 0xa0000000. Flags per lane: v38 = 0x204
        // | v7 (0x146b8), the walk's cull from its bits 4-5 and the opacity cull from v7's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v37
        // <= t (0x15224) and t < t max. The body runs from 0x15268 to the compare at 0x154a4
        // (v67 all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s46, a scalar). v40 counts passes from 0 (cap compare at
        // 0x155d4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x147b0,
            exit: 0x156b0,
            test: 0x14808,
            bottom: Some(0x14f5c),
            ray: [34, 32, 41, 42, 29, 30, 31],
            view: 0x14678,
            roots: &[0x14730],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(38),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 37, test: 0x15224 },
            outputs: &[
                (36, Meaning::Hit),
                (39, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (35, Meaning::BaryI),
                (33, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x15744, Field::Contribution),
                (0x15770, Field::Base),
                (0x157a0, Field::Geometry),
                (0x157d4, Field::Base),
                (0x1581c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x15268,
                j: 0x154a4,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x1529c, Field::Contribution),
                    (0x152d4, Field::Base),
                    (0x15304, Field::Geometry),
                    (0x153c8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 5, far: view at table +0x20 (loaded at 0x1639c); the root pointer loaded at
        // 0x1645c from header +48. Entered at 0x164d0, the loop head; leaves to 0x173a8.
        // Top-level node test at 0x16528, bottom-level at 0x16c7c: t max v33, origin v32 v41
        // v42, direction v29 v30 v31. Mask: +48 against 0xa0000000. Flags per lane: v38 = 0x204
        // | v7 (0x163dc), the walk's cull from its bits 4-5 and the opacity cull from v7's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v37
        // <= t (0x16f44) and t < t max. The body runs from 0x16f88 to the compare at 0x1719c
        // (v67 all ones commits); it reads the candidate's t v63 and triangle pointer v49 (the
        // instance pointer is s66, a scalar). v40 counts passes from 0 (cap compare at
        // 0x172cc). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x164d0,
            exit: 0x173a8,
            test: 0x16528,
            bottom: Some(0x16c7c),
            ray: [33, 32, 41, 42, 29, 30, 31],
            view: 0x1639c,
            roots: &[0x1645c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(38),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 37, test: 0x16f44 },
            outputs: &[
                (36, Meaning::Hit),
                (39, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (35, Meaning::BaryI),
                (34, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x1743c, Field::Contribution),
                (0x17468, Field::Base),
                (0x17498, Field::Geometry),
                (0x174cc, Field::Base),
                (0x17514, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x16f88,
                j: 0x1719c,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x16fbc, Field::Contribution),
                    (0x16ff4, Field::Base),
                    (0x17024, Field::Geometry),
                    (0x170b8, Field::InstanceId),
                ],
                scalars: &[(36, Meaning::Offset), (37, Meaning::Offset), (66, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
