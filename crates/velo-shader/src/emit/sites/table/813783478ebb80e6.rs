// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 813783478ebb80e6 (wave32, 32-bit node tests: the top level walked by
// the whole wave together, the bottom level per lane), the sun shadows of the far cascade alone.
// The far walks of the TemporalHQ_Tiled entry (1250) without its near walks and their
// continuations, with their own registers and offsets: three sections (the view at table +0x20
// loaded at 0x1a44, 0xc484, 0x16e24), each of four far walks, two of one register allocation and
// two of another. Each walk is the template's far walk: mask 0xa0; flags 0x204 (ACCEPT_FIRST |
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
    hash: 0x8137_8347_8ebb_80e6,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1a44); the root pointer loaded at
        // 0x1dd8 from header +48. Entered at 0x1ea0, the loop head; leaves to 0x2db0. Top-level
        // node test at 0x1ef8, bottom-level at 0x2650: t max v36, origin v42 v43 v44, direction
        // v30 v33 v35. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v28
        // (0x1df0), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v46
        // <= t (0x291c) and t < t max. The body runs from 0x2960 to the compare at 0x2ba4 (v69
        // all ones commits); it reads the candidate's t v65 and triangle pointer v51 (the
        // instance pointer is s50, a scalar). v45 counts passes from 0 (cap compare at 0x2cd4).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1ea0,
            exit: 0x2db0,
            test: 0x1ef8,
            bottom: Some(0x2650),
            ray: [36, 42, 43, 44, 30, 33, 35],
            view: 0x1a44,
            roots: &[0x1dd8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 46, test: 0x291c },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (45, Meaning::Zero),
            ],
            loads: &[
                (0x2e44, Field::Contribution),
                (0x2e70, Field::Base),
                (0x2ea0, Field::Geometry),
                (0x2ed4, Field::Base),
                (0x2f1c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2960,
                j: 0x2ba4,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x2994, Field::Contribution),
                    (0x29cc, Field::Base),
                    (0x29fc, Field::Geometry),
                    (0x2ac0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x1a44); the root pointer loaded at
        // 0x3b48 from header +48. Entered at 0x3c10, the loop head; leaves to 0x4b30. Top-level
        // node test at 0x3c68, bottom-level at 0x43d4: t max v36, origin v42 v43 v44, direction
        // v30 v33 v35. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v28
        // (0x3b60), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v46
        // <= t (0x469c) and t < t max. The body runs from 0x46e0 to the compare at 0x4924 (v69
        // all ones commits); it reads the candidate's t v65 and triangle pointer v51 (the
        // instance pointer is s63, a scalar). v45 counts passes from 0 (cap compare at 0x4a54).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3c10,
            exit: 0x4b30,
            test: 0x3c68,
            bottom: Some(0x43d4),
            ray: [36, 42, 43, 44, 30, 33, 35],
            view: 0x1a44,
            roots: &[0x3b48],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 46, test: 0x469c },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (45, Meaning::Zero),
            ],
            loads: &[
                (0x4bc4, Field::Contribution),
                (0x4bf0, Field::Base),
                (0x4c20, Field::Geometry),
                (0x4c54, Field::Base),
                (0x4c9c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x46e0,
                j: 0x4924,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x4714, Field::Contribution),
                    (0x474c, Field::Base),
                    (0x477c, Field::Geometry),
                    (0x4840, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0x1a44); the root pointer loaded at
        // 0x6e30 from header +48. Entered at 0x6ef8, the loop head; leaves to 0x7df8. Top-level
        // node test at 0x6f50, bottom-level at 0x76a4: t max v38, origin v49 v50 v51, direction
        // v34 v37 v31. Mask: +48 against 0xa0000000. Flags per lane: v44 = 0x204 | v29
        // (0x6e50), the walk's cull from its bits 4-5 and the opacity cull from v29's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v45
        // <= t (0x796c) and t < t max. The body runs from 0x79b0 to the compare at 0x7bf4 (v71
        // all ones commits); it reads the candidate's t v67 and triangle pointer v53 (the
        // instance pointer is s55, a scalar). v40 counts passes from 0 (cap compare at 0x7d24).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x6ef8,
            exit: 0x7df8,
            test: 0x6f50,
            bottom: Some(0x76a4),
            ray: [38, 49, 50, 51, 34, 37, 31],
            view: 0x1a44,
            roots: &[0x6e30],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(44),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x796c },
            outputs: &[
                (39, Meaning::Hit),
                (41, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x7e8c, Field::Contribution),
                (0x7eb8, Field::Base),
                (0x7ee8, Field::Geometry),
                (0x7f18, Field::Base),
                (0x7f64, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x79b0,
                j: 0x7bf4,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(67, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x79e4, Field::Contribution),
                    (0x7a1c, Field::Base),
                    (0x7a4c, Field::Geometry),
                    (0x7b10, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0x1a44); the root pointer loaded at
        // 0x8afc from header +48. Entered at 0x8bc8, the loop head; leaves to 0x9ab0. Top-level
        // node test at 0x8c20, bottom-level at 0x9350: t max v38, origin v49 v50 v51, direction
        // v34 v37 v31. Mask: +48 against 0xa0000000. Flags per lane: v44 = 0x204 | v29
        // (0x8b1c), the walk's cull from its bits 4-5 and the opacity cull from v29's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v45
        // <= t (0x9624) and t < t max. The body runs from 0x9668 to the compare at 0x98ac (v71
        // all ones commits); it reads the candidate's t v67 and triangle pointer v53 (the
        // instance pointer is s62, a scalar). v40 counts passes from 0 (cap compare at 0x99dc).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x8bc8,
            exit: 0x9ab0,
            test: 0x8c20,
            bottom: Some(0x9350),
            ray: [38, 49, 50, 51, 34, 37, 31],
            view: 0x1a44,
            roots: &[0x8afc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(44),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x9624 },
            outputs: &[
                (39, Meaning::Hit),
                (41, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x9b44, Field::Contribution),
                (0x9b70, Field::Base),
                (0x9ba0, Field::Geometry),
                (0x9bd0, Field::Base),
                (0x9c1c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x9668,
                j: 0x98ac,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(67, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x969c, Field::Contribution),
                    (0x96d4, Field::Base),
                    (0x9704, Field::Geometry),
                    (0x97c8, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 4, far: view at table +0x20 (loaded at 0xc484); the root pointer loaded at
        // 0xc818 from header +48. Entered at 0xc8e0, the loop head; leaves to 0xd7f0. Top-level
        // node test at 0xc938, bottom-level at 0xd090: t max v36, origin v42 v43 v44, direction
        // v30 v33 v35. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v28
        // (0xc830), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v46
        // <= t (0xd35c) and t < t max. The body runs from 0xd3a0 to the compare at 0xd5e4 (v69
        // all ones commits); it reads the candidate's t v65 and triangle pointer v51 (the
        // instance pointer is s45, a scalar). v45 counts passes from 0 (cap compare at 0xd714).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xc8e0,
            exit: 0xd7f0,
            test: 0xc938,
            bottom: Some(0xd090),
            ray: [36, 42, 43, 44, 30, 33, 35],
            view: 0xc484,
            roots: &[0xc818],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 46, test: 0xd35c },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (45, Meaning::Zero),
            ],
            loads: &[
                (0xd884, Field::Contribution),
                (0xd8b0, Field::Base),
                (0xd8e0, Field::Geometry),
                (0xd914, Field::Base),
                (0xd95c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xd3a0,
                j: 0xd5e4,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0xd3d4, Field::Contribution),
                    (0xd40c, Field::Base),
                    (0xd43c, Field::Geometry),
                    (0xd500, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (45, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 5, far: view at table +0x20 (loaded at 0xc484); the root pointer loaded at
        // 0xe588 from header +48. Entered at 0xe650, the loop head; leaves to 0xf560. Top-level
        // node test at 0xe6a8, bottom-level at 0xee04: t max v36, origin v42 v43 v44, direction
        // v30 v33 v35. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v28
        // (0xe5a0), the walk's cull from its bits 4-5 and the opacity cull from v28's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v46
        // <= t (0xf0cc) and t < t max. The body runs from 0xf110 to the compare at 0xf354 (v69
        // all ones commits); it reads the candidate's t v65 and triangle pointer v51 (the
        // instance pointer is s63, a scalar). v45 counts passes from 0 (cap compare at 0xf484).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xe650,
            exit: 0xf560,
            test: 0xe6a8,
            bottom: Some(0xee04),
            ray: [36, 42, 43, 44, 30, 33, 35],
            view: 0xc484,
            roots: &[0xe588],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 46, test: 0xf0cc },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (45, Meaning::Zero),
            ],
            loads: &[
                (0xf5f4, Field::Contribution),
                (0xf620, Field::Base),
                (0xf650, Field::Geometry),
                (0xf684, Field::Base),
                (0xf6cc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xf110,
                j: 0xf354,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0xf144, Field::Contribution),
                    (0xf17c, Field::Base),
                    (0xf1ac, Field::Geometry),
                    (0xf270, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 6, far: view at table +0x20 (loaded at 0xc484); the root pointer loaded at
        // 0x1186c from header +48. Entered at 0x11930, the loop head; leaves to 0x12830.
        // Top-level node test at 0x11988, bottom-level at 0x120dc: t max v38, origin v49 v50
        // v51, direction v37 v31 v34. Mask: +48 against 0xa0000000. Flags per lane: v44 = 0x204
        // | v29 (0x11894), the walk's cull from its bits 4-5 and the opacity cull from v29's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v45
        // <= t (0x123a4) and t < t max. The body runs from 0x123e8 to the compare at 0x1262c
        // (v71 all ones commits); it reads the candidate's t v67 and triangle pointer v53 (the
        // instance pointer is s54, a scalar). v41 counts passes from 0 (cap compare at
        // 0x1275c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x11930,
            exit: 0x12830,
            test: 0x11988,
            bottom: Some(0x120dc),
            ray: [38, 49, 50, 51, 37, 31, 34],
            view: 0xc484,
            roots: &[0x1186c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(44),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x123a4 },
            outputs: &[
                (39, Meaning::Hit),
                (40, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x128c4, Field::Contribution),
                (0x128f0, Field::Base),
                (0x12920, Field::Geometry),
                (0x12950, Field::Base),
                (0x1299c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x123e8,
                j: 0x1262c,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(67, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x1241c, Field::Contribution),
                    (0x12454, Field::Base),
                    (0x12484, Field::Geometry),
                    (0x12548, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 7, far: view at table +0x20 (loaded at 0xc484); the root pointer loaded at
        // 0x1353c from header +48. Entered at 0x13600, the loop head; leaves to 0x144d8.
        // Top-level node test at 0x13658, bottom-level at 0x13d78: t max v38, origin v49 v50
        // v51, direction v37 v31 v34. Mask: +48 against 0xa0000000. Flags per lane: v44 = 0x204
        // | v29 (0x13564), the walk's cull from its bits 4-5 and the opacity cull from v29's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v45
        // <= t (0x1404c) and t < t max. The body runs from 0x14090 to the compare at 0x142d4
        // (v71 all ones commits); it reads the candidate's t v67 and triangle pointer v53 (the
        // instance pointer is s62, a scalar). v41 counts passes from 0 (cap compare at
        // 0x14404). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x13600,
            exit: 0x144d8,
            test: 0x13658,
            bottom: Some(0x13d78),
            ray: [38, 49, 50, 51, 37, 31, 34],
            view: 0xc484,
            roots: &[0x1353c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(44),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 45, test: 0x1404c },
            outputs: &[
                (39, Meaning::Hit),
                (40, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x1456c, Field::Contribution),
                (0x14598, Field::Base),
                (0x145c8, Field::Geometry),
                (0x145f8, Field::Base),
                (0x14644, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x14090,
                j: 0x142d4,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(67, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x140c4, Field::Contribution),
                    (0x140fc, Field::Base),
                    (0x1412c, Field::Geometry),
                    (0x141f0, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 8, far: view at table +0x20 (loaded at 0x16e24); the root pointer loaded at
        // 0x171b8 from header +48. Entered at 0x17280, the loop head; leaves to 0x18190.
        // Top-level node test at 0x172d8, bottom-level at 0x17a30: t max v26, origin v14 v34
        // v35, direction v24 v25 v22. Mask: +48 against 0xa0000000. Flags per lane: v31 = 0x204
        // | v13 (0x1719c), the walk's cull from its bits 4-5 and the opacity cull from v13's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v33
        // <= t (0x17cfc) and t < t max. The body runs from 0x17d40 to the compare at 0x17f84
        // (v58 all ones commits); it reads the candidate's t v54 and triangle pointer v40 (the
        // instance pointer is s46, a scalar). v32 counts passes from 0 (cap compare at
        // 0x180b4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x17280,
            exit: 0x18190,
            test: 0x172d8,
            bottom: Some(0x17a30),
            ray: [26, 14, 34, 35, 24, 25, 22],
            view: 0x16e24,
            roots: &[0x171b8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(31),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 33, test: 0x17cfc },
            outputs: &[
                (27, Meaning::Hit),
                (28, Meaning::Instance),
                (26, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x18224, Field::Contribution),
                (0x18250, Field::Base),
                (0x18280, Field::Geometry),
                (0x182b8, Field::Base),
                (0x182fc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x17d40,
                j: 0x17f84,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (40, Meaning::Hit)],
                loads: &[
                    (0x17d74, Field::Contribution),
                    (0x17dac, Field::Base),
                    (0x17ddc, Field::Geometry),
                    (0x17ea0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 9, far: view at table +0x20 (loaded at 0x16e24); the root pointer loaded at
        // 0x18f24 from header +48. Entered at 0x18ff0, the loop head; leaves to 0x19f00.
        // Top-level node test at 0x19048, bottom-level at 0x197a4: t max v26, origin v14 v34
        // v35, direction v24 v25 v22. Mask: +48 against 0xa0000000. Flags per lane: v31 = 0x204
        // | v13 (0x18f04), the walk's cull from its bits 4-5 and the opacity cull from v13's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v33
        // <= t (0x19a6c) and t < t max. The body runs from 0x19ab0 to the compare at 0x19cf4
        // (v58 all ones commits); it reads the candidate's t v54 and triangle pointer v40 (the
        // instance pointer is s47, a scalar). v32 counts passes from 0 (cap compare at
        // 0x19e24). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x18ff0,
            exit: 0x19f00,
            test: 0x19048,
            bottom: Some(0x197a4),
            ray: [26, 14, 34, 35, 24, 25, 22],
            view: 0x16e24,
            roots: &[0x18f24],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(31),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 33, test: 0x19a6c },
            outputs: &[
                (27, Meaning::Hit),
                (28, Meaning::Instance),
                (26, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x19f94, Field::Contribution),
                (0x19fc0, Field::Base),
                (0x19ff0, Field::Geometry),
                (0x1a028, Field::Base),
                (0x1a06c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x19ab0,
                j: 0x19cf4,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (40, Meaning::Hit)],
                loads: &[
                    (0x19ae4, Field::Contribution),
                    (0x19b1c, Field::Base),
                    (0x19b4c, Field::Geometry),
                    (0x19c10, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 10, far: view at table +0x20 (loaded at 0x16e24); the root pointer loaded at
        // 0x1c208 from header +48. Entered at 0x1c2c8, the loop head; leaves to 0x1d1c8.
        // Top-level node test at 0x1c320, bottom-level at 0x1ca74: t max v23, origin v7 v20
        // v36, direction v10 v8 v9. Mask: +48 against 0xa0000000. Flags per lane: v31 = 0x204 |
        // v6 (0x1c224), the walk's cull from its bits 4-5 and the opacity cull from v6's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v32
        // <= t (0x1cd3c) and t < t max. The body runs from 0x1cd80 to the compare at 0x1cfc4
        // (v56 all ones commits); it reads the candidate's t v52 and triangle pointer v38 (the
        // instance pointer is s50, a scalar). v27 counts passes from 0 (cap compare at
        // 0x1d0f4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1c2c8,
            exit: 0x1d1c8,
            test: 0x1c320,
            bottom: Some(0x1ca74),
            ray: [23, 7, 20, 36, 10, 8, 9],
            view: 0x16e24,
            roots: &[0x1c208],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(31),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 32, test: 0x1cd3c },
            outputs: &[
                (26, Meaning::Hit),
                (28, Meaning::Instance),
                (23, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[
                (0x1d25c, Field::Contribution),
                (0x1d288, Field::Base),
                (0x1d2b8, Field::Geometry),
                (0x1d2e8, Field::Base),
                (0x1d334, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1cd80,
                j: 0x1cfc4,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x1cdb4, Field::Contribution),
                    (0x1cdec, Field::Base),
                    (0x1ce1c, Field::Geometry),
                    (0x1cee0, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 11, far: view at table +0x20 (loaded at 0x16e24); the root pointer loaded at
        // 0x1ded8 from header +48. Entered at 0x1df98, the loop head; leaves to 0x1ee70.
        // Top-level node test at 0x1dff0, bottom-level at 0x1e710: t max v23, origin v7 v20
        // v36, direction v10 v8 v9. Mask: +48 against 0xa0000000. Flags per lane: v31 = 0x204 |
        // v6 (0x1def4), the walk's cull from its bits 4-5 and the opacity cull from v6's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v32
        // <= t (0x1e9e4) and t < t max. The body runs from 0x1ea28 to the compare at 0x1ec6c
        // (v56 all ones commits); it reads the candidate's t v52 and triangle pointer v38 (the
        // instance pointer is s41, a scalar). v27 counts passes from 0 (cap compare at
        // 0x1ed9c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1df98,
            exit: 0x1ee70,
            test: 0x1dff0,
            bottom: Some(0x1e710),
            ray: [23, 7, 20, 36, 10, 8, 9],
            view: 0x16e24,
            roots: &[0x1ded8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(31),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 32, test: 0x1e9e4 },
            outputs: &[
                (26, Meaning::Hit),
                (28, Meaning::Instance),
                (23, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[
                (0x1ef04, Field::Contribution),
                (0x1ef30, Field::Base),
                (0x1ef60, Field::Geometry),
                (0x1ef90, Field::Base),
                (0x1efdc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1ea28,
                j: 0x1ec6c,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x1ea5c, Field::Contribution),
                    (0x1ea94, Field::Base),
                    (0x1eac4, Field::Geometry),
                    (0x1eb88, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (41, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
