// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// e8c962358d862e3f (wave32, 32-bit node tests: the top level walked
// by the whole wave together, the bottom level per lane), the directional light's distant
// shadow, one wave per tile of 8 x 4 pixels, built as a1b20bc47e3c9597 with a short contact
// ray first: for some pixel classes a ray of t max 20 from the pixel's position, moved off
// the surface along the light's direction, through the view at table +0xa0 (site 0, the
// leak plug: mask 0x10, no culling, non-opaque triangles skipped, the first hit ends the
// walk, no candidate body); then per pixel and for its neighbour across its 2 x 2 the
// near and far pairs of a1b2 (sites 1 and 2, 3 and 4: views at table +0x60 and +0x20, mask
// 0xa0, back faces culled, an alpha-test candidate body run once per candidate instance,
// accept the first hit). Each walk counts its passes from 0 with the cap 0xffff; the code
// after site 0 takes a count past 0xfffe as shadowed (the query's 0 never is), after the
// others nothing reads it. After sites 1 and 3 the code reads the committed instance's
// +52 and +60 and the triangle's +48; after the others only the hit and its t.
//
// Site 0's walk keeps the light's direction in scalars (s46, s45, s74; their reciprocals in
// s64, s63, s47) and copies them into the node test's operands v41, v37, v39 just before the
// test (0x948 to 0x960), after using those VGPRs for its stack bookkeeping: at E they hold
// something else, and the query takes the scalars (`ray_s`).
Entry {
    hash: 0xe8c9_6235_8d86_2e3f,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // The contact ray: view at table +0xa0 (s[0:3], loaded at 0x7d0); the root pointer
        // loaded at 0x810 into s67 (a root not above 0 skips the walk as a miss, 0x82c to
        // 0x14f8). Entered at 0x908, the loop head; leaves to 0x1500. Top-level node test at
        // 0x978, bottom-level at 0x1060: t max v33 (20, 0x8f8), origin v17 v26 v29,
        // direction s46 s45 s74. Mask: +48's bit 28 (0xb6c to 0xb74): 0x10. The cull
        // multiplier is the constant 0 (0xfdc): no culling. A triangle is taken only where
        // the instance's flags and its bit 0 make it opaque (0x12bc, 0x12e4): non-opaque
        // ones are culled; then at 0 <= t (0x130c) and t < t max, which sets v31 to its
        // node pointer (0 before the walk) and v33 to t and ends the walk (v55 0: accept the
        // first hit). v32 counts passes from 0 (cap compare at 0x1424); the code after X
        // takes a count past 0xfffe as a hit (0x151c).
        Site {
            entry: 0x908,
            exit: 0x1500,
            test: 0x978,
            bottom: Some(0x1060),
            ray: [33, 17, 26, 29, ray_s(46), ray_s(45), ray_s(74)],
            view: 0x7d0,
            roots: &[0x810],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_NON_OPAQUE,
            lane_flags: None,
            mask: 0x10,
            tmin: Tmin::Const(0.0),
            outputs: &[(31, Meaning::Hit), (32, Meaning::Zero), (33, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: None,
            group: &[],
        },
        // Near: view at table +0x60 (s[80:83], loaded at 0x1554; its base copied to
        // s[36:37]); the root pointer loaded at 0x15c4 into s85 (0x1688 skips to 0x24d8).
        // Entered at 0x16d0, the loop head; leaves to 0x24e0. Top-level node test at
        // 0x1728, bottom-level at 0x1e10: t max v32, origin v18 v19 v20, direction v14 v15
        // v16. Mask: +48 against 0xa0000000 (0x191c). The cull multiplier: the constant 1
        // (0x1d8c): cull back faces. A triangle is taken at v24 <= t (0x2080) and t < t max.
        // The body runs from 0x20d8 to the compare at 0x22e4 (v48 all ones commits); it
        // reads the candidate's t v50 and triangle pointer v34, and in scalars the
        // instance's node pointer s85 and its node offset s[40:41]. v31 counts passes from 0
        // (cap compare at 0x2404). Committed: triangle v26, instance v27, t max v32. After
        // X: the instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x16d0,
            exit: 0x24e0,
            test: 0x1728,
            bottom: Some(0x1e10),
            ray: [32, 18, 19, 20, 14, 15, 16],
            view: 0x1554,
            roots: &[0x15c4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 24, test: 0x2080 },
            outputs: &[(26, Meaning::Hit), (27, Meaning::Instance), (32, Meaning::CommittedTOrEntry), (31, Meaning::Zero)],
            loads: &[(0x2538, Field::Contribution), (0x2558, Field::Base), (0x2584, Field::Geometry)],
            body: Some(Body {
                c: 0x20d8,
                j: 0x22e4,
                decision: 48,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(50, Meaning::T), (34, Meaning::Hit)],
                loads: &[(0x210c, Field::Contribution), (0x2144, Field::Base), (0x2174, Field::Geometry), (0x220c, Field::InstanceId)],
                scalars: &[(40, Meaning::Offset), (41, Meaning::Offset), (85, Meaning::Instance)],
            }),
            group: &[],
        },
        // Far: view at table +0x20 (s[76:79], loaded at 0x1564; its base copied to s[36:37]
        // at 0x26c0); the root pointer loaded at 0x26f4 into s86 (0x2728 skips to 0x3560).
        // Entered at 0x2760; leaves to 0x3560. Top-level node test at 0x27b8, bottom-level at
        // 0x2ea0: t max v21, origin v18 v19 v20, direction v14 v15 v16. Mask 0xa0 (0x29ac);
        // the cull multiplier the constant 1 (0x2e1c). A triangle is taken at v23 <= t
        // (0x3110) and t < t max. The body runs from 0x3168 to the compare at 0x3374 (v47
        // all ones commits); it reads the candidate's t v49 and triangle pointer v33, and in
        // scalars s86 and s[40:41]. v31 counts passes (cap compare at 0x348c). Committed:
        // triangle v29, t max v21.
        Site {
            entry: 0x2760,
            exit: 0x3560,
            test: 0x27b8,
            bottom: Some(0x2ea0),
            ray: [21, 18, 19, 20, 14, 15, 16],
            view: 0x1564,
            roots: &[0x26f4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 23, test: 0x3110 },
            outputs: &[(29, Meaning::Hit), (21, Meaning::CommittedTOrEntry), (31, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x3168,
                j: 0x3374,
                decision: 47,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(49, Meaning::T), (33, Meaning::Hit)],
                loads: &[(0x319c, Field::Contribution), (0x31d4, Field::Base), (0x3204, Field::Geometry), (0x329c, Field::InstanceId)],
                scalars: &[(40, Meaning::Offset), (41, Meaning::Offset), (86, Meaning::Instance)],
            }),
            group: &[],
        },
        // The neighbour, near: view at table +0x60 (s[80:83], loaded at 0x1554); the root
        // pointer loaded at 0x39cc into s83 (0x3a88 skips to 0x48d0). Entered at 0x3ad0;
        // leaves to 0x48d8. Top-level node test at 0x3b28, bottom-level at 0x4208: t max v31,
        // origin v17 v18 v19, direction v14 v15 v16. Mask 0xa0 (0x3d14); the cull multiplier
        // the constant 1 (0x4180). A triangle is taken at v23 <= t (0x4478) and t < t max.
        // The body runs from 0x44d0 to the compare at 0x46dc (v47 all ones commits); it reads
        // the candidate's t v49 and triangle pointer v33, and in scalars s83 and s[16:17].
        // v30 counts passes (cap compare at 0x47fc). Committed: triangle v25, instance v29,
        // t max v31. After X: the instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x3ad0,
            exit: 0x48d8,
            test: 0x3b28,
            bottom: Some(0x4208),
            ray: [31, 17, 18, 19, 14, 15, 16],
            view: 0x1554,
            roots: &[0x39cc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 23, test: 0x4478 },
            outputs: &[(25, Meaning::Hit), (29, Meaning::Instance), (31, Meaning::CommittedTOrEntry), (30, Meaning::Zero)],
            loads: &[(0x4930, Field::Contribution), (0x494c, Field::Base), (0x497c, Field::Geometry)],
            body: Some(Body {
                c: 0x44d0,
                j: 0x46dc,
                decision: 47,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(49, Meaning::T), (33, Meaning::Hit)],
                loads: &[(0x4504, Field::Contribution), (0x453c, Field::Base), (0x456c, Field::Geometry), (0x4600, Field::InstanceId)],
                scalars: &[(16, Meaning::Offset), (17, Meaning::Offset), (83, Meaning::Instance)],
            }),
            group: &[],
        },
        // The neighbour, far: view at table +0x20 (s[76:79], loaded at 0x1564); the root
        // pointer loaded at 0x4ae8 into s82 (0x4b1c skips to 0x5950). Entered at 0x4b50;
        // leaves to 0x5950. Top-level node test at 0x4ba8, bottom-level at 0x5290: t max v22,
        // origin v17 v18 v19, direction v14 v15 v16. Mask 0xa0 (0x4d9c); the cull multiplier
        // the constant 1 (0x5208). A triangle is taken at v21 <= t (0x5500) and t < t max.
        // The body runs from 0x5558 to the compare at 0x5764 (v46 all ones commits); it reads
        // the candidate's t v48 and triangle pointer v32, and in scalars s82 and s[16:17].
        // v30 counts passes (cap compare at 0x587c). Committed: triangle v28, t max v22.
        Site {
            entry: 0x4b50,
            exit: 0x5950,
            test: 0x4ba8,
            bottom: Some(0x5290),
            ray: [22, 17, 18, 19, 14, 15, 16],
            view: 0x1564,
            roots: &[0x4ae8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 21, test: 0x5500 },
            outputs: &[(28, Meaning::Hit), (22, Meaning::CommittedTOrEntry), (30, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x5558,
                j: 0x5764,
                decision: 46,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(48, Meaning::T), (32, Meaning::Hit)],
                loads: &[(0x558c, Field::Contribution), (0x55c4, Field::Base), (0x55f4, Field::Geometry), (0x5688, Field::InstanceId)],
                scalars: &[(16, Meaning::Offset), (17, Meaning::Offset), (82, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
