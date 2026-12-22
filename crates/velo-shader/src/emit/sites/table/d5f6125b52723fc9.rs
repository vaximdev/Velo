// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// d5f6125b52723fc9 (wave64, 64-bit node tests), the
// screen probes' rays as f22a traces them (its sites in other registers, the views at other
// places of the table). A lane is one ray of a screen probe: its origin the probe's position
// moved 1e-4 along the direction, its direction decoded from the ray's word, t max from a
// cascade search (10000 when negative); lanes whose origin or direction is NaN or infinite
// trace nothing. Lanes whose position (v9 v10 v11) is farther from 0 than the radius |s74|
// (0x608) trace the structure at table +0 alone (site 0); the others trace the one at
// table +0x20 (site 1) and, where that commits nothing, the +0 one again from where the ray
// leaves the sphere with what is left of t max (site 2). Sites 0 to 2 are closest-hit
// searches that cull back faces, with the instance's flags and the triangle's opaque bit
// deciding opacity as D3D12 does; a non-opaque candidate goes to a body that reads a record
// of a title buffer at the candidate instance's contribution plus its geometry index and
// decides by its flag bits whether to commit, keeping the nearest t of some rejected classes
// (some with the instance's ID) in registers of its own for the code after X. After them the
// code reads the committed instance's contribution and index and the triangle's geometry and
// primitive. Then the structure at table +0x80 is traced from the probe's position on the
// lanes with no hit or capped (site 3) and, on lanes site 1 hit, again (site 4): both with
// every triangle non-opaque and no culling, a body inside one block that keeps the nearest
// front face's t and commits a back face. Each walk counts its passes in a scalar from 0 and
// leaves at the cap s72 (a constant-buffer word, loaded at 0x5b8): sites 0, 3 and 4 set a
// flag all ones there, which the code after X reads, and sites 1 and 2 keep the count in v22,
// which the code after both compares with the cap (0x2c64). The query has no cap: the flag
// and the count are 0, as f22a's.
//
// A wave64 program: on the host each console wave is two host waves of 32. The queries and
// the bodies are per lane (no first lane's read, no LDS access in them); the stack marks the
// code before each E writes to LDS (0x848, 0x16dc, 0x228c, 0x2f90, 0x38d8) stay, read by
// nothing.
Entry {
    hash: 0xd5f6_125b_5272_3fc9,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Outside the sphere: view at table +0 (s[40:43], loaded at 0xfc); the root pointer
        // loaded at 0x798 from header +48. Entered at 0x868 (from 0x858); 0x860, which puts
        // EXEC back, only by the back edge from 0x11c4; leaves to 0x11c8, which puts back the
        // EXEC saved before the walk (s[54:55], 0x844). Node test at 0xad0: t max v25, origin
        // v30 v32 v38, direction v23 v29 v33 (copies of v13 v15 v16 and v6 v7 v8, made again on
        // leaving an instance). Instance mask: +48 against 0xda000000 (0xc14). The cull
        // multiplier at 0xd88 is 1: cull back faces. The opacity bits are the instance's flags
        // (0xd80) and the triangle's opaque bit decides with them (0xe6c, 0xe94), as D3D12
        // does: no opacity flag; an opaque triangle commits without the body. A triangle is
        // taken at 0 <= t < t max (0xe1c, 0xe2c). The body runs from 0xea0 to the select at
        // 0x1054, which commits where v56 is all ones. Committed: triangle pointer v27 and
        // instance pointer v28 (0 before the walk, 0x808 and 0x804), t max v25, hit kind v26
        // (0 before, 0x80c), the barycentrics v14 and v24 (0 before, 0x7f0 and 0x7e0); v42 is
        // all ones when the pass cap was reached (0xa4c). The candidate: t v41, triangle
        // pointer v17, instance pointer v19 (its hit kind, v52, only the select at J reads).
        // The body reads the candidate instance's +52, +60 and +48 and its triangle's +48;
        // after X the code reads the committed instance's +52, +60 (three times) and +112 and
        // the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x868,
            exit: 0x11c8,
            test: 0xad0,
            bottom: None,
            ray: [25, 30, 32, 38, 23, 29, 33],
            view: 0xfc,
            roots: &[0x798],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (27, Meaning::Hit),
                (28, Meaning::Instance),
                (25, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (14, Meaning::BaryI),
                (24, Meaning::BaryJ),
                (42, Meaning::Zero),
            ],
            loads: &[
                (0x1264, Field::Contribution),
                (0x1290, Field::Base),
                (0x12c0, Field::Geometry),
                (0x130c, Field::Base),
                (0x133c, Field::Geometry),
                (0x1388, Field::InstanceIndex),
                (0x13bc, Field::Base),
                (0x13fc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xea0,
                j: 0x1054,
                decision: 56,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (41, Meaning::T),
                    (17, Meaning::Hit),
                    (19, Meaning::Instance),
                ],
                loads: &[
                    (0xed4, Field::Contribution),
                    (0xf00, Field::Base),
                    (0xf30, Field::Geometry),
                    (0xfcc, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Inside the sphere: view at table +0x20 (s[0:3], loaded at 0x15d8); the root pointer
        // loaded at 0x167c. Entered at 0x16f8 (from 0x16ec); 0x16f0 only by the back edge from
        // 0x216c; leaves to 0x2170, which puts back the EXEC saved before the walk (s[52:53],
        // 0x1698). Node test at 0x1950: t max v34, origin v26 v39 v40, direction v41 v42 v43
        // (copies of v15 v16 v17 and v6 v7 v8). Mask 0xda (0x1a94); cull back faces (0x1c10);
        // opacity as site 0 (0x1c08, 0x1cf4, 0x1d1c). Taken at 0 <= t < t max (0x1ca4,
        // 0x1cb4). The body runs from 0x1d28 to the select at 0x1ffc (v65 all ones commits).
        // Committed: triangle pointer v32, instance pointer v33 (0 before the walk, 0x16c0 and
        // 0x16c4), t max v34, hit kind v27, barycentrics v30 and v31 (0 before, 0x16bc,
        // 0x16d4, 0x16d8), pass count v22 (s75, 0x1700). The candidate: t v49, triangle
        // pointer v13, instance pointer v14. The body reads the candidate instance's +52, +60
        // (twice) and +48 (twice), its triangle's +48 and +52 or +56. With the next site a
        // pair: its loads after X are those after both, at the view each lane's walk used
        // (v38 v39, 0x217c and 0x2c08).
        Site {
            entry: 0x16f8,
            exit: 0x2170,
            test: 0x1950,
            bottom: None,
            ray: [34, 26, 39, 40, 41, 42, 43],
            view: 0x15d8,
            roots: &[0x167c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (32, Meaning::Hit),
                (33, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (27, Meaning::HitKind),
                (30, Meaning::BaryI),
                (31, Meaning::BaryJ),
                (22, Meaning::Zero),
            ],
            loads: &[
                (0x2cd0, Field::Contribution),
                (0x2cfc, Field::Base),
                (0x2d30, Field::Geometry),
                (0x2d78, Field::Base),
                (0x2dac, Field::Geometry),
                (0x2df8, Field::InstanceIndex),
                (0x2e2c, Field::Base),
                (0x2e6c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1d28,
                j: 0x1ffc,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (49, Meaning::T),
                    (13, Meaning::Hit),
                    (14, Meaning::Instance),
                ],
                loads: &[
                    (0x1d5c, Field::Contribution),
                    (0x1d88, Field::Base),
                    (0x1db8, Field::Geometry),
                    (0x1e54, Field::InstanceId),
                    (0x1ed4, Field::Base),
                    (0x1f20, Field::Primitive),
                    (0x1f9c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[2],
        },
        // The structure of site 0 again, on the lanes the previous site committed nothing
        // (0x21a0), from where the ray leaves the sphere: view s[40:41] of the load at 0xfc;
        // the root pointer loaded at 0x2240. Entered at 0x22a8 (from 0x229c); 0x22a0 only by
        // the back edge from 0x2bfc; leaves to 0x2c00, which puts back the EXEC saved before
        // the walk (s[40:41], 0x2280). Node test at 0x2500: t max v23 (v25 less the sphere's
        // exit distance v35, 0x21f0), origin v26 v34 v40 (v15 v16 v17 moved v35 along the
        // direction, 0x2234), direction v41 v42 v43. Mask 0xda (0x2644); cull back faces
        // (0x27c0); opacity as site 0 (0x27b8, 0x28a4, 0x28cc). Taken at 0 <= t < t max
        // (0x2854, 0x2864). The body runs from 0x28d8 to the select at 0x2a8c (v57 all ones
        // commits); it starts from the registers the previous site's body kept. Committed as
        // the previous site (entering with its hit kind and barycentrics), t max v23, pass
        // count v22 (s74, 0x22b0). The candidate: t v46, triangle pointer v24, instance
        // pointer v25. The body reads the candidate instance's +52, +60 and +48 and its
        // triangle's +48.
        Site {
            entry: 0x22a8,
            exit: 0x2c00,
            test: 0x2500,
            bottom: None,
            ray: [23, 26, 34, 40, 41, 42, 43],
            view: 0xfc,
            roots: &[0x2240],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (32, Meaning::Hit),
                (33, Meaning::Instance),
                (23, Meaning::CommittedTOrEntry),
                (27, Meaning::HitKind),
                (30, Meaning::BaryI),
                (31, Meaning::BaryJ),
                (22, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x28d8,
                j: 0x2a8c,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (46, Meaning::T),
                    (24, Meaning::Hit),
                    (25, Meaning::Instance),
                ],
                loads: &[
                    (0x290c, Field::Contribution),
                    (0x2938, Field::Base),
                    (0x2968, Field::Geometry),
                    (0x2a44, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[1],
        },
        // The structure at table +0x80 (s[32:35], loaded at 0xec) from the probe's position,
        // on the lanes with no hit or capped (0x2eb4 to 0x2ed0); the root pointer loaded at
        // 0x2f1c. Entered at 0x2fb0 (from 0x2fa0); 0x2fa8 only by the back edge from 0x372c;
        // leaves to 0x3730, which puts back the EXEC saved before the walk (s[44:45],
        // 0x2f8c). Node test at 0x321c: t max v25 (10000, 0x2f44), origin v32 v34 v41,
        // direction v31 v33 v36 (copies of v9 v10 v11 and v6 v7 v8). Instance mask: any bit of
        // +48's top byte (0x335c): 0xff. The cull multiplier at 0x34c8 is 0: no culling. The
        // opacity bits are the constant 2 (0x34cc): force non-opaque. A triangle is taken at
        // 0 <= t < t max (0x355c, 0x356c). The non-opaque path is code inside one block: it
        // keeps the nearest front face's t in v26 and commits a back face. The body runs from
        // 0x35cc to the select at 0x35e0, which takes the candidate's triangle pointer where
        // the hit kind v48 is not 0xfe. Before the body the walk has the kind from the
        // denominator's sign in v48 (0x35c4) and the instance's counter-clockwise bit in v50
        // (0x35bc), which the body XORs together. Committed: triangle pointer v29 (0 before
        // the walk, 0x2f50), t max v25, cap flag v47 (0x3194). The candidate: t v44, the kind
        // v48, the bit v50 (0: the query's front face holds the instance's winding), triangle
        // pointer v27. Nothing reads structure memory outside the walk but the root.
        Site {
            entry: 0x2fb0,
            exit: 0x3730,
            test: 0x321c,
            bottom: None,
            ray: [25, 32, 34, 41, 31, 33, 36],
            view: 0xec,
            roots: &[0x2f1c],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(29, Meaning::Hit), (25, Meaning::CommittedTOrEntry), (47, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x35cc,
                j: 0x35e0,
                decision: 48,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (44, Meaning::T),
                    (48, Meaning::HitKind),
                    (50, Meaning::Zero),
                    (27, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
        // The structure of site 3 again, on the other lanes where the hit came from site 1 and
        // s73 is 0 (0x37f0 to 0x3830): view s[32:33] of the load at 0xec; the root pointer
        // loaded at 0x3864. Entered at 0x38f8 (from 0x38e8); 0x38f0 only by the back edge from
        // 0x4074; leaves to 0x4078, which puts back the EXEC saved before the walk (s[38:39],
        // 0x38d4). Node test at 0x3b64: t max v27 (10000, 0x388c), origin v34 v36 v43,
        // direction v33 v35 v38 (copies of v9 v10 v11 and v6 v7 v8). Mask 0xff (0x3ca4); no
        // culling (0x3e10); force non-opaque (0x3e14). Taken at 0 <= t < t max (0x3ea4,
        // 0x3eb4). As site 3: the body, from 0x3f14 to the select at 0x3f28, keeps the nearest
        // front face's t in v28 and commits where the hit kind v50 is not 0xfe, a back face.
        // Committed: triangle pointer v31 (0 before the walk, 0x3898), t max v27, cap flag v49
        // (0x3adc). The candidate: t v46, the kind v50, the bit v52 (0), triangle pointer v29.
        Site {
            entry: 0x38f8,
            exit: 0x4078,
            test: 0x3b64,
            bottom: None,
            ray: [27, 34, 36, 43, 33, 35, 38],
            view: 0xec,
            roots: &[0x3864],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(31, Meaning::Hit), (27, Meaning::CommittedTOrEntry), (49, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x3f14,
                j: 0x3f28,
                decision: 50,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (46, Meaning::T),
                    (50, Meaning::HitKind),
                    (52, Meaning::Zero),
                    (29, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
