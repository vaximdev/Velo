// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 36f04a4ed0ad1d9b (wave32, 64-bit node tests). Per thread a ray from a cell
// of the view's grid along one of 16 directions, t max a constant (10000 when negative).
// Lanes outside a sphere trace the first structure alone (site 1); the others trace the
// second (site 2) and, where that commits nothing, the first again from where the ray
// leaves the sphere with what is left of t max (site 3); then every lane traces the
// second structure straight up (site 4). Four copies of one walk, each a closest-hit
// search with a candidate body: for each candidate the body reads a record of a title
// buffer at the instance's contribution plus the geometry index and decides by its flag
// bits and the face whether to commit; it keeps the nearest t of some rejected classes
// (some with the instance's ID or a record word) in registers of its own, which the code
// after X reads. A commit sets the committed registers from the candidate's and shortens
// t max; the walk goes on. The node tests' descriptors are constants made in the walk;
// nodes are addressed from the view's base address shifted plus the node pointer. After
// sites 1 to 3 the code reads the committed instance's contribution, its index, the
// triangle's geometry and primitive (by the pointer's kind) through the committed
// pointers, each a load whose address is the view's base plus the pointer's offset.
Entry {
    hash: 0x36f0_4a4e_d0ad_1d9b,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // First structure, alone: view at table +0x20 (s[12:15], loaded at 0x260); the
        // root pointer loaded at 0x470. Entered at 0x518 (from 0x508); 0x510, which puts
        // EXEC back, only by the back edge from 0xeec; leaves to 0xef0, which puts back
        // the EXEC saved before the walk. Node test at 0x780. Instance mask: +48 against
        // 0x48000000 (0x8c4). The cull multiplier at 0xa38 is 0: no culling. The walk's
        // opacity bits are the constant 2 (0xa3c), so every triangle goes to the body:
        // force non-opaque. A triangle is taken at 0 <= t < t max (0xac4, 0xadc). The
        // body runs from 0xb4c to the select at 0xd7c, which commits where v53 is all
        // ones. Committed: triangle pointer v18 and instance pointer v15 (0 before the
        // walk), t max v11, hit kind v16, the barycentrics v6 and v5 (0 before the walk);
        // v39 is all ones when the iteration cap was reached. The candidate: t v37, hit
        // kind v48, triangle pointer v19, instance pointer v21. The body reads the
        // candidate instance's +52 and +60 and its triangle's +48, and for one class
        // the instance's +48; after X the code reads the committed instance's +52, +60
        // (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x518,
            exit: 0xef0,
            test: 0x780,
            bottom: None,
            ray: [11, 25, 27, 30, 24, 26, 28],
            view: 0x260,
            roots: &[0x470],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x48,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (18, Meaning::Hit),
                (15, Meaning::Instance),
                (11, Meaning::CommittedTOrEntry),
                (16, Meaning::HitKind),
                (6, Meaning::BaryI),
                (5, Meaning::BaryJ),
                (39, Meaning::Zero),
            ],
            loads: &[
                (0xf84, Field::Contribution),
                (0xfb0, Field::Base),
                (0xfe0, Field::Geometry),
                (0x1028, Field::Base),
                (0x1058, Field::Geometry),
                (0x109c, Field::InstanceIndex),
                (0x10cc, Field::Base),
                (0x1114, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xb4c,
                j: 0xd7c,
                decision: 53,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(37, Meaning::T), (48, Meaning::HitKind), (19, Meaning::Hit), (21, Meaning::Instance)],
                loads: &[
                    (0xb84, Field::Contribution),
                    (0xbb0, Field::Base),
                    (0xbe0, Field::Geometry),
                    (0xce4, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Second structure: view at table +0x60 (s[28:31], loaded at 0x248); the root
        // pointer loaded at 0x1360. Entered at 0x1418 (from 0x1408); 0x1410 only by the
        // back edge from 0x1ee4; leaves to 0x1ee8, which puts EXEC back. Node test at
        // 0x1670. Mask 0x48 (0x17b4); no culling (0x1928); force non-opaque (0x192c). The
        // body runs from 0x1a3c to the select at 0x1d74 (v62 all ones commits).
        // Committed: triangle pointer v22, instance pointer v23, t max v28, hit kind v20,
        // barycentrics v6 and v5, iteration count v25. The candidate: t v45, hit kind v55,
        // triangle pointer v10, instance pointer v29. The body reads the candidate
        // instance's +52, +60 (twice) and +48 (twice), its triangle's +48 and +52 or +56.
        // With the next site a pair: its loads after X are those after both.
        Site {
            entry: 0x1418,
            exit: 0x1ee8,
            test: 0x1670,
            bottom: None,
            ray: [28, 33, 35, 37, 31, 34, 36],
            view: 0x248,
            roots: &[0x1360],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x48,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (22, Meaning::Hit),
                (23, Meaning::Instance),
                (28, Meaning::CommittedTOrEntry),
                (20, Meaning::HitKind),
                (6, Meaning::BaryI),
                (5, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[
                (0x2aa0, Field::Contribution),
                (0x2acc, Field::Base),
                (0x2afc, Field::Geometry),
                (0x2b44, Field::Base),
                (0x2b74, Field::Geometry),
                (0x2bc4, Field::InstanceIndex),
                (0x2bf0, Field::Base),
                (0x2c38, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1a3c,
                j: 0x1d74,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(45, Meaning::T), (55, Meaning::HitKind), (10, Meaning::Hit), (29, Meaning::Instance)],
                loads: &[
                    (0x1a74, Field::Contribution),
                    (0x1aa0, Field::Base),
                    (0x1ad0, Field::Geometry),
                    (0x1bd4, Field::InstanceId),
                    (0x1c54, Field::Base),
                    (0x1ca0, Field::Primitive),
                    (0x1d0c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[2],
        },
        // First structure again, on the lanes the second site committed nothing, from
        // where the ray leaves the sphere: the view load of site 1; the root pointer loaded
        // at 0x1fb0. Entered at 0x2020 (from 0x2014); 0x2018 only by the back edge from
        // 0x29dc; leaves to 0x29e0, which puts EXEC back. Node test at 0x2278. Mask 0x48
        // (0x23bc); no culling (0x2530); force non-opaque (0x2534). The body runs from
        // 0x2644 to the select at 0x286c (v57 all ones commits); it starts from the
        // registers the previous site's body kept. Committed as the previous site, t max
        // v27. The candidate: t v45, hit kind v55, triangle pointer v31, instance pointer
        // v32. The body reads the candidate instance's +52, +60 and +48 and its
        // triangle's +48.
        Site {
            entry: 0x2020,
            exit: 0x29e0,
            test: 0x2278,
            bottom: None,
            ray: [27, 37, 38, 39, 40, 41, 42],
            view: 0x260,
            roots: &[0x1fb0],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x48,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (22, Meaning::Hit),
                (23, Meaning::Instance),
                (27, Meaning::CommittedTOrEntry),
                (20, Meaning::HitKind),
                (6, Meaning::BaryI),
                (5, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2644,
                j: 0x286c,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(45, Meaning::T), (55, Meaning::HitKind), (31, Meaning::Hit), (32, Meaning::Instance)],
                loads: &[
                    (0x267c, Field::Contribution),
                    (0x26a8, Field::Base),
                    (0x26d8, Field::Geometry),
                    (0x281c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[1],
        },
        // Second structure, straight up from the cell: the view load of site 2; the root
        // pointer loaded at 0x39cc. Entered at 0x3a58 (from 0x3a48); 0x3a50 only by the
        // back edge from 0x4344; leaves to 0x4348, which puts EXEC back. Node test at
        // 0x3cb8. Mask: +48 against 0x58000000 (0x3e04). The cull multiplier at 0x3f58 is
        // 1: cull back faces. The opacity bits are the instance's flags (0x3f50) and the
        // triangle's opaque bit decides with them (0x402c, 0x4038), as D3D12 does: no
        // opacity flag. The body runs from 0x4040 to the select at 0x41f4 (v48 all ones
        // commits). Committed: triangle pointer v23, t max v4. The candidate: t v37,
        // triangle pointer v7, instance pointer v12. The body reads the candidate
        // instance's +52, +60 and +48 and its triangle's +48; nothing after X reads
        // structure memory.
        Site {
            entry: 0x3a58,
            exit: 0x4348,
            test: 0x3cb8,
            bottom: None,
            ray: [4, 26, 27, 29, 13, 8, 28],
            view: 0x248,
            roots: &[0x39cc],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[(23, Meaning::Hit), (4, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x4040,
                j: 0x41f4,
                decision: 48,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(37, Meaning::T), (7, Meaning::Hit), (12, Meaning::Instance)],
                loads: &[
                    (0x4074, Field::Contribution),
                    (0x40a0, Field::Base),
                    (0x40d0, Field::Geometry),
                    (0x416c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
