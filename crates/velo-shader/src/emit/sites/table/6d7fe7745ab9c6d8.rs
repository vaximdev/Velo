// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 6d7fe7745ab9c6d8 (wave32, 64-bit node tests),
// the ray-traced reflections' V-buffer. Per thread a ray from the pixel, in the
// program's branches near queries of the first structure (view at table +0x20) and far
// queries of the second (+0x80), six walks in all. Each culls back faces (the cull
// multiplier folded into the triangle test is 1: 0x10a8, 0x2a40, 0x3d38, 0x55d8, 0x67b8,
// 0x7ee8), takes its instance mask from s52 (0xc5 or 0xd5, chosen in the prologue and made
// uniform by the readfirstlane at 0x46c; the walk tests it against the instance's +48
// shifted left 24), and is a closest-hit search whose body, for each non-opaque candidate,
// runs the title's alpha test (its records, a texture sample, and readfirstlane loops that
// serve one texture a pass) and commits where alpha is at least 0.1. Whether a candidate
// is opaque is the console's own test, with no ray flag over it: the instance's flags
// bits 2 and 3 (`v_and_b32 .., s16, .. src1_sel:BYTE_3`, s16 = 12) put into bits 4 and 5
// (`v_bfi_b32 .., 60, ..`), or'd with the triangle's +48 bit 0 and compared with 1
// (`v_and_or_b32 .., 1, ..` and `v_cmpx_ne_u32 exec, 1, ..`: the lanes left run the body
// at C): s_mov s16 0x106c, 0x2a04, 0x3cfc, 0x559c, 0x677c, 0x7eac; the flags' and 0x10a0,
// 0x2a38, 0x3d30, 0x55d0, 0x67b0, 0x7ee0; bfi 0x10bc, 0x2a54, 0x3d4c, 0x55ec, 0x67cc,
// 0x7efc; and_or 0x118c, 0x2b24, 0x3e1c, 0x56bc, 0x689c, 0x7fcc; cmpx 0x11b4, 0x2b4c,
// 0x3e44, 0x56e4, 0x68c4, 0x7ff4. So the six are queries that run their bodies: the
// host's instance and geometry flags say which candidates are not opaque. The 64-bit walk
// keeps each lane at its own instance, and the console runs a body with every lane that
// has a candidate at once: so does the query's loop, with no pass by instance
// (`Range::waterfall`); the body's readfirstlane loops each serve their lanes in turn
// (the resource tracking's waterfall proof), and its one bare readfirstlane (0x1768 in
// the first: the record's +16, a table offset) reads the first of those lanes, as on the
// console. The registers only the body writes, the nearest t of its records and their
// ID, are as on the console: that t is 0 at E, and the body's compare with it never takes
// a record. After each walk the code reads the committed hit's instance contribution,
// geometry, primitive, instance index, the triangle's corners (from the node's order byte
// at +60, quantised by the bottom structure's header +60 where its top byte is not 0) and
// the instance's object-to-world rows at +0, +16 and +32: from the corners and rows it
// makes the hit's geometric normal, turned by the hit kind. The corners are the host's
// copy of the triangle's, in its bottom level's space (`Field::TriangleVertex`: the
// first corner at the second load, 0x1ee8 in the first walk, the second at the first,
// 0x1ee0, the third at the third, 0x1ef0), or where the host has no copy three square to
// the ray, so the normal faces the ray's origin either way for a front face; the order
// byte becomes 0x09 (corners 0, 1, 2) and the header word 0 (`Field::Scale`: the copy's
// corners are floats, neither scaled nor turned). Sites 1 and 4, and 3 and 5, are pairs
// (groups of two): their loads after X are those after both, listed with the first. The
// seventh walk, of a third view (+0xe0), culls nothing and takes every triangle as not
// opaque; its body keeps the nearest front face's t and a back face commits.
Entry {
    hash: 0x6d7f_e774_5ab9_c6d8,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // First structure, near: view at table +0x20 (s[24:27], loaded at 0x5fc); the root
        // pointer loaded at 0x834. Entered at 0xb88 (from 0x8f4); leaves to 0x1c00, which
        // puts EXEC back. Node test at 0xdf4. Committed: triangle pointer v32, instance
        // pointer v37, t max v22, hit kind v31, the barycentrics v29 and v30 (selected at
        // J 0x1a8c from the candidate's I and J); v33 is all ones when the iteration cap
        // was reached.
        Site {
            entry: 0xb88,
            exit: 0x1c00,
            test: 0xdf4,
            bottom: None,
            ray: [22, 38, 39, 41, 42, 43, 49],
            view: 0x5fc,
            roots: &[0x834],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(52),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (32, Meaning::Hit),
                (37, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (31, Meaning::HitKind),
                (29, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0x1ca8, Field::Contribution),
                (0x1cd8, Field::Base),
                (0x1d08, Field::Geometry),
                (0x1d54, Field::Base),
                (0x1d84, Field::Geometry),
                (0x1dd0, Field::Base),
                (0x1e04, Field::TriangleOrder),
                (0x1ea0, Field::Scale),
                (0x1ee0, Field::TriangleVertex(0)),
                (0x1ee8, Field::TriangleVertex(3)),
                (0x1ef0, Field::TriangleVertex(6)),
                (0x210c, Field::ObjectToWorld(0)),
                (0x2120, Field::ObjectToWorld(4)),
                (0x212c, Field::ObjectToWorld(8)),
                (0x21ac, Field::InstanceIndex),
                (0x21d8, Field::Base),
                (0x2220, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x11bc,
                j: 0x1a8c,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (52, Meaning::T),
                    (62, Meaning::HitKind),
                    (25, Meaning::Hit),
                    (35, Meaning::Instance),
                    (60, Meaning::BaryI),
                    (61, Meaning::BaryJ),
                ],
                loads: &[
                    (0x11f4, Field::Contribution),
                    (0x1220, Field::Base),
                    (0x1250, Field::Geometry),
                    (0x12f4, Field::InstanceId),
                    (0x13b0, Field::InstanceId),
                    (0x1400, Field::Base),
                    (0x1430, Field::Geometry),
                    (0x1490, Field::Base),
                    (0x14d8, Field::Primitive),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Second structure, far: view at table +0x80 (s[28:31], loaded at 0x604); the root
        // pointer loaded at 0x2458. Entered at 0x2530; leaves to 0x36d0. Node test at
        // 0x278c. Committed: triangle pointer v33, instance pointer v37, t max v39, hit
        // kind v32, barycentrics v28 and v29, cap flag v38. With site 4 a pair.
        Site {
            entry: 0x2530,
            exit: 0x36d0,
            test: 0x278c,
            bottom: None,
            ray: [39, 43, 44, 46, 47, 48, 55],
            view: 0x604,
            roots: &[0x2458],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(52),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (37, Meaning::Instance),
                (39, Meaning::CommittedTOrEntry),
                (32, Meaning::HitKind),
                (28, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (38, Meaning::Zero),
            ],
            loads: &[
                (0x73fc, Field::Contribution),
                (0x742c, Field::Base),
                (0x7460, Field::Geometry),
                (0x74a8, Field::Base),
                (0x74dc, Field::Geometry),
                (0x7520, Field::Base),
                (0x7560, Field::Scale),
                (0x7568, Field::TriangleOrder),
                (0x7640, Field::TriangleVertex(0)),
                (0x765c, Field::TriangleVertex(3)),
                (0x7664, Field::TriangleVertex(6)),
                (0x7874, Field::ObjectToWorld(0)),
                (0x788c, Field::ObjectToWorld(4)),
                (0x7898, Field::ObjectToWorld(8)),
                (0x7918, Field::InstanceIndex),
                (0x7944, Field::Base),
                (0x798c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2b54,
                j: 0x355c,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (57, Meaning::T),
                    (67, Meaning::HitKind),
                    (21, Meaning::Hit),
                    (41, Meaning::Instance),
                    (65, Meaning::BaryI),
                    (66, Meaning::BaryJ),
                ],
                loads: &[
                    (0x2b8c, Field::Contribution),
                    (0x2bb8, Field::Base),
                    (0x2be8, Field::Geometry),
                    (0x2c84, Field::InstanceId),
                    (0x2d0c, Field::Base),
                    (0x2d54, Field::Primitive),
                    (0x2dd4, Field::InstanceId),
                    (0x2e70, Field::InstanceId),
                    (0x2ec0, Field::Base),
                    (0x2ef0, Field::Geometry),
                    (0x2f4c, Field::Base),
                    (0x2f98, Field::Primitive),
                ],
                scalars: &[],
            }),
            group: &[4],
        },
        // First structure, near: the view load of site 0; the root
        // pointer loaded at 0xab8. Entered at 0x3818 (from 0xb7c); leaves to 0x47a0. Node
        // test at 0x3a84. Committed: triangle pointer v31, instance pointer v33, t max
        // v22, hit kind v30, barycentrics v28 and v29, cap flag v32.
        Site {
            entry: 0x3818,
            exit: 0x47a0,
            test: 0x3a84,
            bottom: None,
            ray: [22, 37, 39, 40, 41, 42, 48],
            view: 0x5fc,
            roots: &[0xab8],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(52),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (31, Meaning::Hit),
                (33, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (30, Meaning::HitKind),
                (28, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x4848, Field::Contribution),
                (0x4878, Field::Base),
                (0x48a8, Field::Geometry),
                (0x48f4, Field::Base),
                (0x4924, Field::Geometry),
                (0x4970, Field::Base),
                (0x49a4, Field::Scale),
                (0x49ac, Field::TriangleOrder),
                (0x4a80, Field::TriangleVertex(0)),
                (0x4a88, Field::TriangleVertex(3)),
                (0x4a98, Field::TriangleVertex(6)),
                (0x4ca8, Field::ObjectToWorld(0)),
                (0x4cbc, Field::ObjectToWorld(4)),
                (0x4cc8, Field::ObjectToWorld(8)),
                (0x4d48, Field::InstanceIndex),
                (0x4d74, Field::Base),
                (0x4dbc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x3e4c,
                j: 0x462c,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (51, Meaning::T),
                    (61, Meaning::HitKind),
                    (25, Meaning::Hit),
                    (35, Meaning::Instance),
                    (59, Meaning::BaryI),
                    (60, Meaning::BaryJ),
                ],
                loads: &[
                    (0x3e84, Field::Contribution),
                    (0x3eb0, Field::Base),
                    (0x3ee0, Field::Geometry),
                    (0x3fb0, Field::Base),
                    (0x3ff8, Field::Primitive),
                    (0x460c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Second structure, far: the view load of site 1; the root
        // pointer loaded at 0x4ff4. Entered at 0x50c8; leaves to 0x6160. Node test at
        // 0x5324. Committed: triangle pointer v33, instance pointer v37, t max v38, hit
        // kind v32, barycentrics v28 and v29, cap flag v36. With site 5 a pair.
        Site {
            entry: 0x50c8,
            exit: 0x6160,
            test: 0x5324,
            bottom: None,
            ray: [38, 42, 44, 45, 46, 48, 53],
            view: 0x604,
            roots: &[0x4ff4],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(52),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (37, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (32, Meaning::HitKind),
                (28, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (36, Meaning::Zero),
            ],
            loads: &[
                (0x8a50, Field::Contribution),
                (0x8a80, Field::Base),
                (0x8ab4, Field::Geometry),
                (0x8afc, Field::Base),
                (0x8b30, Field::Geometry),
                (0x8b7c, Field::Base),
                (0x8bc0, Field::Scale),
                (0x8bc8, Field::TriangleOrder),
                (0x8c9c, Field::TriangleVertex(0)),
                (0x8ca4, Field::TriangleVertex(3)),
                (0x8cb8, Field::TriangleVertex(6)),
                (0x8ec8, Field::ObjectToWorld(0)),
                (0x8ee0, Field::ObjectToWorld(4)),
                (0x8eec, Field::ObjectToWorld(8)),
                (0x8f6c, Field::InstanceIndex),
                (0x8f98, Field::Base),
                (0x8fe0, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x56ec,
                j: 0x5fec,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (56, Meaning::T),
                    (66, Meaning::HitKind),
                    (21, Meaning::Hit),
                    (40, Meaning::Instance),
                    (64, Meaning::BaryI),
                    (65, Meaning::BaryJ),
                ],
                loads: &[
                    (0x5724, Field::Contribution),
                    (0x5750, Field::Base),
                    (0x5780, Field::Geometry),
                    (0x5854, Field::Base),
                    (0x589c, Field::Primitive),
                    (0x5e9c, Field::Base),
                    (0x5ee4, Field::Primitive),
                    (0x5f64, Field::InstanceId),
                    (0x5fcc, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[5],
        },
        // First structure, near: the view load of site 0; the root
        // pointer loaded at 0x37a8. Entered at 0x62a8 (from 0x3808); leaves to 0x7320. Node
        // test at 0x6504. Committed: triangle pointer v33, instance pointer v37, t max v40,
        // hit kind v32, barycentrics v28 and v29, cap flag v38. Its loads are site 1's.
        Site {
            entry: 0x62a8,
            exit: 0x7320,
            test: 0x6504,
            bottom: None,
            ray: [40, 42, 43, 49, 50, 51, 52],
            view: 0x5fc,
            roots: &[0x37a8],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(52),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (37, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (32, Meaning::HitKind),
                (28, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (38, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x68cc,
                j: 0x71ac,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (55, Meaning::T),
                    (65, Meaning::HitKind),
                    (39, Meaning::Hit),
                    (41, Meaning::Instance),
                    (63, Meaning::BaryI),
                    (64, Meaning::BaryJ),
                ],
                loads: &[
                    (0x6904, Field::Contribution),
                    (0x6930, Field::Base),
                    (0x6960, Field::Geometry),
                    (0x6a3c, Field::InstanceId),
                    (0x6ac0, Field::InstanceId),
                    (0x6b10, Field::Base),
                    (0x6b40, Field::Geometry),
                    (0x6ba0, Field::Base),
                    (0x6be8, Field::Primitive),
                ],
                scalars: &[],
            }),
            group: &[1],
        },
        // First structure, near: the view load of site 0; the root
        // pointer loaded at 0x6238. Entered at 0x79d8 (from 0x6298); leaves to 0x8970. Node
        // test at 0x7c34. Committed: triangle pointer v33, instance pointer v37, t max v40,
        // hit kind v32, barycentrics v28 and v29, cap flag v36. Its loads are site 3's.
        Site {
            entry: 0x79d8,
            exit: 0x8970,
            test: 0x7c34,
            bottom: None,
            ray: [40, 46, 47, 48, 49, 50, 51],
            view: 0x5fc,
            roots: &[0x6238],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(52),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (37, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (32, Meaning::HitKind),
                (28, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (36, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x7ffc,
                j: 0x87fc,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (54, Meaning::T),
                    (64, Meaning::HitKind),
                    (38, Meaning::Hit),
                    (41, Meaning::Instance),
                    (62, Meaning::BaryI),
                    (63, Meaning::BaryJ),
                ],
                loads: &[
                    (0x8034, Field::Contribution),
                    (0x8060, Field::Base),
                    (0x8090, Field::Geometry),
                    (0x8160, Field::Base),
                    (0x81a8, Field::Primitive),
                    (0x87ac, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[3],
        },
        // Third view at table +0xe0 (s[12:15], loaded at 0xa274); the root pointer loaded
        // at 0xa2f4. Entered at 0xa338 (from 0xa32c); leaves to 0xaab8, which puts EXEC
        // back. Node test at 0xa5a4. Mask 0xff (+48 above 0xffffff, 0xa6e4); no culling
        // (0xa850); force non-opaque (the opacity bits 2, 0xa854). The body, from 0xa954
        // to the select at 0xa968, keeps the nearest front face's t in v13 and commits
        // where the hit kind v53 is not 0xfe, a back face; it XORs the instance's
        // counter-clockwise bit v55 into the kind from the denominator's sign v53 itself.
        // Committed: triangle pointer v20, t max v12, cap flag v52. The candidate: t v49,
        // the kind v53, the bit v55 (0), triangle pointer v16.
        Site {
            entry: 0xa338,
            exit: 0xaab8,
            test: 0xa5a4,
            bottom: None,
            ray: [12, 31, 33, 39, 30, 32, 38],
            view: 0xa274,
            roots: &[0xa2f4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(20, Meaning::Hit), (12, Meaning::CommittedTOrEntry), (52, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0xa954,
                j: 0xa968,
                decision: 53,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (49, Meaning::T),
                    (53, Meaning::HitKind),
                    (55, Meaning::Zero),
                    (16, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
