// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 08e50a381bf0a55d (wave32, 32-bit node tests: the top level
// walked by the whole wave together, the bottom level per lane): 0fa0a1fcb90a8d21's queries in
// other registers and views. By the uniform root constant s6 (s13, 0x44) one of two copies of
// the first query of the view at table +0x80 (site 0 when s6 is 2, else site 1: the branch at
// 0x684 to 0x1f1c), with the mask s12, the readfirstlane at 0x46c of the choice at 0x430 (0xc5
// when s6 is 2, else 0xd5); then, on the lanes of 0x5604, a query of the view at table +0xe0
// (site 2). Sites 0 and 1 cull back faces and run the same alpha-test bodies as 0fa0's (the
// non-opaque candidates of the cmpx at 0x12d0 and 0x2b68), with the same first-lane buffer
// loads, and the same reads after X. The third walk culls nothing, takes every triangle as not
// opaque, keeps the nearest front face's t, and a back face commits.
Entry {
    hash: 0x08e5_0a38_1bf0_a55d,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // s6 2: view at table +0x80 (s[24:27], loaded at 0x600); the root pointer loaded at
        // 0x81c. Entered at 0x8d8; leaves to 0x36b0. Top-level node test at 0x930, bottom-level
        // at 0xff8. Mask: +48 against the mask shifted left 24 (0xb28). Cull back faces
        // (0xf68); opacity the instance's flags (0xf74) and the triangle's bit. The body runs
        // from 0x12d8 (the non-opaque candidates) to the select at 0x1d14 (v66 all ones
        // commits). Committed: triangle pointer v33, instance pointer v42, t max v32, hit kind
        // v31, barycentrics v40 and v37 (selected at J from the candidate's), cap flag v21. The
        // candidate: t v60, barycentrics v61 and v62, triangle pointer v35.
        Site {
            entry: 0x8d8,
            exit: 0x36b0,
            test: 0x930,
            bottom: Some(0xff8),
            ray: [32, 19, 20, 24, 0, 7, 9],
            view: 0x600,
            roots: &[0x81c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(12),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (42, Meaning::Instance),
                (32, Meaning::CommittedTOrEntry),
                (31, Meaning::HitKind),
                (40, Meaning::BaryI),
                (37, Meaning::BaryJ),
                (21, Meaning::Zero),
            ],
            loads: &[
                (0x3780, Field::Contribution),
                (0x37ac, Field::Base),
                (0x37e0, Field::Geometry),
                (0x3828, Field::Base),
                (0x385c, Field::Geometry),
                (0x38a8, Field::Base),
                (0x38ec, Field::Scale),
                (0x38f4, Field::TriangleOrder),
                (0x39c8, Field::TriangleVertex(0)),
                (0x39d0, Field::TriangleVertex(3)),
                (0x39e4, Field::TriangleVertex(6)),
                (0x3bf0, Field::ObjectToWorld(0)),
                (0x3c08, Field::ObjectToWorld(4)),
                (0x3c14, Field::ObjectToWorld(8)),
                (0x3c94, Field::InstanceIndex),
                (0x3cc0, Field::Base),
                (0x3d08, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x12d8,
                j: 0x1d14,
                decision: 66,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(60, Meaning::T), (61, Meaning::BaryI), (62, Meaning::BaryJ), (35, Meaning::Hit)],
                loads: &[
                    (0x1308, Field::Contribution),
                    (0x133c, Field::Base),
                    (0x136c, Field::Geometry),
                    (0x1410, Field::InstanceId),
                    (0x14a0, Field::Base),
                    (0x14e8, Field::Primitive),
                    (0x1564, Field::InstanceId),
                    (0x1608, Field::InstanceId),
                    (0x1654, Field::Base),
                    (0x1684, Field::Geometry),
                    (0x16f0, Field::Base),
                    (0x1738, Field::Primitive),
                ],
                scalars: &[(3, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (73, Meaning::Instance)],
            }),
            group: &[],
        },
        // Otherwise: view at table +0x80 (s[24:27], loaded at 0x600); the root pointer loaded
        // at 0x20b0. Entered at 0x2170; leaves to 0x3d68. Top-level node test at 0x21c8,
        // bottom-level at 0x2890. Mask: +48 against the mask shifted left 24 (0x23c0). Cull
        // back faces (0x2800); opacity the instance's flags (0x280c) and the triangle's bit.
        // The body runs from 0x2b70 (the non-opaque candidates) to the select at 0x347c (v64
        // all ones commits). Committed: triangle pointer v37, instance pointer v41, t max v32,
        // hit kind v31, barycentrics v33 and v38 (selected at J from the candidate's), cap flag
        // v21. The candidate: t v58, barycentrics v59 and v60, triangle pointer v34.
        Site {
            entry: 0x2170,
            exit: 0x3d68,
            test: 0x21c8,
            bottom: Some(0x2890),
            ray: [32, 19, 20, 24, 0, 7, 9],
            view: 0x600,
            roots: &[0x20b0],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(12),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (37, Meaning::Hit),
                (41, Meaning::Instance),
                (32, Meaning::CommittedTOrEntry),
                (31, Meaning::HitKind),
                (33, Meaning::BaryI),
                (38, Meaning::BaryJ),
                (21, Meaning::Zero),
            ],
            loads: &[
                (0x3e3c, Field::Contribution),
                (0x3e68, Field::Base),
                (0x3e9c, Field::Geometry),
                (0x3ee4, Field::Base),
                (0x3f18, Field::Geometry),
                (0x3f64, Field::Base),
                (0x3fa8, Field::Scale),
                (0x3fb0, Field::TriangleOrder),
                (0x4084, Field::TriangleVertex(0)),
                (0x408c, Field::TriangleVertex(3)),
                (0x40a0, Field::TriangleVertex(6)),
                (0x42ac, Field::ObjectToWorld(0)),
                (0x42c4, Field::ObjectToWorld(4)),
                (0x42d0, Field::ObjectToWorld(8)),
                (0x4350, Field::InstanceIndex),
                (0x437c, Field::Base),
                (0x43c4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2b70,
                j: 0x347c,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (34, Meaning::Hit)],
                loads: &[
                    (0x2ba0, Field::Contribution),
                    (0x2bd4, Field::Base),
                    (0x2c04, Field::Geometry),
                    (0x2ce0, Field::Base),
                    (0x2d28, Field::Primitive),
                    (0x3328, Field::Base),
                    (0x3370, Field::Primitive),
                    (0x33ec, Field::InstanceId),
                    (0x3458, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (79, Meaning::Instance)],
            }),
            group: &[],
        },
        // View at table +0xe0 (s[12:15], loaded at 0x560c); the root pointer loaded at 0x5658.
        // Entered at 0x56c0; leaves to 0x6290. Top-level node test at 0x5718, bottom-level at
        // 0x5dc8. Mask 0xff (+48 above 0xffffff, 0x590c); no culling (0x5d34); force non-opaque
        // (the opacity bits 8, 0x5d3c). The body, from 0x6078 to the select at 0x60a8, keeps
        // the nearest front face's t in v12 and commits where the hit kind v53 is not 0xfe, a
        // back face: it makes the kind from the sign of the reciprocal of the triangle's
        // denominator v56 (0x6078, `Meaning::Facing`) and the instance's counter-clockwise bit.
        // Committed: triangle pointer v36, t max v12, cap flag v31. The candidate: t v55, the
        // denominator's reciprocal v56, the bit v50 (0), triangle pointer v39.
        Site {
            entry: 0x56c0,
            exit: 0x6290,
            test: 0x5718,
            bottom: Some(0x5dc8),
            ray: [12, 8, 10, 11, 0, 7, 9],
            view: 0x560c,
            roots: &[0x5658],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(36, Meaning::Hit), (12, Meaning::CommittedTOrEntry), (31, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x6078,
                j: 0x60a8,
                decision: 53,
                commit: Commit::Ne(0xfe),
                candidates: &[(55, Meaning::T), (56, Meaning::Facing), (50, Meaning::Zero), (39, Meaning::Hit)],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
