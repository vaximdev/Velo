// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// be59cd593738e557 (wave32, 64-bit node tests). Per pixel one reflection ray from the pixel's
// position moved 1e-4 along the direction, t max from a cascade search (10000 when negative);
// lanes whose position or direction is not finite trace nothing (0x9f8 to 0xac0, 0x1570 to
// 0x1638). The lanes farther from a point than |s67| (the constant buffer's +0x7c8, 0x9e0)
// trace the structure at table +0x00 (site 0); the others the structure at table +0x20 (site 1)
// and, where that commits nothing (0x1ffc), the +0x00 one again from where the ray leaves the
// sphere of radius s67 with what is left of t max (site 2; 0x2004 to 0x2088). Each is a
// closest-hit search that culls back faces, with the instance's flags and the triangle's opaque
// bit deciding opacity as D3D12 does; a non-opaque candidate goes to a body that reads a record
// of a title buffer (s[56:59]) at the candidate instance's contribution plus its geometry index
// and decides by its bits whether to commit (bits 12 and 11 reject; with bits 14 to 17 clear it
// commits where bit 9 is clear; otherwise it rejects and keeps the nearest t in a register of
// its own, which the code after X does not read). After site 0, and at the join of sites 1 and
// 2 (a group: site 2 takes over site 1's committed registers on the lanes site 1 left without a
// hit), the code reads the committed instance's +60 and the triangle's +48 (the geometry
// index), its address from the base of the view the lane's site walked. Each walk counts its
// passes in a scalar from 0 and ends at the cap s66 (the constant buffer's +0x78, 0x940): site
// 0 sets a flag all ones there, sites 1 and 2 copy the count into v21, which the code after X
// tests; the query has no cap, the flag and the count are 0.
Entry {
    hash: 0xbe59_cd59_3738_e557,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Farther: view at table +0x00 (s[60:63], loaded at 0x948); the root pointer loaded at
        // 0xafc from header +48. Entered at 0xb98 (from the branch at 0xb88); 0xb90, which puts
        // EXEC back, only by the back edge from 0x1464; leaves to 0x1468, which puts back the
        // EXEC saved before the walk (s65). Node test at 0xe00: t max v15, origin v20 v22 v23,
        // direction v24 v25 v32. Instance mask: +48 against 0xd8000000 (0xf44). The cull
        // multiplier at 0x10c0 is 1: cull back faces. The opacity bits are the instance's flags
        // (0x10b8) and the triangle's opaque bit decides with them (0x1198, 0x11a4): no opacity
        // flag. A triangle is taken at 0 <= t < t max (0x1154, 0x1164). A commit does not end
        // the walk. The body runs from 0x11ac to the select at 0x130c, which commits where v45
        // is all ones. Committed: triangle pointer v16 and instance pointer v18 (0 before the
        // walk), t max v15, cap flag v37 (0xd7c). The candidate: t v35, triangle pointer v17,
        // instance pointer v19. The body reads the candidate instance's +52 and +60 and its
        // triangle's +48; after X the code reads the committed instance's +60 and the
        // triangle's +48.
        Site {
            entry: 0xb98,
            exit: 0x1468,
            test: 0xe00,
            bottom: None,
            ray: [15, 20, 22, 23, 24, 25, 32],
            view: 0x948,
            roots: &[0xafc],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd8,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (16, Meaning::Hit),
                (18, Meaning::Instance),
                (15, Meaning::CommittedTOrEntry),
                (37, Meaning::Zero),
            ],
            loads: &[(0x14f0, Field::Base), (0x1520, Field::Geometry)],
            body: Some(Body {
                c: 0x11ac,
                j: 0x130c,
                decision: 45,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(35, Meaning::T), (17, Meaning::Hit), (19, Meaning::Instance)],
                loads: &[
                    (0x11e0, Field::Contribution),
                    (0x1208, Field::Base),
                    (0x123c, Field::Geometry),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Nearer: view at table +0x20 (s[0:3], loaded at 0x163c); the root pointer loaded at
        // 0x16e0. Entered at 0x1728 (from the branch at 0x1718); 0x1720 only by the back edge
        // from 0x1fe4; leaves to 0x1fe8. Node test at 0x1980: t max v23 (site 0's t max, copied
        // at 0x16a4), origin v25 v27 v28, direction v29 v30 v32. Mask 0xd8 (0x1ac4); cull back
        // faces (0x1c3c); opacity as site 0 (0x1c34, 0x1d18, 0x1d24); t min 0 (0x1cd4, 0x1ce4).
        // The body runs from 0x1d2c to the select at 0x1e8c (v48 all ones commits). Committed:
        // triangle pointer v16, instance pointer v19, t max v23, pass count v21 (the scalar
        // count s86, copied at 0x1730). The candidate: t v39, triangle pointer v22, instance
        // pointer v24. The body reads the candidate instance's +52 and +60 and its triangle's
        // +48. With the next site a group: its loads after X are those at the join (0x2a68,
        // 0x2a9c).
        Site {
            entry: 0x1728,
            exit: 0x1fe8,
            test: 0x1980,
            bottom: None,
            ray: [23, 25, 27, 28, 29, 30, 32],
            view: 0x163c,
            roots: &[0x16e0],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd8,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (16, Meaning::Hit),
                (19, Meaning::Instance),
                (23, Meaning::CommittedTOrEntry),
                (21, Meaning::Zero),
            ],
            loads: &[(0x2a68, Field::Base), (0x2a9c, Field::Geometry)],
            body: Some(Body {
                c: 0x1d2c,
                j: 0x1e8c,
                decision: 48,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(39, Meaning::T), (22, Meaning::Hit), (24, Meaning::Instance)],
                loads: &[
                    (0x1d60, Field::Contribution),
                    (0x1d88, Field::Base),
                    (0x1dbc, Field::Geometry),
                ],
                scalars: &[],
            }),
            group: &[2],
        },
        // The structure of site 0 again (its view load; the base read again at 0x205c), on the
        // lanes site 1 committed nothing, from where the ray leaves the sphere (v22): the root
        // pointer loaded at 0x208c. Entered at 0x2108 (from the branch at 0x20f8); 0x2100 only
        // by the back edge from 0x29c4; leaves to 0x29c8. Node test at 0x2360: t max v15 (what
        // is left of it, 0x204c), origin v25 v26 v27 (moved to the sphere's edge, 0x2080 to
        // 0x2088), direction v28 v29 v30. Mask 0xd8 (0x24a4); cull back faces (0x2620); opacity
        // as site 0 (0x2618, 0x26f8, 0x2704); t min 0 (0x26b4, 0x26c4). The body runs from
        // 0x270c to the select at 0x286c (v46 all ones commits). Committed: triangle pointer
        // v16 and instance pointer v19 (0, 0x20b0 and 0x20b4), t max v15, pass count v21 (the
        // scalar count s85, copied at 0x2110). The candidate: t v37, triangle pointer v23,
        // instance pointer v24. The body reads the candidate instance's +52 and +60 and its
        // triangle's +48.
        Site {
            entry: 0x2108,
            exit: 0x29c8,
            test: 0x2360,
            bottom: None,
            ray: [15, 25, 26, 27, 28, 29, 30],
            view: 0x948,
            roots: &[0x208c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd8,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (16, Meaning::Hit),
                (19, Meaning::Instance),
                (15, Meaning::CommittedTOrEntry),
                (21, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x270c,
                j: 0x286c,
                decision: 46,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(37, Meaning::T), (23, Meaning::Hit), (24, Meaning::Instance)],
                loads: &[
                    (0x2740, Field::Contribution),
                    (0x2768, Field::Base),
                    (0x279c, Field::Geometry),
                ],
                scalars: &[],
            }),
            group: &[1],
        },
    ],
}
