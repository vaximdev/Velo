// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 8e5d070d8d4793ea (wave32, 32-bit node tests: the
// top level walked by the whole wave together, the bottom level per lane): 08e50a381bf0a55d's
// queries with a second structure for the rays that start within a radius. By the uniform root
// constant s6 (s13, 0x44) one of two copies (the branch at 0x674 to 0x1de4), each with the mask
// s70, the readfirstlane of 0xc5 when s6 is 2, else 0xd5. In each copy the lanes whose length
// v21 is past |s71| (the constant buffer's +0x7c8, 0x66c) run a query of the view at table
// +0x20 (sites 0 and 1); the others a query of the view at table +0x80 with t max 10000 (sites
// 2 and 4), then, where it missed, a query of the view at table +0x20 from the point where the
// ray leaves the sphere of radius s71 with what is left of 10000 (sites 3 and 5; 0x5444 and
// 0x88fc). Sites 2 and 3, and 4 and 5, are groups: the second takes over the first's committed
// registers, and the loads after X are those at the join, listed with the first. Every walk but
// the last culls back faces and runs 08e5's alpha-test body; after X the code reads the
// committed hit's records as 08e50a381bf0a55d's does. Then, on the lanes of 0xbdac, a query of
// the view at table +0xe0 (site 6), which culls nothing, takes every triangle as not opaque,
// keeps the nearest front face's t, and a back face commits.
//
// Unread: v47, as in 381ef16494cc782d: v8 plus 0 before the walks (0x610), the walks' scratch
// (site 1's at 0x2160); after site 1's X written at 0x6e08 and 0x6e98 and read at 0x6fd8 only
// on the lanes where v30 is all ones (set at 0x6f58 on the lanes that wrote it; 0 on the others
// of EXEC s17, 0x6c14); its reads at 0x7148 and 0x72fc are under the EXEC of 0x70e0, the lanes
// the radius test took out of site 1's, where no walk ran.
Entry {
    hash: 0x8e5d_070d_8d47_93ea,
    unread: &[47],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // s6 2, past the radius: view at table +0x20 (s[24:27], loaded at 0x5fc); the root
        // pointer loaded at 0x83c. Entered at 0x900; leaves to 0x3470. Top-level node test at
        // 0x958, bottom-level at 0x1010. Mask: +48 against the mask shifted left 24 (0xb50).
        // Cull back faces (0xf80); opacity the instance's flags (0xf8c) and the triangle's bit.
        // The body runs from 0x12f0 (the non-opaque candidates) to the select at 0x1bdc (v61
        // all ones commits). Committed: triangle pointer v28, instance pointer v30, t max v25,
        // hit kind v22, barycentrics v27 and v29 (selected at J from the candidate's), cap flag
        // v36. The candidate: t v56, barycentrics v57 and v58, triangle pointer v37.
        Site {
            entry: 0x900,
            exit: 0x3470,
            test: 0x958,
            bottom: Some(0x1010),
            ray: [25, 21, 23, 24, 0, 7, 9],
            view: 0x5fc,
            roots: &[0x83c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(70),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (28, Meaning::Hit),
                (30, Meaning::Instance),
                (25, Meaning::CommittedTOrEntry),
                (22, Meaning::HitKind),
                (27, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (36, Meaning::Zero),
            ],
            loads: &[
                (0x352c, Field::Contribution),
                (0x3558, Field::Base),
                (0x358c, Field::Geometry),
                (0x35d4, Field::Base),
                (0x3608, Field::Geometry),
                (0x364c, Field::Base),
                (0x368c, Field::Scale),
                (0x3694, Field::TriangleOrder),
                (0x3774, Field::TriangleVertex(0)),
                (0x377c, Field::TriangleVertex(3)),
                (0x3790, Field::TriangleVertex(6)),
                (0x39a0, Field::ObjectToWorld(0)),
                (0x39b8, Field::ObjectToWorld(4)),
                (0x39c4, Field::ObjectToWorld(8)),
                (0x3a40, Field::InstanceIndex),
                (0x3a6c, Field::Base),
                (0x3ab4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x12f0,
                j: 0x1bdc,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(56, Meaning::T), (57, Meaning::BaryI), (58, Meaning::BaryJ), (37, Meaning::Hit)],
                loads: &[
                    (0x1320, Field::Contribution),
                    (0x1354, Field::Base),
                    (0x1384, Field::Geometry),
                    (0x142c, Field::InstanceId),
                    (0x14f0, Field::InstanceId),
                    (0x1544, Field::Base),
                    (0x1574, Field::Geometry),
                    (0x15e0, Field::Base),
                    (0x1628, Field::Primitive),
                ],
                scalars: &[(3, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (84, Meaning::Instance)],
            }),
            group: &[],
        },
        // Otherwise, past the radius: view at table +0x20 (s[24:27], loaded at 0x5fc); the root
        // pointer loaded at 0x1fa8. Entered at 0x2070; leaves to 0x6a58. Top-level node test at
        // 0x20c8, bottom-level at 0x2778. Mask: +48 against the mask shifted left 24 (0x22c0).
        // Cull back faces (0x26e4); opacity the instance's flags (0x26f0) and the triangle's
        // bit. The body runs from 0x2a58 (the non-opaque candidates) to the select at 0x324c
        // (v62 all ones commits). Committed: triangle pointer v28, instance pointer v29, t max
        // v25, hit kind v22, barycentrics v27 and v26 (selected at J from the candidate's), cap
        // flag v35. The candidate: t v56, barycentrics v57 and v58, triangle pointer v37.
        Site {
            entry: 0x2070,
            exit: 0x6a58,
            test: 0x20c8,
            bottom: Some(0x2778),
            ray: [25, 21, 24, 30, 0, 7, 9],
            view: 0x5fc,
            roots: &[0x1fa8],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(70),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (25, Meaning::CommittedTOrEntry),
                (22, Meaning::HitKind),
                (27, Meaning::BaryI),
                (26, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[
                (0x6b14, Field::Contribution),
                (0x6b40, Field::Base),
                (0x6b74, Field::Geometry),
                (0x6bbc, Field::Base),
                (0x6bf0, Field::Geometry),
                (0x6c34, Field::Base),
                (0x6c74, Field::Scale),
                (0x6c7c, Field::TriangleOrder),
                (0x6d5c, Field::TriangleVertex(0)),
                (0x6d64, Field::TriangleVertex(3)),
                (0x6d78, Field::TriangleVertex(6)),
                (0x6f88, Field::ObjectToWorld(0)),
                (0x6fa0, Field::ObjectToWorld(4)),
                (0x6fa8, Field::ObjectToWorld(8)),
                (0x7028, Field::InstanceIndex),
                (0x7054, Field::Base),
                (0x709c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2a58,
                j: 0x324c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(56, Meaning::T), (57, Meaning::BaryI), (58, Meaning::BaryJ), (37, Meaning::Hit)],
                loads: &[
                    (0x2a88, Field::Contribution),
                    (0x2abc, Field::Base),
                    (0x2aec, Field::Geometry),
                    (0x2bc8, Field::Base),
                    (0x2c10, Field::Primitive),
                    (0x3228, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (89, Meaning::Instance)],
            }),
            group: &[],
        },
        // s6 2, within the radius: view at table +0x80 (s[28:31], loaded at 0x604); the root
        // pointer loaded at 0x3ce8. Entered at 0x3dc8; leaves to 0x5418. Top-level node test at
        // 0x3e20, bottom-level at 0x44e8. Mask: +48 against the mask shifted left 24 (0x4018).
        // Cull back faces (0x4458); opacity the instance's flags (0x4464) and the triangle's
        // bit. The body runs from 0x47c8 (the non-opaque candidates) to the select at 0x51dc
        // (v65 all ones commits). Committed: triangle pointer v28, instance pointer v34, t max
        // v38, hit kind v25, barycentrics v26 and v30 (selected at J from the candidate's), cap
        // flag v33. The candidate: t v59, barycentrics v60 and v61, triangle pointer v43.
        // Grouped with site 3; the loads at the join (0x9ee4 to 0xa474) are listed here.
        Site {
            entry: 0x3dc8,
            exit: 0x5418,
            test: 0x3e20,
            bottom: Some(0x44e8),
            ray: [38, 32, 31, 24, 0, 7, 9],
            view: 0x604,
            roots: &[0x3ce8],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(70),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (28, Meaning::Hit),
                (34, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (26, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0x9ee4, Field::Contribution),
                (0x9f14, Field::Base),
                (0x9f48, Field::Geometry),
                (0x9f90, Field::Base),
                (0x9fc4, Field::Geometry),
                (0xa010, Field::Base),
                (0xa054, Field::Scale),
                (0xa05c, Field::TriangleOrder),
                (0xa128, Field::TriangleVertex(0)),
                (0xa144, Field::TriangleVertex(3)),
                (0xa14c, Field::TriangleVertex(6)),
                (0xa35c, Field::ObjectToWorld(0)),
                (0xa374, Field::ObjectToWorld(4)),
                (0xa380, Field::ObjectToWorld(8)),
                (0xa400, Field::InstanceIndex),
                (0xa42c, Field::Base),
                (0xa474, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x47c8,
                j: 0x51dc,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (60, Meaning::BaryI), (61, Meaning::BaryJ), (43, Meaning::Hit)],
                loads: &[
                    (0x47f8, Field::Contribution),
                    (0x482c, Field::Base),
                    (0x485c, Field::Geometry),
                    (0x4900, Field::InstanceId),
                    (0x4990, Field::Base),
                    (0x49d8, Field::Primitive),
                    (0x4a54, Field::InstanceId),
                    (0x4af8, Field::InstanceId),
                    (0x4b44, Field::Base),
                    (0x4b74, Field::Geometry),
                    (0x4be0, Field::Base),
                    (0x4c28, Field::Primitive),
                ],
                scalars: &[(3, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (83, Meaning::Instance)],
            }),
            group: &[3],
        },
        // Its continuation: view at table +0x20 (s[24:27], loaded at 0x5fc); the root pointer
        // loaded at 0x54cc. Entered at 0x5560; leaves to 0x9e10. Top-level node test at 0x55b8,
        // bottom-level at 0x5c70. Mask: +48 against the mask shifted left 24 (0x57b0). Cull
        // back faces (0x5be0); opacity the instance's flags (0x5bec) and the triangle's bit.
        // The body runs from 0x5f50 (the non-opaque candidates) to the select at 0x6834 (v64
        // all ones commits). Committed: triangle pointer v28, instance pointer v34, t max v40,
        // hit kind v25, barycentrics v26 and v30 (selected at J from the candidate's), cap flag
        // v33. The candidate: t v59, barycentrics v60 and v61, triangle pointer v45.
        Site {
            entry: 0x5560,
            exit: 0x9e10,
            test: 0x55b8,
            bottom: Some(0x5c70),
            ray: [40, 32, 31, 24, 0, 7, 9],
            view: 0x5fc,
            roots: &[0x54cc],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(70),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (28, Meaning::Hit),
                (34, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (26, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x5f50,
                j: 0x6834,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (60, Meaning::BaryI), (61, Meaning::BaryJ), (45, Meaning::Hit)],
                loads: &[
                    (0x5f80, Field::Contribution),
                    (0x5fb4, Field::Base),
                    (0x5fe4, Field::Geometry),
                    (0x60c4, Field::InstanceId),
                    (0x6148, Field::InstanceId),
                    (0x619c, Field::Base),
                    (0x61cc, Field::Geometry),
                    (0x6238, Field::Base),
                    (0x6280, Field::Primitive),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (82, Meaning::Instance)],
            }),
            group: &[2],
        },
        // Otherwise, within the radius: view at table +0x80 (s[28:31], loaded at 0x604); the
        // root pointer loaded at 0x72d0. Entered at 0x73a8; leaves to 0x88d0. Top-level node
        // test at 0x7400, bottom-level at 0x7ac8. Mask: +48 against the mask shifted left 24
        // (0x75f8). Cull back faces (0x7a38); opacity the instance's flags (0x7a44) and the
        // triangle's bit. The body runs from 0x7da8 (the non-opaque candidates) to the select
        // at 0x869c (v64 all ones commits). Committed: triangle pointer v29, instance pointer
        // v34, t max v38, hit kind v25, barycentrics v27 and v30 (selected at J from the
        // candidate's), cap flag v33. The candidate: t v58, barycentrics v59 and v60, triangle
        // pointer v41. Grouped with site 5; the loads at the join (0xa590 to 0xab20) are listed
        // here.
        Site {
            entry: 0x73a8,
            exit: 0x88d0,
            test: 0x7400,
            bottom: Some(0x7ac8),
            ray: [38, 32, 31, 24, 0, 7, 9],
            view: 0x604,
            roots: &[0x72d0],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(70),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (29, Meaning::Hit),
                (34, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (27, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0xa590, Field::Contribution),
                (0xa5c0, Field::Base),
                (0xa5f4, Field::Geometry),
                (0xa63c, Field::Base),
                (0xa670, Field::Geometry),
                (0xa6bc, Field::Base),
                (0xa700, Field::Scale),
                (0xa708, Field::TriangleOrder),
                (0xa7d4, Field::TriangleVertex(0)),
                (0xa7f0, Field::TriangleVertex(3)),
                (0xa7f8, Field::TriangleVertex(6)),
                (0xaa08, Field::ObjectToWorld(0)),
                (0xaa20, Field::ObjectToWorld(4)),
                (0xaa2c, Field::ObjectToWorld(8)),
                (0xaaac, Field::InstanceIndex),
                (0xaad8, Field::Base),
                (0xab20, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x7da8,
                j: 0x869c,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (41, Meaning::Hit)],
                loads: &[
                    (0x7dd8, Field::Contribution),
                    (0x7e0c, Field::Base),
                    (0x7e3c, Field::Geometry),
                    (0x7f18, Field::Base),
                    (0x7f60, Field::Primitive),
                    (0x8548, Field::Base),
                    (0x8590, Field::Primitive),
                    (0x8610, Field::InstanceId),
                    (0x8678, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (88, Meaning::Instance)],
            }),
            group: &[5],
        },
        // Its continuation: view at table +0x20 (s[24:27], loaded at 0x5fc); the root pointer
        // loaded at 0x8984. Entered at 0x8a18; leaves to 0xa4b8. Top-level node test at 0x8a70,
        // bottom-level at 0x9128. Mask: +48 against the mask shifted left 24 (0x8c68). Cull
        // back faces (0x9098); opacity the instance's flags (0x90a4) and the triangle's bit.
        // The body runs from 0x9408 (the non-opaque candidates) to the select at 0x9bfc (v64
        // all ones commits). Committed: triangle pointer v29, instance pointer v34, t max v37,
        // hit kind v25, barycentrics v27 and v30 (selected at J from the candidate's), cap flag
        // v33. The candidate: t v58, barycentrics v59 and v60, triangle pointer v44.
        Site {
            entry: 0x8a18,
            exit: 0xa4b8,
            test: 0x8a70,
            bottom: Some(0x9128),
            ray: [37, 32, 31, 24, 0, 7, 9],
            view: 0x5fc,
            roots: &[0x8984],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(70),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (29, Meaning::Hit),
                (34, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (27, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x9408,
                j: 0x9bfc,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (44, Meaning::Hit)],
                loads: &[
                    (0x9438, Field::Contribution),
                    (0x946c, Field::Base),
                    (0x949c, Field::Geometry),
                    (0x9578, Field::Base),
                    (0x95c0, Field::Primitive),
                    (0x9bb0, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (86, Meaning::Instance)],
            }),
            group: &[4],
        },
        // View at table +0xe0 (s[12:15], loaded at 0xbdb4); the root pointer loaded at 0xbe00.
        // Entered at 0xbe68; leaves to 0xca30. Top-level node test at 0xbec0, bottom-level at
        // 0xc568. Mask 0xff (+48 above 0xffffff, 0xc0b4); no culling (0xc4d4); force non-opaque
        // (the opacity bits 8, 0xc4dc). The body, from 0xc818 to the select at 0xc848, keeps
        // the nearest front face's t in v12 and commits where the hit kind v54 is not 0xfe, a
        // back face: it makes the kind from the sign of the reciprocal of the triangle's
        // denominator v57 (0xc818, `Meaning::Facing`) and the instance's counter-clockwise bit.
        // Committed: triangle pointer v20, t max v12, cap flag v26. The candidate: t v56, the
        // denominator's reciprocal v57, the bit v51 (0), triangle pointer v34.
        Site {
            entry: 0xbe68,
            exit: 0xca30,
            test: 0xbec0,
            bottom: Some(0xc568),
            ray: [12, 8, 10, 11, 0, 7, 9],
            view: 0xbdb4,
            roots: &[0xbe00],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(20, Meaning::Hit), (12, Meaning::CommittedTOrEntry), (26, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0xc818,
                j: 0xc848,
                decision: 54,
                commit: Commit::Ne(0xfe),
                candidates: &[(56, Meaning::T), (57, Meaning::Facing), (51, Meaning::Zero), (34, Meaning::Hit)],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
