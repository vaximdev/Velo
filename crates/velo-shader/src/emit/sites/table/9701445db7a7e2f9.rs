// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 9701445db7a7e2f9 (wave32, 32-bit node tests: the top level walked
// by the whole wave together, the bottom level per lane), the sun shadows of the far cascade
// alone, the non-tiled form of the TemporalHQ_OneOver4RPP_TiledFarOnly entry (22f3): two far
// walks, each of the view at table +0x20 loaded before it (0x1bc0, 0x70f4). Each walk is the tiled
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
    hash: 0x9701_445d_b7a7_e2f9,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1bc0); the root pointer loaded at
        // 0x1c78 from header +48. Entered at 0x1cf8, the loop head; leaves to 0x2bf8. Top-level
        // node test at 0x1d50, bottom-level at 0x24a4: t max v36, origin v34 v43 v44, direction
        // v30 v31 v32. Mask: +48 against 0xa0000000. Flags per lane: v40 = 0x204 | v29
        // (0x1c00), the walk's cull from its bits 4-5 and the opacity cull from v29's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v39
        // <= t (0x276c) and t < t max. The body runs from 0x27b0 to the compare at 0x29ec (v69
        // all ones commits); it reads the candidate's t v65 and triangle pointer v51 (the
        // instance pointer is s63, a scalar). v42 counts passes from 0 (cap compare at 0x2b1c).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1cf8,
            exit: 0x2bf8,
            test: 0x1d50,
            bottom: Some(0x24a4),
            ray: [36, 34, 43, 44, 30, 31, 32],
            view: 0x1bc0,
            roots: &[0x1c78],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(40),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 39, test: 0x276c },
            outputs: &[
                (38, Meaning::Hit),
                (41, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (37, Meaning::BaryI),
                (35, Meaning::BaryJ),
                (42, Meaning::Zero),
            ],
            loads: &[
                (0x2c8c, Field::Contribution),
                (0x2cb8, Field::Base),
                (0x2ce8, Field::Geometry),
                (0x2d18, Field::Base),
                (0x2d64, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x27b0,
                j: 0x29ec,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (51, Meaning::Hit)],
                loads: &[
                    (0x27e4, Field::Contribution),
                    (0x281c, Field::Base),
                    (0x284c, Field::Geometry),
                    (0x2910, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x70f4); the root pointer loaded at
        // 0x71bc from header +48. Entered at 0x7228, the loop head; leaves to 0x8110. Top-level
        // node test at 0x7280, bottom-level at 0x79e4: t max v25, origin v24 v33 v34, direction
        // v20 v21 v22. Mask: +48 against 0xa0000000. Flags per lane: v30 = 0x204 | v7 (0x7134),
        // the walk's cull from its bits 4-5 and the opacity cull from v7's 0x40/0x80, as D3D's;
        // allocateRayQuery keeps accept-first. A triangle is taken at v29 <= t (0x7cac) and t <
        // t max. The body runs from 0x7cf0 to the compare at 0x7f04 (v59 all ones commits); it
        // reads the candidate's t v55 and triangle pointer v41 (the instance pointer is s73, a
        // scalar). v32 counts passes from 0 (cap compare at 0x8034). Nothing after X reads the
        // hit kind. After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x7228,
            exit: 0x8110,
            test: 0x7280,
            bottom: Some(0x79e4),
            ray: [25, 24, 33, 34, 20, 21, 22],
            view: 0x70f4,
            roots: &[0x71bc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(30),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x7cac },
            outputs: &[
                (28, Meaning::Hit),
                (31, Meaning::Instance),
                (25, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x81a4, Field::Contribution),
                (0x81d0, Field::Base),
                (0x8200, Field::Geometry),
                (0x8234, Field::Base),
                (0x827c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x7cf0,
                j: 0x7f04,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x7d24, Field::Contribution),
                    (0x7d5c, Field::Base),
                    (0x7d8c, Field::Geometry),
                    (0x7e20, Field::InstanceId),
                ],
                scalars: &[(48, Meaning::Offset), (49, Meaning::Offset), (73, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
