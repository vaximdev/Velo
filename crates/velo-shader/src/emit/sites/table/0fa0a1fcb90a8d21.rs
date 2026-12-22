// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 0fa0a1fcb90a8d21 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane), the ray-traced reflections' V-buffer:
// 41d9434155880e8a's three queries in the 32-bit form. By the uniform root constant s6 (s13,
// 0x58) one of two copies of the first query of the view at table +0x60, on the lanes the NaN
// and infinity tests of v39, v40 and v42 let through (0x6f8 to 0x7a0): site 0 when s6 is 2,
// else site 1 (the branch at 0x75c to 0x1ff4). Their mask is s12, the readfirstlane at 0x540 of
// the choice at 0x508 (0xc5 when s6 is 2, else 0xd5). Then, on the lanes of 0x56e4, a query of
// the view at table +0xc0 (site 2). Sites 0 and 1 cull back faces and are closest-hit searches
// whose bodies, for each non-opaque candidate (the lanes the cmpx at 0x13a8 and 0x2c40 leaves),
// run the title's alpha test (records at the candidate's geometry, a texture sample, and
// readfirstlane loops that serve one texture a pass) and commit where alpha is at least 0.1
// (0x1db4). Their scalar loads make them run once per candidate instance; the instance node
// they read is an SGPR (`Meaning::Instance` among the body's scalars) and its offset three
// others (`Meaning::Offset`). The records are read with buffer loads at the geometry index in
// descriptors made from the first lane's values (0x1794 to 0x1a98), which the first-lane check
// takes as the console's own reading of one geometry for its lanes, as 6d7fe7745ab9c6d8's. Each
// walk counts its passes and sets a flag where the count reaches the constant buffer's cap: the
// query has no cap, the flag is 0. After X each of sites 0 and 1 reads the committed hit's
// instance contribution, geometry, the bottom structure's header +60, the triangle's order byte
// and corners (`Field::TriangleVertex` 0, 3 and 6 by the order byte's second, third and first
// field, as in 6d7f), the instance's object-to-world rows and index, and the triangle's
// primitive. The third walk culls nothing and takes every triangle as not opaque; its body
// keeps the nearest front face's t and a back face commits.
Entry {
    hash: 0x0fa0_a1fc_b90a_8d21,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // s6 2: view at table +0x60 (s[24:27], loaded at 0x6d8); the root pointer loaded at
        // 0x8f4. Entered at 0x9b0; leaves to 0x3788. Top-level node test at 0xa08, bottom-level
        // at 0x10d0. Mask: +48 against the mask shifted left 24 (0xc00). Cull back faces
        // (0x1040); opacity the instance's flags (0x104c) and the triangle's bit. The body runs
        // from 0x13b0 (the non-opaque candidates) to the select at 0x1dec (v66 all ones
        // commits). Committed: triangle pointer v38, instance pointer v42, t max v32, hit kind
        // v33, barycentrics v39 and v40 (selected at J from the candidate's), cap flag v21. The
        // candidate: t v60, barycentrics v61 and v62, triangle pointer v31.
        Site {
            entry: 0x9b0,
            exit: 0x3788,
            test: 0xa08,
            bottom: Some(0x10d0),
            ray: [32, 19, 20, 24, 9, 6, 7],
            view: 0x6d8,
            roots: &[0x8f4],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(12),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (38, Meaning::Hit),
                (42, Meaning::Instance),
                (32, Meaning::CommittedTOrEntry),
                (33, Meaning::HitKind),
                (39, Meaning::BaryI),
                (40, Meaning::BaryJ),
                (21, Meaning::Zero),
            ],
            loads: &[
                (0x3858, Field::Contribution),
                (0x3884, Field::Base),
                (0x38b8, Field::Geometry),
                (0x3900, Field::Base),
                (0x3934, Field::Geometry),
                (0x3978, Field::Base),
                (0x39b8, Field::Scale),
                (0x39c0, Field::TriangleOrder),
                (0x3a98, Field::TriangleVertex(0)),
                (0x3ab4, Field::TriangleVertex(3)),
                (0x3abc, Field::TriangleVertex(6)),
                (0x3ccc, Field::ObjectToWorld(0)),
                (0x3ce0, Field::ObjectToWorld(4)),
                (0x3cec, Field::ObjectToWorld(8)),
                (0x3d6c, Field::InstanceIndex),
                (0x3d98, Field::Base),
                (0x3de0, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x13b0,
                j: 0x1dec,
                decision: 66,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(60, Meaning::T), (61, Meaning::BaryI), (62, Meaning::BaryJ), (31, Meaning::Hit)],
                loads: &[
                    (0x13e0, Field::Contribution),
                    (0x1414, Field::Base),
                    (0x1444, Field::Geometry),
                    (0x14e8, Field::InstanceId),
                    (0x1578, Field::Base),
                    (0x15c0, Field::Primitive),
                    (0x163c, Field::InstanceId),
                    (0x16e0, Field::InstanceId),
                    (0x172c, Field::Base),
                    (0x175c, Field::Geometry),
                    (0x17c8, Field::Base),
                    (0x1810, Field::Primitive),
                ],
                scalars: &[(3, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (72, Meaning::Instance)],
            }),
            group: &[],
        },
        // Otherwise: view at table +0x60 (s[24:27], loaded at 0x6d8); the root pointer loaded
        // at 0x2188. Entered at 0x2248; leaves to 0x3e40. Top-level node test at 0x22a0,
        // bottom-level at 0x2968. Mask: +48 against the mask shifted left 24 (0x2498). Cull
        // back faces (0x28d8); opacity the instance's flags (0x28e4) and the triangle's bit.
        // The body runs from 0x2c48 (the non-opaque candidates) to the select at 0x3554 (v64
        // all ones commits). Committed: triangle pointer v39, instance pointer v41, t max v32,
        // hit kind v33, barycentrics v38 and v40 (selected at J from the candidate's), cap flag
        // v21. The candidate: t v58, barycentrics v59 and v60, triangle pointer v31.
        Site {
            entry: 0x2248,
            exit: 0x3e40,
            test: 0x22a0,
            bottom: Some(0x2968),
            ray: [32, 19, 20, 24, 9, 6, 7],
            view: 0x6d8,
            roots: &[0x2188],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(12),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (39, Meaning::Hit),
                (41, Meaning::Instance),
                (32, Meaning::CommittedTOrEntry),
                (33, Meaning::HitKind),
                (38, Meaning::BaryI),
                (40, Meaning::BaryJ),
                (21, Meaning::Zero),
            ],
            loads: &[
                (0x3f14, Field::Contribution),
                (0x3f40, Field::Base),
                (0x3f74, Field::Geometry),
                (0x3fbc, Field::Base),
                (0x3ff0, Field::Geometry),
                (0x4034, Field::Base),
                (0x4074, Field::Scale),
                (0x407c, Field::TriangleOrder),
                (0x4154, Field::TriangleVertex(0)),
                (0x4170, Field::TriangleVertex(3)),
                (0x4178, Field::TriangleVertex(6)),
                (0x4388, Field::ObjectToWorld(0)),
                (0x439c, Field::ObjectToWorld(4)),
                (0x43a8, Field::ObjectToWorld(8)),
                (0x4428, Field::InstanceIndex),
                (0x4454, Field::Base),
                (0x449c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2c48,
                j: 0x3554,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (31, Meaning::Hit)],
                loads: &[
                    (0x2c78, Field::Contribution),
                    (0x2cac, Field::Base),
                    (0x2cdc, Field::Geometry),
                    (0x2db8, Field::Base),
                    (0x2e00, Field::Primitive),
                    (0x3400, Field::Base),
                    (0x3448, Field::Primitive),
                    (0x34c8, Field::InstanceId),
                    (0x3530, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (78, Meaning::Instance)],
            }),
            group: &[],
        },
        // View at table +0xc0 (s[12:15], loaded at 0x56ec); the root pointer loaded at 0x5738.
        // Entered at 0x57a0; leaves to 0x6370. Top-level node test at 0x57f8, bottom-level at
        // 0x5ea8. Mask 0xff (+48 above 0xffffff, 0x59ec); no culling (0x5e14); force non-opaque
        // (the opacity bits 8, 0x5e1c). The body, from 0x6158 to the select at 0x6188, keeps
        // the nearest front face's t in v12 and commits where the hit kind v53 is not 0xfe, a
        // back face: it makes the kind from the sign of the reciprocal of the triangle's
        // denominator v56 (0x6158, `Meaning::Facing`) and the instance's counter-clockwise bit.
        // Committed: triangle pointer v33, t max v12, cap flag v32. The candidate: t v55, the
        // denominator's reciprocal v56, the bit v50 (0), triangle pointer v39.
        Site {
            entry: 0x57a0,
            exit: 0x6370,
            test: 0x57f8,
            bottom: Some(0x5ea8),
            ray: [12, 11, 8, 10, 9, 6, 7],
            view: 0x56ec,
            roots: &[0x5738],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(33, Meaning::Hit), (12, Meaning::CommittedTOrEntry), (32, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x6158,
                j: 0x6188,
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
