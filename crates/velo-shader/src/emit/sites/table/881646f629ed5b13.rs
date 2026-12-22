// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 881646f629ed5b13 (wave32, 32-bit node tests: the top level walked by the whole wave
// together, the bottom level per lane), the sun shadows of the far cascade alone, the non-tiled
// form of the HQ_TiledFarOnly entry (534b): two sections, each of two far walks of the view at
// table +0x20 loaded once at its start (0x187c, 0x7f54). Each walk is the tiled entry's far walk
// with its own registers and offsets: mask 0xa0; flags 0x204 (ACCEPT_FIRST |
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
    hash: 0x8816_46f6_29ed_5b13,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x187c); the root pointer loaded at
        // 0x1c48 from header +48. Entered at 0x1d10, the loop head; leaves to 0x2c20. Top-level
        // node test at 0x1d68, bottom-level at 0x24c4: t max v26, origin v33 v34 v35, direction
        // v21 v23 v24. Mask: +48 against 0xa0000000. Flags per lane: v31 = 0x204 | v20
        // (0x1c9c), the walk's cull from its bits 4-5 and the opacity cull from v20's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v36
        // <= t (0x278c) and t < t max. The body runs from 0x27d0 to the compare at 0x2a14 (v59
        // all ones commits); it reads the candidate's t v55 and triangle pointer v41 (the
        // instance pointer is s62, a scalar). v32 counts passes from 0 (cap compare at 0x2b44).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1d10,
            exit: 0x2c20,
            test: 0x1d68,
            bottom: Some(0x24c4),
            ray: [26, 33, 34, 35, 21, 23, 24],
            view: 0x187c,
            roots: &[0x1c48],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(31),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 36, test: 0x278c },
            outputs: &[
                (27, Meaning::Hit),
                (28, Meaning::Instance),
                (26, Meaning::CommittedTOrEntry),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x2cb4, Field::Contribution),
                (0x2ce0, Field::Base),
                (0x2d10, Field::Geometry),
                (0x2d40, Field::Base),
                (0x2d8c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x27d0,
                j: 0x2a14,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x2804, Field::Contribution),
                    (0x283c, Field::Base),
                    (0x286c, Field::Geometry),
                    (0x2930, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x187c); the root pointer loaded at
        // 0x4db4 from header +48. Entered at 0x4e80, the loop head; leaves to 0x5d58. Top-level
        // node test at 0x4ed8, bottom-level at 0x55f8: t max v29, origin v41 v42 v43, direction
        // v22 v27 v28. Mask: +48 against 0xa0000000. Flags per lane: v35 = 0x204 | v39
        // (0x4dd4), the walk's cull from its bits 4-5 and the opacity cull from v39's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v36
        // <= t (0x58cc) and t < t max. The body runs from 0x5910 to the compare at 0x5b54 (v63
        // all ones commits); it reads the candidate's t v59 and triangle pointer v45 (the
        // instance pointer is s47, a scalar). v31 counts passes from 0 (cap compare at 0x5c84).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x4e80,
            exit: 0x5d58,
            test: 0x4ed8,
            bottom: Some(0x55f8),
            ray: [29, 41, 42, 43, 22, 27, 28],
            view: 0x187c,
            roots: &[0x4db4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(35),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 36, test: 0x58cc },
            outputs: &[
                (30, Meaning::Hit),
                (32, Meaning::Instance),
                (29, Meaning::CommittedTOrEntry),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (31, Meaning::Zero),
            ],
            loads: &[
                (0x5dd4, Field::Contribution),
                (0x5e00, Field::Base),
                (0x5e30, Field::Geometry),
                (0x5e60, Field::Base),
                (0x5eac, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x5910,
                j: 0x5b54,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x5944, Field::Contribution),
                    (0x597c, Field::Base),
                    (0x59ac, Field::Geometry),
                    (0x5a70, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0x7f54); the root pointer loaded at
        // 0x8320 from header +48. Entered at 0x83e8, the loop head; leaves to 0x9308. Top-level
        // node test at 0x8440, bottom-level at 0x8bac: t max v20, origin v27 v28 v29, direction
        // v15 v17 v18. Mask: +48 against 0xa0000000. Flags per lane: v25 = 0x204 | v14
        // (0x8338), the walk's cull from its bits 4-5 and the opacity cull from v14's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v30
        // <= t (0x8e74) and t < t max. The body runs from 0x8eb8 to the compare at 0x90fc (v53
        // all ones commits); it reads the candidate's t v49 and triangle pointer v35 (the
        // instance pointer is s55, a scalar). v26 counts passes from 0 (cap compare at 0x922c).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x83e8,
            exit: 0x9308,
            test: 0x8440,
            bottom: Some(0x8bac),
            ray: [20, 27, 28, 29, 15, 17, 18],
            view: 0x7f54,
            roots: &[0x8320],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(25),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 30, test: 0x8e74 },
            outputs: &[
                (21, Meaning::Hit),
                (22, Meaning::Instance),
                (20, Meaning::CommittedTOrEntry),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (26, Meaning::Zero),
            ],
            loads: &[
                (0x939c, Field::Contribution),
                (0x93c8, Field::Base),
                (0x93f8, Field::Geometry),
                (0x9428, Field::Base),
                (0x9474, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x8eb8,
                j: 0x90fc,
                decision: 53,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(49, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0x8eec, Field::Contribution),
                    (0x8f24, Field::Base),
                    (0x8f54, Field::Geometry),
                    (0x9018, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0x7f54); the root pointer loaded at
        // 0xb49c from header +48. Entered at 0xb560, the loop head; leaves to 0xc448. Top-level
        // node test at 0xb5b8, bottom-level at 0xbce8: t max v21, origin v7 v32 v33, direction
        // v8 v9 v16. Mask: +48 against 0xa0000000. Flags per lane: v27 = 0x204 | v6 (0xb4b4),
        // the walk's cull from its bits 4-5 and the opacity cull from v6's 0x40/0x80, as D3D's;
        // allocateRayQuery keeps accept-first. A triangle is taken at v28 <= t (0xbfbc) and t <
        // t max. The body runs from 0xc000 to the compare at 0xc244 (v53 all ones commits); it
        // reads the candidate's t v49 and triangle pointer v35 (the instance pointer is s40, a
        // scalar). v23 counts passes from 0 (cap compare at 0xc374). Nothing after X reads the
        // hit kind. After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xb560,
            exit: 0xc448,
            test: 0xb5b8,
            bottom: Some(0xbce8),
            ray: [21, 7, 32, 33, 8, 9, 16],
            view: 0x7f54,
            roots: &[0xb49c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(27),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 28, test: 0xbfbc },
            outputs: &[
                (22, Meaning::Hit),
                (24, Meaning::Instance),
                (21, Meaning::CommittedTOrEntry),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (23, Meaning::Zero),
            ],
            loads: &[
                (0xc4c4, Field::Contribution),
                (0xc4f0, Field::Base),
                (0xc520, Field::Geometry),
                (0xc550, Field::Base),
                (0xc59c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xc000,
                j: 0xc244,
                decision: 53,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(49, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0xc034, Field::Contribution),
                    (0xc06c, Field::Base),
                    (0xc09c, Field::Geometry),
                    (0xc160, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (40, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
