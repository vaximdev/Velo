// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 3d121c93c7f9a057 (wave32, 64-bit node tests): 36f04a4ed0ad1d9b's first and last walks,
// both of the view at table +0x60. Site 0 is a closest-hit search with every triangle
// non-opaque (opacity bits the constant 2), no culling, mask 0x48, whose body reads a record of
// a title buffer at the candidate instance's contribution plus its geometry index and decides
// by its flag bits and the face whether to commit; after X the code reads the committed
// instance's contribution and index and the triangle's geometry and primitive. Site 1 culls
// back faces and leaves opacity to the instance's flags and the triangle's opaque bit (an
// opaque triangle commits without the body); its body reads the candidate instance's +52, +60
// and +48 and its triangle's +48, and nothing after its X reads structure memory.
Entry {
    hash: 0x3d12_1c93_c7f9_a057,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x60 (s[28:31], loaded at 0xd4); the root pointer loaded at 0x468.
        // Entered at 0x520; leaves to 0x1000, which puts back the EXEC saved before the walk.
        // Node test at 0x788. Instance mask: +48 against 0x48000000 (0x8cc). No culling
        // (0xa40); force non-opaque (0xa44). A triangle is taken at 0 <= t < t max. The body
        // runs from 0xb54 to the select at 0xe8c (v59 all ones commits). Committed: triangle
        // pointer v18, instance pointer v13, t max v7, hit kind v17, barycentrics v6 and v5,
        // cap flag v43 (0x704). The candidate: t v41, hit kind v52, triangle pointer v12,
        // instance pointer v26. The body reads the candidate instance's +52, +60 (twice) and +48
        // (twice), its triangle's +48 and +52 or +56; after X the code reads the committed
        // instance's +52, +60 (three times) and +112 and the triangle's +48 (twice) and +52 or
        // +56.
        Site {
            entry: 0x520,
            exit: 0x1000,
            test: 0x788,
            bottom: None,
            ray: [7, 28, 31, 34, 27, 30, 32],
            view: 0xd4,
            roots: &[0x468],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x48,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (18, Meaning::Hit),
                (13, Meaning::Instance),
                (7, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (6, Meaning::BaryI),
                (5, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x1098, Field::Contribution),
                (0x10d8, Field::Base),
                (0x1108, Field::Geometry),
                (0x1150, Field::Base),
                (0x1180, Field::Geometry),
                (0x11d0, Field::InstanceIndex),
                (0x11f0, Field::Base),
                (0x1238, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xb54,
                j: 0xe8c,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (41, Meaning::T),
                    (52, Meaning::HitKind),
                    (12, Meaning::Hit),
                    (26, Meaning::Instance),
                ],
                loads: &[
                    (0xb8c, Field::Contribution),
                    (0xbb8, Field::Base),
                    (0xbe8, Field::Geometry),
                    (0xcec, Field::InstanceId),
                    (0xd6c, Field::Base),
                    (0xdb8, Field::Primitive),
                    (0xe24, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // The same view; the root pointer loaded at 0x1fcc. Entered at 0x2058; leaves to 0x2948,
        // which puts EXEC back. Node test at 0x22b8. Mask 0x58 (0x2404). The cull multiplier at
        // 0x2558 is 1: cull back faces. The opacity bits are the instance's flags (0x2550) and
        // the triangle's opaque bit decides with them (0x262c, 0x2638): no opacity flag. The
        // body runs from 0x2640 to the select at 0x27f4 (v47 all ones commits). Committed:
        // triangle pointer v21, t max v4. The candidate: t v36, triangle pointer v8, instance
        // pointer v19.
        Site {
            entry: 0x2058,
            exit: 0x2948,
            test: 0x22b8,
            bottom: None,
            ray: [4, 25, 26, 28, 20, 9, 27],
            view: 0xd4,
            roots: &[0x1fcc],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[(21, Meaning::Hit), (4, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x2640,
                j: 0x27f4,
                decision: 47,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(36, Meaning::T), (8, Meaning::Hit), (19, Meaning::Instance)],
                loads: &[
                    (0x2674, Field::Contribution),
                    (0x26a0, Field::Base),
                    (0x26d0, Field::Geometry),
                    (0x276c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
