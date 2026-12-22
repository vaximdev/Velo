// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// f22a76fcb967ee59 (wave32, 64-bit node
// tests). A lane is one ray of a screen probe: its origin the probe's position, its direction
// decoded from the ray's word, t max from a cascade search (10000 when negative). Lanes outside
// a sphere trace the structure at s5-table +0x20 alone (site 1); the others trace the one at
// +0x60 (site 2) and, where that commits nothing, the +0x20 one again from where the ray leaves
// the sphere with what is left of t max (site 3). Sites 1 to 3 are closest-hit searches that
// cull back faces, with the instance's flags and the triangle's opaque bit deciding opacity as
// D3D12 does; a non-opaque candidate goes to a body that reads a record of a title buffer at the
// candidate instance's contribution plus its geometry index and decides by its flag bits whether
// to commit, keeping the nearest t of some rejected classes (some with the instance's ID or a
// word of the record index and primitive index) in registers of its own for the code after X.
// After sites 1 to 3 the code reads the committed instance's contribution and index and the
// triangle's geometry and primitive (by the pointer's kind). Then, on the lanes with no hit, the
// structure at +0xc0 is traced (site 4), and on the lanes site 2 hit, the same structure again
// (site 5): both with every triangle non-opaque and no culling, a body inside one block that
// keeps the nearest front face's t and commits a back face, as 3592's site 7.
Entry {
    hash: 0xf22a_76fc_b967_ee59,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Outside the sphere: view at table +0x20 (s[20:23], loaded at 0x600); the root pointer
        // loaded at 0x7e8 from header +48. Entered at 0x8b0 (from 0x8a0); 0x8a8, which puts EXEC
        // back, only by the back edge from 0x120c (and from a block nothing reaches); leaves to
        // 0x1210, which puts back the EXEC saved before the walk. Node test at 0xb1c. Instance
        // mask: +48 against 0xda000000 (0xc5c). The cull multiplier at 0xdd0 is 1: cull back
        // faces. The opacity bits are the instance's flags (0xdc8) and the triangle's opaque bit
        // decides with them (0xeb4, 0xedc), as D3D12 does: no opacity flag; an opaque triangle
        // commits without the body. A triangle is taken at 0 <= t < t max (0xe64, 0xe74). The
        // body runs from 0xee4 to the select at 0x109c, which commits where v59 is all ones.
        // Committed: triangle pointer v30 and instance pointer v31 (0 before the walk), t max
        // v28, hit kind v29, the barycentrics v17 and v27 (0 before the walk); v45 is all ones
        // when the iteration cap was reached. The candidate: t v44, triangle pointer v20,
        // instance pointer v22 (its hit kind, v55, only the select at J reads: the body
        // decides by the record alone). The body reads the candidate instance's +52, +60 and
        // +48 and its triangle's +48; after X the code reads the committed instance's +52, +60
        // (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x8b0,
            exit: 0x1210,
            test: 0xb1c,
            bottom: None,
            ray: [28, 33, 35, 41, 26, 32, 36],
            view: 0x600,
            roots: &[0x7e8],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (28, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (17, Meaning::BaryI),
                (27, Meaning::BaryJ),
                (45, Meaning::Zero),
            ],
            loads: &[
                (0x12ac, Field::Contribution),
                (0x12d8, Field::Base),
                (0x1308, Field::Geometry),
                (0x1354, Field::Base),
                (0x1384, Field::Geometry),
                (0x13d0, Field::InstanceIndex),
                (0x1404, Field::Base),
                (0x1444, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xee4,
                j: 0x109c,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (44, Meaning::T),
                    (20, Meaning::Hit),
                    (22, Meaning::Instance),
                ],
                loads: &[
                    (0xf1c, Field::Contribution),
                    (0xf48, Field::Base),
                    (0xf78, Field::Geometry),
                    (0x1014, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Inside the sphere: view at table +0x60 (s[24:27], loaded at 0x1620); the root pointer
        // loaded at 0x16c4. Entered at 0x1738 (from 0x172c); 0x1730 only by the back edge from
        // 0x21ac; leaves to 0x21b0, which puts EXEC back. Node test at 0x1994. Mask 0xda
        // (0x1ad4); cull back faces (0x1c50); opacity as site 1 (0x1c48, 0x1d34, 0x1d5c). The
        // body runs from 0x1d64 to the select at 0x203c (v68 all ones commits). Committed:
        // triangle pointer v35, instance pointer v36, t max v37, hit kind v30, barycentrics v33
        // and v34, iteration count v25. The candidate: t v52, triangle pointer v17, instance
        // pointer v26. The body reads the candidate instance's +52, +60 (twice) and +48
        // (twice), its triangle's +48 and +52 or +56. With the next site a pair: its loads after
        // X are those after both.
        Site {
            entry: 0x1738,
            exit: 0x21b0,
            test: 0x1994,
            bottom: None,
            ray: [37, 29, 42, 43, 44, 45, 46],
            view: 0x1620,
            roots: &[0x16c4],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (35, Meaning::Hit),
                (36, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (30, Meaning::HitKind),
                (33, Meaning::BaryI),
                (34, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[
                (0x2d10, Field::Contribution),
                (0x2d3c, Field::Base),
                (0x2d70, Field::Geometry),
                (0x2db8, Field::Base),
                (0x2dec, Field::Geometry),
                (0x2e38, Field::InstanceIndex),
                (0x2e6c, Field::Base),
                (0x2eac, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1d64,
                j: 0x203c,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (52, Meaning::T),
                    (17, Meaning::Hit),
                    (26, Meaning::Instance),
                ],
                loads: &[
                    (0x1d9c, Field::Contribution),
                    (0x1dc8, Field::Base),
                    (0x1df8, Field::Geometry),
                    (0x1e94, Field::InstanceId),
                    (0x1f14, Field::Base),
                    (0x1f60, Field::Primitive),
                    (0x1fdc, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[2],
        },
        // The structure of site 1 again, on the lanes the previous site committed nothing, from
        // where the ray leaves the sphere: the view load of site 1; the root pointer loaded at
        // 0x2280. Entered at 0x22e8 (from 0x22dc); 0x22e0 only by the back edge from 0x2c3c;
        // leaves to 0x2c40, which puts EXEC back. Node test at 0x2544. Mask 0xda (0x2684); cull
        // back faces (0x2800); opacity as site 1 (0x27f8, 0x28e4, 0x290c). The body runs from
        // 0x2914 to the select at 0x2acc (v60 all ones commits); it starts from the registers
        // the previous site's body kept. Committed as the previous site (entering with its
        // hit kind and barycentrics), t max v26. The candidate: t v49, triangle pointer v27,
        // instance pointer v28. The body reads the candidate instance's +52, +60
        // and +48 and its triangle's +48.
        Site {
            entry: 0x22e8,
            exit: 0x2c40,
            test: 0x2544,
            bottom: None,
            ray: [26, 29, 37, 43, 44, 45, 46],
            view: 0x600,
            roots: &[0x2280],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (35, Meaning::Hit),
                (36, Meaning::Instance),
                (26, Meaning::CommittedTOrEntry),
                (30, Meaning::HitKind),
                (33, Meaning::BaryI),
                (34, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2914,
                j: 0x2acc,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (49, Meaning::T),
                    (27, Meaning::Hit),
                    (28, Meaning::Instance),
                ],
                loads: &[
                    (0x294c, Field::Contribution),
                    (0x2978, Field::Base),
                    (0x29a8, Field::Geometry),
                    (0x2a84, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[1],
        },
        // The structure at table +0xc0 (s[20:23], loaded at 0x2ef4) from the probe's position,
        // on the lanes with no hit; the root pointer loaded at 0x2f6c. Entered at 0x2ff0 (from
        // 0x2fe4); 0x2fe8 only by the back edge from 0x3814; leaves to 0x3818, which puts EXEC
        // back. Node test at 0x329c. Instance mask: any bit of +48's top byte (0x3404): 0xff. The
        // cull multiplier at 0x357c is 0: no culling. The opacity bits are the constant 2
        // (0x3580): force non-opaque. A triangle is taken at 0 <= t < t max (0x361c, 0x362c).
        // The non-opaque path is code inside one block: it keeps the nearest front face's t in
        // v28 and commits a back face. The body runs from 0x3694 to the select at 0x36b0, which
        // takes the candidate's triangle pointer where the hit kind v50 is not 0xfe. Before the
        // body the walk has the kind from the denominator's sign in v50 and the instance's
        // counter-clockwise bit in v52, which the body XORs together. Committed: triangle
        // pointer v31, t max v16, cap flag v49. The candidate: t v46, the kind v50, the bit v52
        // (0: the query's front face holds the instance's winding), triangle pointer v29.
        // Nothing reads structure memory outside the walk but the root.
        Site {
            entry: 0x2ff0,
            exit: 0x3818,
            test: 0x329c,
            bottom: None,
            ray: [16, 34, 36, 43, 33, 35, 38],
            view: 0x2ef4,
            roots: &[0x2f6c],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(31, Meaning::Hit), (16, Meaning::CommittedTOrEntry), (49, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x3694,
                j: 0x36b0,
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
        // The structure of site 4 again, on the lanes site 2 hit: the view load of site 4; the
        // root pointer loaded at 0x3974. Entered at 0x39f8 (from 0x39ec); 0x39f0 only by the back
        // edge from 0x421c; leaves to 0x4220, which puts EXEC back. Node test at 0x3ca4. Mask
        // 0xff (0x3e0c); no culling (0x3f88); force non-opaque (0x3f8c). As site 4: the body,
        // from 0x409c to the select at 0x40b8, keeps the nearest front face's t in v30 and
        // commits where the hit kind v52 is not 0xfe, a back face; it XORs the instance's
        // counter-clockwise bit v54 into the kind from the denominator's sign v52 itself.
        // Committed: triangle pointer v33, t max v28, cap flag v51. The candidate: t v48, the
        // kind v52, the bit v54 (0), triangle pointer v31.
        Site {
            entry: 0x39f8,
            exit: 0x4220,
            test: 0x3ca4,
            bottom: None,
            ray: [28, 36, 38, 45, 35, 37, 40],
            view: 0x2ef4,
            roots: &[0x3974],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(33, Meaning::Hit), (28, Meaning::CommittedTOrEntry), (51, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x409c,
                j: 0x40b8,
                decision: 52,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (48, Meaning::T),
                    (52, Meaning::HitKind),
                    (54, Meaning::Zero),
                    (31, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
