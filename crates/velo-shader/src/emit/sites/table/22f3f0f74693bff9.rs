// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 22f3f0f74693bff9 (wave32, 32-bit node tests: the top level
// walked by the whole wave together, the bottom level per lane), the sun shadows of the far
// cascade alone. The far walks of the OneOver4RPP_Tiled entry (693d) without its near walks and
// their continuations, with their own registers and offsets: six far walks (sites 0 to 3 of one
// register allocation but t max's register, 4 and 5 of another), each of the view at table +0x20
// loaded just before it (at 0x1d34, 0x39fc, 0x8ffc, 0xacc4, 0x101fc, 0x11e94). Each walk is the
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
    hash: 0x22f3_f0f7_4693_bff9,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, far: view at table +0x20 (loaded at 0x1d34); the root pointer loaded at
        // 0x1dec from header +48. Entered at 0x1e68, the loop head; leaves to 0x2d40. Top-level
        // node test at 0x1ec0, bottom-level at 0x2614: t max v37, origin v35 v44 v45, direction
        // v31 v32 v33. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v34
        // (0x1d74), the walk's cull from its bits 4-5 and the opacity cull from v34's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v40
        // <= t (0x28dc) and t < t max. The body runs from 0x2920 to the compare at 0x2b34 (v70
        // all ones commits); it reads the candidate's t v66 and triangle pointer v52 (the
        // instance pointer is s79, a scalar). v43 counts passes from 0 (cap compare at 0x2c64).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1e68,
            exit: 0x2d40,
            test: 0x1ec0,
            bottom: Some(0x2614),
            ray: [37, 35, 44, 45, 31, 32, 33],
            view: 0x1d34,
            roots: &[0x1dec],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x28dc },
            outputs: &[
                (39, Meaning::Hit),
                (42, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (38, Meaning::BaryI),
                (36, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x2dd4, Field::Contribution),
                (0x2e00, Field::Base),
                (0x2e30, Field::Geometry),
                (0x2e60, Field::Base),
                (0x2eac, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2920,
                j: 0x2b34,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (52, Meaning::Hit)],
                loads: &[
                    (0x2954, Field::Contribution),
                    (0x298c, Field::Base),
                    (0x29bc, Field::Geometry),
                    (0x2a50, Field::InstanceId),
                ],
                scalars: &[(44, Meaning::Offset), (45, Meaning::Offset), (79, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1, far: view at table +0x20 (loaded at 0x39fc); the root pointer loaded at
        // 0x3ac4 from header +48. Entered at 0x3b30, the loop head; leaves to 0x4a40. Top-level
        // node test at 0x3b88, bottom-level at 0x42ec: t max v36, origin v35 v44 v45, direction
        // v31 v32 v33. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v34
        // (0x3a3c), the walk's cull from its bits 4-5 and the opacity cull from v34's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v40
        // <= t (0x45b4) and t < t max. The body runs from 0x45f8 to the compare at 0x4834 (v70
        // all ones commits); it reads the candidate's t v66 and triangle pointer v52 (the
        // instance pointer is s49, a scalar). v43 counts passes from 0 (cap compare at 0x4964).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3b30,
            exit: 0x4a40,
            test: 0x3b88,
            bottom: Some(0x42ec),
            ray: [36, 35, 44, 45, 31, 32, 33],
            view: 0x39fc,
            roots: &[0x3ac4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x45b4 },
            outputs: &[
                (39, Meaning::Hit),
                (42, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (38, Meaning::BaryI),
                (37, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x4ad4, Field::Contribution),
                (0x4b00, Field::Base),
                (0x4b30, Field::Geometry),
                (0x4b60, Field::Base),
                (0x4bac, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x45f8,
                j: 0x4834,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (52, Meaning::Hit)],
                loads: &[
                    (0x462c, Field::Contribution),
                    (0x4664, Field::Base),
                    (0x4694, Field::Geometry),
                    (0x4758, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (49, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 2, far: view at table +0x20 (loaded at 0x8ffc); the root pointer loaded at
        // 0x90b4 from header +48. Entered at 0x9130, the loop head; leaves to 0xa008. Top-level
        // node test at 0x9188, bottom-level at 0x98dc: t max v38, origin v35 v44 v45, direction
        // v31 v32 v33. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v34
        // (0x903c), the walk's cull from its bits 4-5 and the opacity cull from v34's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v40
        // <= t (0x9ba4) and t < t max. The body runs from 0x9be8 to the compare at 0x9dfc (v70
        // all ones commits); it reads the candidate's t v66 and triangle pointer v52 (the
        // instance pointer is s78, a scalar). v43 counts passes from 0 (cap compare at 0x9f2c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x9130,
            exit: 0xa008,
            test: 0x9188,
            bottom: Some(0x98dc),
            ray: [38, 35, 44, 45, 31, 32, 33],
            view: 0x8ffc,
            roots: &[0x90b4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x9ba4 },
            outputs: &[
                (39, Meaning::Hit),
                (42, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (37, Meaning::BaryI),
                (36, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xa09c, Field::Contribution),
                (0xa0c8, Field::Base),
                (0xa0f8, Field::Geometry),
                (0xa128, Field::Base),
                (0xa174, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x9be8,
                j: 0x9dfc,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (52, Meaning::Hit)],
                loads: &[
                    (0x9c1c, Field::Contribution),
                    (0x9c54, Field::Base),
                    (0x9c84, Field::Geometry),
                    (0x9d18, Field::InstanceId),
                ],
                scalars: &[(44, Meaning::Offset), (45, Meaning::Offset), (78, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 3, far: view at table +0x20 (loaded at 0xacc4); the root pointer loaded at
        // 0xad7c from header +48. Entered at 0xadf8, the loop head; leaves to 0xbcf8. Top-level
        // node test at 0xae50, bottom-level at 0xb5a4: t max v37, origin v35 v44 v45, direction
        // v31 v32 v33. Mask: +48 against 0xa0000000. Flags per lane: v41 = 0x204 | v34
        // (0xad04), the walk's cull from its bits 4-5 and the opacity cull from v34's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v40
        // <= t (0xb86c) and t < t max. The body runs from 0xb8b0 to the compare at 0xbaec (v70
        // all ones commits); it reads the candidate's t v66 and triangle pointer v52 (the
        // instance pointer is s49, a scalar). v43 counts passes from 0 (cap compare at 0xbc1c).
        // After X: the committed instance's +52 and +60 and the triangle's +48, then +60 again
        // and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xadf8,
            exit: 0xbcf8,
            test: 0xae50,
            bottom: Some(0xb5a4),
            ray: [37, 35, 44, 45, 31, 32, 33],
            view: 0xacc4,
            roots: &[0xad7c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(41),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0xb86c },
            outputs: &[
                (39, Meaning::Hit),
                (42, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (38, Meaning::BaryI),
                (36, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0xbd8c, Field::Contribution),
                (0xbdb8, Field::Base),
                (0xbde8, Field::Geometry),
                (0xbe18, Field::Base),
                (0xbe64, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xb8b0,
                j: 0xbaec,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (52, Meaning::Hit)],
                loads: &[
                    (0xb8e4, Field::Contribution),
                    (0xb91c, Field::Base),
                    (0xb94c, Field::Geometry),
                    (0xba10, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (49, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 4, far: view at table +0x20 (loaded at 0x101fc); the root pointer loaded at
        // 0x102c4 from header +48. Entered at 0x10338, the loop head; leaves to 0x111e8.
        // Top-level node test at 0x10390, bottom-level at 0x10ab0: t max v25, origin v24 v33
        // v34, direction v20 v21 v22. Mask: +48 against 0xa0000000. Flags per lane: v30 = 0x204
        // | v23 (0x1023c), the walk's cull from its bits 4-5 and the opacity cull from v23's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v29
        // <= t (0x10d84) and t < t max. The body runs from 0x10dc8 to the compare at 0x10fdc
        // (v59 all ones commits); it reads the candidate's t v55 and triangle pointer v41 (the
        // instance pointer is s78, a scalar). v32 counts passes from 0 (cap compare at
        // 0x1110c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x10338,
            exit: 0x111e8,
            test: 0x10390,
            bottom: Some(0x10ab0),
            ray: [25, 24, 33, 34, 20, 21, 22],
            view: 0x101fc,
            roots: &[0x102c4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(30),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x10d84 },
            outputs: &[
                (28, Meaning::Hit),
                (31, Meaning::Instance),
                (25, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x1127c, Field::Contribution),
                (0x112a8, Field::Base),
                (0x112d8, Field::Geometry),
                (0x11308, Field::Base),
                (0x11354, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x10dc8,
                j: 0x10fdc,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x10dfc, Field::Contribution),
                    (0x10e34, Field::Base),
                    (0x10e64, Field::Geometry),
                    (0x10ef8, Field::InstanceId),
                ],
                scalars: &[(52, Meaning::Offset), (53, Meaning::Offset), (78, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 5, far: view at table +0x20 (loaded at 0x11e94); the root pointer loaded at
        // 0x11f4c from header +48. Entered at 0x11fd8, the loop head; leaves to 0x12e80.
        // Top-level node test at 0x12030, bottom-level at 0x12750: t max v26, origin v24 v33
        // v34, direction v20 v21 v22. Mask: +48 against 0xa0000000. Flags per lane: v30 = 0x204
        // | v23 (0x11ed4), the walk's cull from its bits 4-5 and the opacity cull from v23's
        // 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle is taken at v29
        // <= t (0x12a24) and t < t max. The body runs from 0x12a68 to the compare at 0x12c74
        // (v59 all ones commits); it reads the candidate's t v55 and triangle pointer v41 (the
        // instance pointer is s73, a scalar). v32 counts passes from 0 (cap compare at
        // 0x12da4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x11fd8,
            exit: 0x12e80,
            test: 0x12030,
            bottom: Some(0x12750),
            ray: [26, 24, 33, 34, 20, 21, 22],
            view: 0x11e94,
            roots: &[0x11f4c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(30),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x12a24 },
            outputs: &[
                (28, Meaning::Hit),
                (31, Meaning::Instance),
                (26, Meaning::CommittedTOrEntry),
                (27, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x12f14, Field::Contribution),
                (0x12f40, Field::Base),
                (0x12f70, Field::Geometry),
                (0x12fa0, Field::Base),
                (0x12fec, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x12a68,
                j: 0x12c74,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x12a9c, Field::Contribution),
                    (0x12ad4, Field::Base),
                    (0x12b04, Field::Geometry),
                    (0x12b98, Field::InstanceId),
                ],
                scalars: &[(52, Meaning::Offset), (53, Meaning::Offset), (73, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
