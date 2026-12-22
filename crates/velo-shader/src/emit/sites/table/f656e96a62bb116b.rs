// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// f656e96a62bb116b (wave32, 32-bit node tests: the top level walked
// by the whole wave together, the bottom level per lane), the sun shadows of the far cascade
// alone, the non-tiled form of the TemporalHQ_OneOver8RPP_TiledFarOnly entry (2219): two far
// walks, each of the view at table +0x20 loaded before it (0x1c70, 0x9394). Each walk is the tiled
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
    hash: 0xf656_e96a_62bb_116b,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1c70); the root pointer loaded at
        // 0x1d28 from header +48. Entered at 0x1da8, the loop head; leaves to 0x2ca8. Top-level
        // node test at 0x1e00, bottom-level at 0x2554: t max v44, origin v36 v51 v52, direction
        // v35 v40 v41. Mask: +48 against 0xa0000000. Flags per lane: v48 = 0x204 | v30
        // (0x1cb0), the walk's cull from its bits 4-5 and the opacity cull from v30's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v47
        // <= t (0x281c) and t < t max. The body runs from 0x2860 to the compare at 0x2a9c (v77
        // all ones commits); it reads the candidate's t v73 and triangle pointer v59 (the
        // instance pointer is s63, a scalar). v50 counts passes from 0 (cap compare at 0x2bcc).
        // Nothing after X reads the hit kind. After X: the committed instance's +52 and +60 and
        // the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1da8,
            exit: 0x2ca8,
            test: 0x1e00,
            bottom: Some(0x2554),
            ray: [44, 36, 51, 52, 35, 40, 41],
            view: 0x1c70,
            roots: &[0x1d28],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 47, test: 0x281c },
            outputs: &[
                (46, Meaning::Hit),
                (49, Meaning::Instance),
                (44, Meaning::CommittedTOrEntry),
                (45, Meaning::BaryI),
                (43, Meaning::BaryJ),
                (50, Meaning::Zero),
            ],
            loads: &[
                (0x2d3c, Field::Contribution),
                (0x2d68, Field::Base),
                (0x2d98, Field::Geometry),
                (0x2dcc, Field::Base),
                (0x2e14, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2860,
                j: 0x2a9c,
                decision: 77,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(73, Meaning::T), (59, Meaning::Hit)],
                loads: &[
                    (0x2894, Field::Contribution),
                    (0x28cc, Field::Base),
                    (0x28fc, Field::Geometry),
                    (0x29c0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x9394); the root pointer loaded at
        // 0x944c from header +48. Entered at 0x94c8, the loop head; leaves to 0xa3b0. Top-level
        // node test at 0x9520, bottom-level at 0x9c84: t max v35, origin v9 v41 v42, direction
        // v8 v30 v31. Mask: +48 against 0xa0000000. Flags per lane: v38 = 0x204 | v7 (0x93d4),
        // the walk's cull from its bits 4-5 and the opacity cull from v7's 0x40/0x80, as D3D's;
        // allocateRayQuery keeps accept-first. A triangle is taken at v37 <= t (0x9f4c) and t <
        // t max. The body runs from 0x9f90 to the compare at 0xa1a4 (v67 all ones commits); it
        // reads the candidate's t v63 and triangle pointer v49 (the instance pointer is s73, a
        // scalar). v40 counts passes from 0 (cap compare at 0xa2d4). Nothing after X reads the
        // hit kind. After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x94c8,
            exit: 0xa3b0,
            test: 0x9520,
            bottom: Some(0x9c84),
            ray: [35, 9, 41, 42, 8, 30, 31],
            view: 0x9394,
            roots: &[0x944c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(38),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 37, test: 0x9f4c },
            outputs: &[
                (36, Meaning::Hit),
                (39, Meaning::Instance),
                (35, Meaning::CommittedTOrEntry),
                (34, Meaning::BaryI),
                (33, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0xa444, Field::Contribution),
                (0xa470, Field::Base),
                (0xa4a0, Field::Geometry),
                (0xa4d0, Field::Base),
                (0xa51c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x9f90,
                j: 0xa1a4,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(63, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x9fc4, Field::Contribution),
                    (0x9ffc, Field::Base),
                    (0xa02c, Field::Geometry),
                    (0xa0c0, Field::InstanceId),
                ],
                scalars: &[(44, Meaning::Offset), (45, Meaning::Offset), (73, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
