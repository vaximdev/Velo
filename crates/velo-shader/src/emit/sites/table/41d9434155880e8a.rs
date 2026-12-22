// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 41d9434155880e8a (wave32, 64-bit node test), the
// ray-traced reflections' V-buffer without the far structure: the walks of
// 6d7fe7745ab9c6d8's sites 1, 3 and 6, in other registers. By the uniform root constant s6
// one of two queries of the view at table +0x80 (s6 2, site 0, mask 0xc5; else site 1, mask
// 0xd5: s40, the readfirstlane at 0x46c of the mask chosen at 0x430, which the walks shift
// left 24 and test against the instance's +48, 0xed8 and 0x2698), whose lanes meet again at
// 0x39a8; then, on the lanes of 0x4c54, a query of the view at table +0xe0 (site 2). Sites
// 0 and 1 cull back faces (the cull multiplier folded into the triangle test is 1: 0x1050,
// 0x2810) and are closest-hit searches whose bodies, for each non-opaque candidate, run the
// title's alpha test (its records, a texture sample, and readfirstlane loops that serve one
// texture a pass) and commit where alpha is at least 0.1 (the decision v69 all ones).
// Whether a candidate is opaque is the console's own test, with no ray flag over it: the
// instance's flags bits 2 and 3 (`v_and_b32 .., s12, .. src1_sel:BYTE_3`, s12 = 12) put
// into bits 4 and 5 (`v_bfi_b32 .., 60, ..`), or'd with the triangle's +48 bit 0 and
// compared with 1 (`v_and_or_b32 .., 1, ..` and `v_cmpx_ne_u32 exec, 1, ..`: the lanes left
// run the body at C): s_mov s12 0x1014, 0x27d4; the flags' and 0x1048, 0x2808; bfi 0x1064,
// 0x2824; and_or 0x1134, 0x28f4; cmpx 0x115c, 0x291c. A triangle is taken at 0 <= t < t max
// (0x10e4 and 0x10f4, 0x28a4 and 0x28b4): t min 0. Each walk counts its passes in a scalar
// from 0 and sets a flag to all ones where the count reaches the constant buffer's cap
// (s63, +0x1ac): the query has no cap, the flag is 0. After each of sites 0 and 1 the code
// reads the committed hit's instance contribution, geometry, the bottom structure's header
// +60 (`Field::Scale`), the triangle's order byte at +60 and its corners, the instance's
// object-to-world rows at +0, +16 and +32 and its instance index, and at the join the
// triangle's primitive: from the corners and rows it makes the hit's geometric normal,
// turned by the hit kind. The corners' loads are 6d7f's (`Field::TriangleVertex`: the first
// corner at the second load, the second at the first, the third at the third). Sites 0 and
// 1 are a group (each under its own lanes, read at the join): their loads after X are those
// after both, listed with the first. The third walk culls nothing and takes every triangle
// as not opaque; its body keeps the nearest front face's t and a back face commits.
Entry {
    hash: 0x41d9_4341_5588_0e8a,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // s6 2: view at table +0x80 (s[12:15], loaded at 0x600); the root pointer loaded at
        // 0x81c. Entered at 0xb30 (from 0x8d0); 0xb28, which puts EXEC back, is reached
        // only by its back edge from 0x1d0c; leaves to 0x1d10. Node test at 0xd9c.
        // Committed: triangle pointer v40, instance pointer v43, t max v31, hit kind v39,
        // the barycentrics v32 and v33 (selected at J 0x1b9c from the candidate's I and J);
        // v42 is all ones when the pass cap was reached (0xd14).
        Site {
            entry: 0xb30,
            exit: 0x1d10,
            test: 0xd9c,
            bottom: None,
            ray: [31, 35, 36, 44, 45, 47, 53],
            view: 0x600,
            roots: &[0x81c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(40),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (40, Meaning::Hit),
                (43, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (39, Meaning::HitKind),
                (32, Meaning::BaryI),
                (33, Meaning::BaryJ),
                (42, Meaning::Zero),
            ],
            loads: &[
                (0x1dc8, Field::Contribution),
                (0x1df8, Field::Base),
                (0x1e28, Field::Geometry),
                (0x1e74, Field::Base),
                (0x1ea4, Field::Geometry),
                (0x1ef0, Field::Base),
                (0x1f34, Field::Scale),
                (0x1f3c, Field::TriangleOrder),
                (0x2000, Field::TriangleVertex(0)),
                (0x2008, Field::TriangleVertex(3)),
                (0x2018, Field::TriangleVertex(6)),
                (0x2224, Field::ObjectToWorld(0)),
                (0x2238, Field::ObjectToWorld(4)),
                (0x2244, Field::ObjectToWorld(8)),
                (0x22c8, Field::InstanceIndex),
                (0x3484, Field::Contribution),
                (0x34b4, Field::Base),
                (0x34e4, Field::Geometry),
                (0x3530, Field::Base),
                (0x3560, Field::Geometry),
                (0x35ac, Field::Base),
                (0x35f0, Field::Scale),
                (0x35f8, Field::TriangleOrder),
                (0x36bc, Field::TriangleVertex(0)),
                (0x36c4, Field::TriangleVertex(3)),
                (0x36d4, Field::TriangleVertex(6)),
                (0x38e4, Field::ObjectToWorld(0)),
                (0x38f8, Field::ObjectToWorld(4)),
                (0x3904, Field::ObjectToWorld(8)),
                (0x3988, Field::InstanceIndex),
                (0x39b8, Field::Base),
                (0x3a00, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1164,
                j: 0x1b9c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (56, Meaning::T),
                    (66, Meaning::HitKind),
                    (24, Meaning::Hit),
                    (34, Meaning::Instance),
                    (64, Meaning::BaryI),
                    (65, Meaning::BaryJ),
                ],
                loads: &[
                    (0x119c, Field::Contribution),
                    (0x11c8, Field::Base),
                    (0x11f8, Field::Geometry),
                    (0x1294, Field::InstanceId),
                    (0x131c, Field::Base),
                    (0x1364, Field::Primitive),
                    (0x13e4, Field::InstanceId),
                    (0x1480, Field::InstanceId),
                    (0x14d0, Field::Base),
                    (0x1500, Field::Geometry),
                    (0x155c, Field::Base),
                    (0x15a8, Field::Primitive),
                ],
                scalars: &[],
            }),
            group: &[1],
        },
        // Otherwise: the view load of site 0; the root pointer loaded at 0xa68. Entered at
        // 0x22f0 (from 0xb20); leaves to 0x33c8. Node test at 0x255c. Committed: triangle
        // pointer v40, instance pointer v42, t max v31, hit kind v39, barycentrics v32 and
        // v33 (J 0x3254), cap flag v41 (0x24d4). Its loads are site 0's.
        Site {
            entry: 0x22f0,
            exit: 0x33c8,
            test: 0x255c,
            bottom: None,
            ray: [31, 34, 35, 43, 44, 45, 52],
            view: 0x600,
            roots: &[0xa68],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: mask_s(40),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (40, Meaning::Hit),
                (42, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (39, Meaning::HitKind),
                (32, Meaning::BaryI),
                (33, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2924,
                j: 0x3254,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (54, Meaning::T),
                    (64, Meaning::HitKind),
                    (24, Meaning::Hit),
                    (29, Meaning::Instance),
                    (62, Meaning::BaryI),
                    (63, Meaning::BaryJ),
                ],
                loads: &[
                    (0x295c, Field::Contribution),
                    (0x2988, Field::Base),
                    (0x29b8, Field::Geometry),
                    (0x2a8c, Field::Base),
                    (0x2ad4, Field::Primitive),
                    (0x3104, Field::Base),
                    (0x314c, Field::Primitive),
                    (0x31cc, Field::InstanceId),
                    (0x3234, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[0],
        },
        // View at table +0xe0 (s[12:15], loaded at 0x4c5c); the root pointer loaded at
        // 0x4cdc. Entered at 0x4d20 (from 0x4d14); leaves to 0x54a0, which puts EXEC back.
        // Node test at 0x4f8c. Mask 0xff (+48 above 0xffffff, 0x50cc); no culling
        // (0x5238); force non-opaque (the opacity bits 2, 0x523c). The body, from 0x533c to
        // the select at 0x5350, keeps the nearest front face's t in v13 and commits where
        // the hit kind v52 is not 0xfe, a back face; it XORs the instance's
        // counter-clockwise bit v54 into the kind from the denominator's sign v52 itself.
        // Committed: triangle pointer v23, t max v12, cap flag v51 (0x4f04). The candidate:
        // t v48, the kind v52, the bit v54 (0), triangle pointer v16.
        Site {
            entry: 0x4d20,
            exit: 0x54a0,
            test: 0x4f8c,
            bottom: None,
            ray: [12, 36, 38, 45, 33, 37, 40],
            view: 0x4c5c,
            roots: &[0x4cdc],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(23, Meaning::Hit), (12, Meaning::CommittedTOrEntry), (51, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x533c,
                j: 0x5350,
                decision: 52,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (48, Meaning::T),
                    (52, Meaning::HitKind),
                    (54, Meaning::Zero),
                    (16, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
