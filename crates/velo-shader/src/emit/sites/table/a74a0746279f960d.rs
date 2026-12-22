// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// a74a0746279f960d (wave32, 64-bit node tests): b58eb3ca6ee46427 without the
// far structure, laid out as 0xaeb9_3e08_8825_0bd3 (aeb93e0888250bd3): the near
// structure (table +0x80) in a first phase (site 0) and again from a moved origin on the lanes
// the first left with no hit and no back face (site 1), each with the record-lookup body and
// the committed field loads after X; last the third view at table +0xc0 (site 2), whose body
// keeps the nearest front face's t and commits a back face.
Entry {
    hash: 0xa74a_0746_279f_960d,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Near structure, first phase: view at table +0x80 (s[52:55], loaded at 0x22c); the root
        // pointer loaded at 0x7d4. Entered at 0x8c0; leaves to 0x13a0, which puts back the EXEC
        // saved before the walk. Node test at 0xb28. Mask 0x58 (0xc6c); no culling (0xde0);
        // force non-opaque (0xde4). The body runs from 0xef4 to the select at 0x122c (v60 all
        // ones commits). Committed: triangle pointer v19, instance pointer v15, t max v5, hit
        // kind v24, barycentrics v23 and v22, cap flag v44 (0xaa4). The candidate: t v42, hit
        // kind v53, triangle pointer v7, instance pointer v27. The body reads the candidate
        // instance's +52, +60 (twice) and +48 (twice), its triangle's +48 and +52 or +56; after
        // X the code reads the committed instance's +52, +60 (three times) and +112 and the
        // triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x8c0,
            exit: 0x13a0,
            test: 0xb28,
            bottom: None,
            ray: [5, 30, 32, 35, 29, 31, 33],
            view: 0x22c,
            roots: &[0x7d4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (19, Meaning::Hit),
                (15, Meaning::Instance),
                (5, Meaning::CommittedTOrEntry),
                (24, Meaning::HitKind),
                (23, Meaning::BaryI),
                (22, Meaning::BaryJ),
                (44, Meaning::Zero),
            ],
            loads: &[
                (0x144c, Field::Contribution),
                (0x1478, Field::Base),
                (0x14a8, Field::Geometry),
                (0x14f0, Field::Base),
                (0x1520, Field::Geometry),
                (0x1568, Field::InstanceIndex),
                (0x1598, Field::Base),
                (0x15e0, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xef4,
                j: 0x122c,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (42, Meaning::T),
                    (53, Meaning::HitKind),
                    (7, Meaning::Hit),
                    (27, Meaning::Instance),
                ],
                loads: &[
                    (0xf2c, Field::Contribution),
                    (0xf58, Field::Base),
                    (0xf88, Field::Geometry),
                    (0x108c, Field::InstanceId),
                    (0x1110, Field::Base),
                    (0x1158, Field::Primitive),
                    (0x11c4, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Near structure, second phase: the view of site 0; the root pointer loaded at 0x1864.
        // Entered at 0x1918; leaves to 0x23f8, which puts EXEC back. Node test at 0x1b80. Mask
        // 0x58 (0x1cc4); no culling (0x1e38); force non-opaque (0x1e3c). The body runs from
        // 0x1f4c to the select at 0x2284 (v67 all ones commits). Committed: triangle pointer
        // v20, instance pointer v15, t max v5, hit kind v24, barycentrics v23 and v22, cap flag
        // v51 (0x1afc). The candidate: t v49, hit kind v60, triangle pointer v16, instance
        // pointer v34. The loads in the body and after X are as site 0's.
        Site {
            entry: 0x1918,
            exit: 0x23f8,
            test: 0x1b80,
            bottom: None,
            ray: [5, 37, 39, 46, 36, 38, 40],
            view: 0x22c,
            roots: &[0x1864],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (20, Meaning::Hit),
                (15, Meaning::Instance),
                (5, Meaning::CommittedTOrEntry),
                (24, Meaning::HitKind),
                (23, Meaning::BaryI),
                (22, Meaning::BaryJ),
                (51, Meaning::Zero),
            ],
            loads: &[
                (0x24a4, Field::Contribution),
                (0x24d0, Field::Base),
                (0x2500, Field::Geometry),
                (0x2548, Field::Base),
                (0x2578, Field::Geometry),
                (0x25c0, Field::InstanceIndex),
                (0x25f0, Field::Base),
                (0x2638, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1f4c,
                j: 0x2284,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (49, Meaning::T),
                    (60, Meaning::HitKind),
                    (16, Meaning::Hit),
                    (34, Meaning::Instance),
                ],
                loads: &[
                    (0x1f84, Field::Contribution),
                    (0x1fb0, Field::Base),
                    (0x1fe0, Field::Geometry),
                    (0x20e4, Field::InstanceId),
                    (0x2164, Field::Base),
                    (0x21b0, Field::Primitive),
                    (0x221c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Last, the third view at table +0xc0 (s[0:3], loaded at 0x3810); the root pointer loaded
        // at 0x3890. Entered at 0x38d0; leaves to 0x4050, which puts EXEC back. Node test at
        // 0x3b38. Mask 0xff (0x3c7c); no culling (0x3de8); force non-opaque (0x3dec). The body,
        // from 0x3eec to the select at 0x3f00, keeps the nearest front face's t in v24 and
        // commits where the hit kind v48 is not 0xfe, a back face; it XORs the instance's
        // counter-clockwise bit v50 into the kind from the denominator's sign v48 itself.
        // Committed: triangle pointer v28, t max v23, cap flag v47 (0x3ab4). The candidate: t
        // v44, the kind v48, the bit v50 (0), triangle pointer v27.
        Site {
            entry: 0x38d0,
            exit: 0x4050,
            test: 0x3b38,
            bottom: None,
            ray: [23, 32, 34, 41, 31, 33, 36],
            view: 0x3810,
            roots: &[0x3890],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(28, Meaning::Hit), (23, Meaning::CommittedTOrEntry), (47, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x3eec,
                j: 0x3f00,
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
    ],
}
