// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 381ef16494cc782d (wave32, 32-bit node tests: the top level walked by
// the whole wave together, the bottom level per lane): 0fa0a1fcb90a8d21's queries with a second
// structure for the rays that start within a radius. By the uniform root constant s6 (s13,
// 0x58) one of two copies (the branch at 0x74c to 0x1ecc), each with the mask s69, the
// readfirstlane of 0xc5 when s6 is 2, else 0xd5. In each copy the lanes whose length v21 is
// past |s70| (the constant buffer's +0x7c8, 0x744) run a query of the view at table +0x40
// (sites 0 and 1); the others a query of the view at table +0x60 with t max 10000 (sites 2 and
// 4), then, where it missed, a query of the view at table +0x40 from the point where the ray
// leaves the sphere of radius s70 with what is left of 10000 (sites 3 and 5; 0x553c and
// 0x89f4). Sites 2 and 3, and 4 and 5, are groups: the second takes over the first's committed
// registers, and the loads after X are those at the join, listed with the first. Every walk but
// the last culls back faces and runs 0fa0's alpha-test body; after X the code reads the
// committed hit's records as 0fa0a1fcb90a8d21's does. Then, on the lanes of 0xbea4, a query of
// the view at table +0xc0 (site 6), which culls nothing, takes every triangle as not opaque,
// keeps the nearest front face's t, and a back face commits.
//
// Unread: v47. Before the walks it is v9 plus 0 (0x6e4); the walks use it as scratch (site 1's
// at 0x2248), and after site 1's X the code writes it again (0x6f00 and 0x6f90) and reads it at
// 0x70d0 only on the lanes where v30 is all ones: 0x7050 sets that on the lanes that wrote it
// at 0x6f90, and the others of EXEC s17 have v30 0 (0x6d0c), which the live-out check does not
// follow. Its other reads after site 1, at 0x7234 and 0x73f0, are under the EXEC of 0x71d8: the
// lanes of 0x1ecc that the radius test took out of site 1's, where no walk ran.
Entry {
    hash: 0x381e_f164_94cc_782d,
    unread: &[47],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // s6 2, past the radius: view at table +0x40 (s[24:27], loaded at 0x6d4); the root
        // pointer loaded at 0x914. Entered at 0x9d8; leaves to 0x3568. Top-level node test at
        // 0xa30, bottom-level at 0x10f8. Mask: +48 against the mask shifted left 24 (0xc28).
        // Cull back faces (0x1068); opacity the instance's flags (0x1074) and the triangle's
        // bit. The body runs from 0x13d8 (the non-opaque candidates) to the select at 0x1cc4
        // (v61 all ones commits). Committed: triangle pointer v29, instance pointer v30, t max
        // v22, hit kind v25, barycentrics v27 and v28 (selected at J from the candidate's), cap
        // flag v36. The candidate: t v56, barycentrics v57 and v58, triangle pointer v38.
        Site {
            entry: 0x9d8,
            exit: 0x3568,
            test: 0xa30,
            bottom: Some(0x10f8),
            ray: [22, 21, 23, 24, 8, 6, 7],
            view: 0x6d4,
            roots: &[0x914],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(69),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (29, Meaning::Hit),
                (30, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (27, Meaning::BaryI),
                (28, Meaning::BaryJ),
                (36, Meaning::Zero),
            ],
            loads: &[
                (0x3624, Field::Contribution),
                (0x3650, Field::Base),
                (0x3684, Field::Geometry),
                (0x36cc, Field::Base),
                (0x3700, Field::Geometry),
                (0x3744, Field::Base),
                (0x3784, Field::Scale),
                (0x378c, Field::TriangleOrder),
                (0x386c, Field::TriangleVertex(0)),
                (0x3874, Field::TriangleVertex(3)),
                (0x3888, Field::TriangleVertex(6)),
                (0x3a98, Field::ObjectToWorld(0)),
                (0x3ab0, Field::ObjectToWorld(4)),
                (0x3abc, Field::ObjectToWorld(8)),
                (0x3b38, Field::InstanceIndex),
                (0x3b64, Field::Base),
                (0x3bac, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x13d8,
                j: 0x1cc4,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(56, Meaning::T), (57, Meaning::BaryI), (58, Meaning::BaryJ), (38, Meaning::Hit)],
                loads: &[
                    (0x1408, Field::Contribution),
                    (0x143c, Field::Base),
                    (0x146c, Field::Geometry),
                    (0x1514, Field::InstanceId),
                    (0x15d8, Field::InstanceId),
                    (0x162c, Field::Base),
                    (0x165c, Field::Geometry),
                    (0x16c8, Field::Base),
                    (0x1710, Field::Primitive),
                ],
                scalars: &[(3, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (83, Meaning::Instance)],
            }),
            group: &[],
        },
        // Otherwise, past the radius: view at table +0x40 (s[24:27], loaded at 0x6d4); the root
        // pointer loaded at 0x2090. Entered at 0x2158; leaves to 0x6b50. Top-level node test at
        // 0x21b0, bottom-level at 0x2870. Mask: +48 against the mask shifted left 24 (0x23a8).
        // Cull back faces (0x27dc); opacity the instance's flags (0x27e8) and the triangle's
        // bit. The body runs from 0x2b50 (the non-opaque candidates) to the select at 0x3344
        // (v62 all ones commits). Committed: triangle pointer v28, instance pointer v29, t max
        // v22, hit kind v25, barycentrics v26 and v27 (selected at J from the candidate's), cap
        // flag v35. The candidate: t v56, barycentrics v57 and v58, triangle pointer v37.
        Site {
            entry: 0x2158,
            exit: 0x6b50,
            test: 0x21b0,
            bottom: Some(0x2870),
            ray: [22, 21, 24, 30, 8, 6, 7],
            view: 0x6d4,
            roots: &[0x2090],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(69),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (26, Meaning::BaryI),
                (27, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[
                (0x6c0c, Field::Contribution),
                (0x6c38, Field::Base),
                (0x6c6c, Field::Geometry),
                (0x6cb4, Field::Base),
                (0x6ce8, Field::Geometry),
                (0x6d2c, Field::Base),
                (0x6d6c, Field::Scale),
                (0x6d74, Field::TriangleOrder),
                (0x6e54, Field::TriangleVertex(0)),
                (0x6e5c, Field::TriangleVertex(3)),
                (0x6e70, Field::TriangleVertex(6)),
                (0x7080, Field::ObjectToWorld(0)),
                (0x7098, Field::ObjectToWorld(4)),
                (0x70a0, Field::ObjectToWorld(8)),
                (0x7120, Field::InstanceIndex),
                (0x714c, Field::Base),
                (0x7194, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2b50,
                j: 0x3344,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(56, Meaning::T), (57, Meaning::BaryI), (58, Meaning::BaryJ), (37, Meaning::Hit)],
                loads: &[
                    (0x2b80, Field::Contribution),
                    (0x2bb4, Field::Base),
                    (0x2be4, Field::Geometry),
                    (0x2cc0, Field::Base),
                    (0x2d08, Field::Primitive),
                    (0x3320, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (88, Meaning::Instance)],
            }),
            group: &[],
        },
        // s6 2, within the radius: view at table +0x60 (s[28:31], loaded at 0x6dc); the root
        // pointer loaded at 0x3de0. Entered at 0x3ec0; leaves to 0x5510. Top-level node test at
        // 0x3f18, bottom-level at 0x45e0. Mask: +48 against the mask shifted left 24 (0x4110).
        // Cull back faces (0x4550); opacity the instance's flags (0x455c) and the triangle's
        // bit. The body runs from 0x48c0 (the non-opaque candidates) to the select at 0x52d4
        // (v65 all ones commits). Committed: triangle pointer v29, instance pointer v35, t max
        // v38, hit kind v25, barycentrics v27 and v30 (selected at J from the candidate's), cap
        // flag v34. The candidate: t v59, barycentrics v60 and v61, triangle pointer v43.
        // Grouped with site 3; the loads at the join (0x9fdc to 0xa56c) are listed here.
        Site {
            entry: 0x3ec0,
            exit: 0x5510,
            test: 0x3f18,
            bottom: Some(0x45e0),
            ray: [38, 32, 31, 24, 8, 6, 7],
            view: 0x6dc,
            roots: &[0x3de0],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(69),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (29, Meaning::Hit),
                (35, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (27, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (34, Meaning::Zero),
            ],
            loads: &[
                (0x9fdc, Field::Contribution),
                (0xa00c, Field::Base),
                (0xa040, Field::Geometry),
                (0xa088, Field::Base),
                (0xa0bc, Field::Geometry),
                (0xa108, Field::Base),
                (0xa14c, Field::Scale),
                (0xa154, Field::TriangleOrder),
                (0xa220, Field::TriangleVertex(0)),
                (0xa23c, Field::TriangleVertex(3)),
                (0xa244, Field::TriangleVertex(6)),
                (0xa454, Field::ObjectToWorld(0)),
                (0xa46c, Field::ObjectToWorld(4)),
                (0xa478, Field::ObjectToWorld(8)),
                (0xa4f8, Field::InstanceIndex),
                (0xa524, Field::Base),
                (0xa56c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x48c0,
                j: 0x52d4,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (60, Meaning::BaryI), (61, Meaning::BaryJ), (43, Meaning::Hit)],
                loads: &[
                    (0x48f0, Field::Contribution),
                    (0x4924, Field::Base),
                    (0x4954, Field::Geometry),
                    (0x49f8, Field::InstanceId),
                    (0x4a88, Field::Base),
                    (0x4ad0, Field::Primitive),
                    (0x4b50, Field::InstanceId),
                    (0x4bf0, Field::InstanceId),
                    (0x4c3c, Field::Base),
                    (0x4c6c, Field::Geometry),
                    (0x4cd8, Field::Base),
                    (0x4d20, Field::Primitive),
                ],
                scalars: &[(3, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (82, Meaning::Instance)],
            }),
            group: &[3],
        },
        // Its continuation: view at table +0x40 (s[24:27], loaded at 0x6d4); the root pointer
        // loaded at 0x55c4. Entered at 0x5658; leaves to 0x9f08. Top-level node test at 0x56b0,
        // bottom-level at 0x5d68. Mask: +48 against the mask shifted left 24 (0x58a8). Cull
        // back faces (0x5cd8); opacity the instance's flags (0x5ce4) and the triangle's bit.
        // The body runs from 0x6048 (the non-opaque candidates) to the select at 0x692c (v64
        // all ones commits). Committed: triangle pointer v29, instance pointer v35, t max v40,
        // hit kind v25, barycentrics v27 and v30 (selected at J from the candidate's), cap flag
        // v34. The candidate: t v59, barycentrics v60 and v61, triangle pointer v45.
        Site {
            entry: 0x5658,
            exit: 0x9f08,
            test: 0x56b0,
            bottom: Some(0x5d68),
            ray: [40, 32, 31, 24, 8, 6, 7],
            view: 0x6d4,
            roots: &[0x55c4],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(69),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (29, Meaning::Hit),
                (35, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (27, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (34, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x6048,
                j: 0x692c,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (60, Meaning::BaryI), (61, Meaning::BaryJ), (45, Meaning::Hit)],
                loads: &[
                    (0x6078, Field::Contribution),
                    (0x60ac, Field::Base),
                    (0x60dc, Field::Geometry),
                    (0x61c0, Field::InstanceId),
                    (0x6240, Field::InstanceId),
                    (0x6294, Field::Base),
                    (0x62c4, Field::Geometry),
                    (0x6330, Field::Base),
                    (0x6378, Field::Primitive),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (81, Meaning::Instance)],
            }),
            group: &[2],
        },
        // Otherwise, within the radius: view at table +0x60 (s[28:31], loaded at 0x6dc); the
        // root pointer loaded at 0x73c8. Entered at 0x74a0; leaves to 0x89c8. Top-level node
        // test at 0x74f8, bottom-level at 0x7bc0. Mask: +48 against the mask shifted left 24
        // (0x76e8). Cull back faces (0x7b30); opacity the instance's flags (0x7b3c) and the
        // triangle's bit. The body runs from 0x7ea0 (the non-opaque candidates) to the select
        // at 0x8794 (v64 all ones commits). Committed: triangle pointer v29, instance pointer
        // v35, t max v38, hit kind v25, barycentrics v28 and v30 (selected at J from the
        // candidate's), cap flag v33. The candidate: t v58, barycentrics v59 and v60, triangle
        // pointer v41. Grouped with site 5; the loads at the join (0xa688 to 0xac18) are listed
        // here.
        Site {
            entry: 0x74a0,
            exit: 0x89c8,
            test: 0x74f8,
            bottom: Some(0x7bc0),
            ray: [38, 32, 31, 24, 8, 6, 7],
            view: 0x6dc,
            roots: &[0x73c8],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(69),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (29, Meaning::Hit),
                (35, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (28, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0xa688, Field::Contribution),
                (0xa6b8, Field::Base),
                (0xa6ec, Field::Geometry),
                (0xa734, Field::Base),
                (0xa768, Field::Geometry),
                (0xa7b4, Field::Base),
                (0xa7f8, Field::Scale),
                (0xa800, Field::TriangleOrder),
                (0xa8cc, Field::TriangleVertex(0)),
                (0xa8e8, Field::TriangleVertex(3)),
                (0xa8f0, Field::TriangleVertex(6)),
                (0xab00, Field::ObjectToWorld(0)),
                (0xab18, Field::ObjectToWorld(4)),
                (0xab24, Field::ObjectToWorld(8)),
                (0xaba4, Field::InstanceIndex),
                (0xabd0, Field::Base),
                (0xac18, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x7ea0,
                j: 0x8794,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (41, Meaning::Hit)],
                loads: &[
                    (0x7ed0, Field::Contribution),
                    (0x7f04, Field::Base),
                    (0x7f34, Field::Geometry),
                    (0x8010, Field::Base),
                    (0x8058, Field::Primitive),
                    (0x8640, Field::Base),
                    (0x8688, Field::Primitive),
                    (0x8704, Field::InstanceId),
                    (0x8770, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (87, Meaning::Instance)],
            }),
            group: &[5],
        },
        // Its continuation: view at table +0x40 (s[24:27], loaded at 0x6d4); the root pointer
        // loaded at 0x8a7c. Entered at 0x8b10; leaves to 0xa5b0. Top-level node test at 0x8b68,
        // bottom-level at 0x9220. Mask: +48 against the mask shifted left 24 (0x8d60). Cull
        // back faces (0x9190); opacity the instance's flags (0x919c) and the triangle's bit.
        // The body runs from 0x9500 (the non-opaque candidates) to the select at 0x9cf4 (v64
        // all ones commits). Committed: triangle pointer v29, instance pointer v35, t max v37,
        // hit kind v25, barycentrics v28 and v30 (selected at J from the candidate's), cap flag
        // v33. The candidate: t v58, barycentrics v59 and v60, triangle pointer v44.
        Site {
            entry: 0x8b10,
            exit: 0xa5b0,
            test: 0x8b68,
            bottom: Some(0x9220),
            ray: [37, 32, 31, 24, 8, 6, 7],
            view: 0x6d4,
            roots: &[0x8a7c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(69),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (29, Meaning::Hit),
                (35, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (25, Meaning::HitKind),
                (28, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x9500,
                j: 0x9cf4,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (44, Meaning::Hit)],
                loads: &[
                    (0x9530, Field::Contribution),
                    (0x9564, Field::Base),
                    (0x9594, Field::Geometry),
                    (0x9670, Field::Base),
                    (0x96b8, Field::Primitive),
                    (0x9ca4, Field::InstanceId),
                ],
                scalars: &[(16, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (85, Meaning::Instance)],
            }),
            group: &[4],
        },
        // View at table +0xc0 (s[12:15], loaded at 0xbeac); the root pointer loaded at 0xbef8.
        // Entered at 0xbf60; leaves to 0xcb28. Top-level node test at 0xbfb8, bottom-level at
        // 0xc660. Mask 0xff (+48 above 0xffffff, 0xc1ac); no culling (0xc5cc); force non-opaque
        // (the opacity bits 8, 0xc5d4). The body, from 0xc910 to the select at 0xc940, keeps
        // the nearest front face's t in v12 and commits where the hit kind v54 is not 0xfe, a
        // back face: it makes the kind from the sign of the reciprocal of the triangle's
        // denominator v57 (0xc910, `Meaning::Facing`) and the instance's counter-clockwise bit.
        // Committed: triangle pointer v16, t max v12, cap flag v26. The candidate: t v56, the
        // denominator's reciprocal v57, the bit v51 (0), triangle pointer v35.
        Site {
            entry: 0xbf60,
            exit: 0xcb28,
            test: 0xbfb8,
            bottom: Some(0xc660),
            ray: [12, 11, 9, 10, 8, 6, 7],
            view: 0xbeac,
            roots: &[0xbef8],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(16, Meaning::Hit), (12, Meaning::CommittedTOrEntry), (26, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0xc910,
                j: 0xc940,
                decision: 54,
                commit: Commit::Ne(0xfe),
                candidates: &[(56, Meaning::T), (57, Meaning::Facing), (51, Meaning::Zero), (35, Meaning::Hit)],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
