// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 306e8053bb5c7b83 (wave32, 32-bit node
// tests: the top level walked by the whole wave together, the bottom level per lane):
// f22a76fcb967ee59's five queries in the 32-bit form, the walks and bodies those of
// 3adb6fc86da11a5b. A lane is one ray of a screen probe (origin the probe's position moved 1e-4
// along the direction, t max from the cascade search or 10000). Lanes outside a sphere (radius
// s54) trace the structure at table +0x20 alone (site 0); the others trace the one at +0x60
// (site 1) and, where that commits nothing (0x2ae4), the +0x20 one again from where the ray
// leaves the sphere with what is left of t max (site 2). Sites 0 to 2 are closest-hit searches
// that cull back faces, the instance's flags and the triangle's opaque bit deciding opacity, a
// non-opaque candidate going to a body that reads a record of a title buffer (s[16:19]) at the
// candidate instance's contribution plus its geometry index and decides by the record's bits
// whether to commit, keeping the nearest t of some rejected classes in registers of its own for
// the code after X. The candidate instance is the wave's (its pointer s63, s62, s61; its node
// address the view's base masked with an SGPR holding 0xff plus its node offset in two SGPRs);
// no body has a scalar load or a first lane's read. After site 0, and at the join of sites 1
// and 2 (a group: site 2 takes over site 1's committed registers, its lanes those site 1 left
// without a hit), the code reads the committed instance's contribution and index and the
// triangle's geometry and primitive. Then, on the lanes with no hit, the structure at +0xc0 is
// traced (site 3), and on the others (0x49c8) the test at 0x4a00 lets through, the same
// structure again (site 4): both with every triangle non-opaque and no culling, a body inside
// one block that keeps the nearest front face's t and commits a back face, with the instance's
// counter-clockwise bit from the wave's instance flags in a scalar (s32, s24: 0), as 3adb's
// sites 1 and 2. Each walk counts its passes from 0 in a register of the lane and leaves where
// the count reaches the cap s52 (a constant-buffer word, loaded at 0x608), which the code after
// X tests: the query has no cap, the count is 0.
Entry {
    hash: 0x306e_8053_bb5c_7b83,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Outside the sphere: view at table +0x20 (s[20:23], loaded at 0x600; its base copied
        // to s6 s7 at 0x7bc); the root pointer loaded at 0x7f0 from header +48. Entered at
        // 0x8a8; leaves to 0x1680. Top-level node test at 0x900, bottom-level at 0xfc0: t max
        // v28, origin v22 v23 v24, direction v7 v8 v9. Mask: +48 against 0xda000000 (0xaf4).
        // The cull multiplier at 0xf30 is 1: cull back faces. The opacity bits are the
        // instance's flags (0x125c) and the triangle's bit (0x127c): no opacity flag. A
        // triangle is taken at 0 <= t < t max (0x121c, 0x1224). The body runs from 0x12a0 to
        // the compare at 0x1464 (v54 all ones commits). Committed: triangle pointer v30 and
        // instance pointer v31 (0 before the walk), t max v28, hit kind v17 and barycentrics
        // v27 v29 (0 before the walk), pass count v18. The candidate: t v50, triangle pointer
        // v26; the instance pointer s63, its node offset s40 s41 and the mask s1 (0xff,
        // 0x126c). The body reads the candidate instance's +52, +60 and +48 and its triangle's
        // +48; after X the code reads the committed instance's +52, +60 (three times) and +112
        // and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x8a8,
            exit: 0x1680,
            test: 0x900,
            bottom: Some(0xfc0),
            ray: [28, 22, 23, 24, 7, 8, 9],
            view: 0x600,
            roots: &[0x7f0],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (30, Meaning::Hit),
                (31, Meaning::Instance),
                (28, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (27, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (18, Meaning::Zero),
            ],
            loads: &[
                (0x172c, Field::Contribution),
                (0x1758, Field::Base),
                (0x178c, Field::Geometry),
                (0x17d4, Field::Base),
                (0x1808, Field::Geometry),
                (0x1850, Field::InstanceIndex),
                (0x1884, Field::Base),
                (0x18c4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x12a0,
                j: 0x1464,
                decision: 54,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(50, Meaning::T), (26, Meaning::Hit)],
                loads: &[
                    (0x12d0, Field::Contribution),
                    (0x1304, Field::Base),
                    (0x1334, Field::Geometry),
                    (0x13dc, Field::InstanceId),
                ],
                scalars: &[
                    (1, Meaning::Offset),
                    (40, Meaning::Offset),
                    (41, Meaning::Offset),
                    (63, Meaning::Instance),
                ],
            }),
            group: &[],
        },
        // Inside the sphere: view at table +0x60 (s[24:27], loaded at 0x1aa0); the root pointer
        // loaded at 0x1b20. Entered at 0x1ba8; leaves to 0x2ac0. Top-level node test at 0x1c00,
        // bottom-level at 0x22c0: t max v37 (site 0's, copied at 0x1b60), origin v18 v19 v20,
        // direction v7 v8 v9. Mask 0xda (0x1df4); cull back faces (0x2230); opacity as site 0
        // (0x255c, 0x2578). t min 0 (0x251c). The body runs from 0x25a0 to the compare at
        // 0x288c (v62 all ones commits). Committed: triangle pointer v33, instance pointer v35,
        // t max v37, hit kind v29, barycentrics v31 v34, pass count v22. The candidate: t v54,
        // triangle pointer v36; the instance pointer s62, its node offset s22 s23, the mask s1
        // (0xff, 0x2588). The body reads the candidate instance's +52, +60 (twice) and +48
        // (twice), its triangle's +48 and +52 or +56. With the next site a group: its loads
        // after X are those at the join (0x3a68 to 0x3c04).
        Site {
            entry: 0x1ba8,
            exit: 0x2ac0,
            test: 0x1c00,
            bottom: Some(0x22c0),
            ray: [37, 18, 19, 20, 7, 8, 9],
            view: 0x1aa0,
            roots: &[0x1b20],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (35, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (31, Meaning::BaryI),
                (34, Meaning::BaryJ),
                (22, Meaning::Zero),
            ],
            loads: &[
                (0x3a68, Field::Contribution),
                (0x3a94, Field::Base),
                (0x3ac8, Field::Geometry),
                (0x3b10, Field::Base),
                (0x3b44, Field::Geometry),
                (0x3b90, Field::InstanceIndex),
                (0x3bc4, Field::Base),
                (0x3c04, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x25a0,
                j: 0x288c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (36, Meaning::Hit)],
                loads: &[
                    (0x25d0, Field::Contribution),
                    (0x2604, Field::Base),
                    (0x2634, Field::Geometry),
                    (0x26d8, Field::InstanceId),
                    (0x2768, Field::Base),
                    (0x27b0, Field::Primitive),
                    (0x282c, Field::InstanceId),
                ],
                scalars: &[
                    (1, Meaning::Offset),
                    (22, Meaning::Offset),
                    (23, Meaning::Offset),
                    (62, Meaning::Instance),
                ],
            }),
            group: &[2],
        },
        // The structure of site 0 again (its view load; the base read again at 0x2b54), on the
        // lanes site 1 committed nothing, from where the ray leaves the sphere (v38, 0x2b28):
        // the root pointer loaded at 0x2b6c. Entered at 0x2be8; leaves to 0x39a0. Top-level
        // node test at 0x2c40, bottom-level at 0x32f0: t max v25 (what is left of t max,
        // 0x2b30), origin v18 v19 v20 (moved to the sphere's edge, 0x2bb8), direction v7 v8 v9.
        // Mask 0xda (0x2e34); cull back faces (0x3260); opacity as site 0 (0x358c, 0x35ac); t
        // min 0 (0x354c). The body runs from 0x35d0 to the compare at 0x378c (v57 all ones
        // commits); it starts from the registers site 1's body kept. Committed as site 1
        // (entering with its hit kind and barycentrics; the pointers 0, 0x2bcc and 0x2bd0), t
        // max v25, pass count v22 (0, 0x2bd4). The candidate: t v54, triangle pointer v39; the
        // instance pointer s61, its node offset s22 s23, the mask s29 (0xff, 0x35a0). The body
        // reads the candidate instance's +52, +60 and +48 and its triangle's +48.
        Site {
            entry: 0x2be8,
            exit: 0x39a0,
            test: 0x2c40,
            bottom: Some(0x32f0),
            ray: [25, 18, 19, 20, 7, 8, 9],
            view: 0x600,
            roots: &[0x2b6c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (35, Meaning::Instance),
                (25, Meaning::CommittedTOrEntry),
                (29, Meaning::HitKind),
                (31, Meaning::BaryI),
                (34, Meaning::BaryJ),
                (22, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x35d0,
                j: 0x378c,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (39, Meaning::Hit)],
                loads: &[
                    (0x3600, Field::Contribution),
                    (0x3634, Field::Base),
                    (0x3664, Field::Geometry),
                    (0x3744, Field::InstanceId),
                ],
                scalars: &[
                    (29, Meaning::Offset),
                    (22, Meaning::Offset),
                    (23, Meaning::Offset),
                    (61, Meaning::Instance),
                ],
            }),
            group: &[1],
        },
        // The structure at table +0xc0 (s[20:23], loaded at 0x3c4c) from the probe's position;
        // the root pointer loaded at 0x3cb4. Entered at 0x3d38; leaves to 0x4908. Top-level
        // node test at 0x3d90, bottom-level at 0x4440: t max v16 (10000), origin v10 v12 v13,
        // direction v7 v8 v9. Mask 0xff (+48 above 0xffffff, 0x3f84); the cull multiplier at
        // 0x43b8 is 0: no culling; the opacity bits the constant 8 (0x43c0): force non-opaque.
        // A triangle is taken at 0 <= t < t max (0x469c, 0x46a4). The body, from 0x46f0 to the
        // select at 0x4720, keeps the nearest front face's t in v28 and commits where the hit
        // kind v50 is not 0xfe, a back face: it makes the kind from the sign of the reciprocal
        // of the triangle's denominator v53 (`Meaning::Facing`) and the instance's
        // counter-clockwise bit, bit 1 of s32 (0). Committed: triangle pointer v35, t max v16,
        // pass count v34. The candidate: t v52, the denominator's reciprocal v53, triangle
        // pointer v37.
        Site {
            entry: 0x3d38,
            exit: 0x4908,
            test: 0x3d90,
            bottom: Some(0x4440),
            ray: [16, 10, 12, 13, 7, 8, 9],
            view: 0x3c4c,
            roots: &[0x3cb4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (35, Meaning::Hit),
                (16, Meaning::CommittedTOrEntry),
                (34, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x46f0,
                j: 0x4720,
                decision: 50,
                commit: Commit::Ne(0xfe),
                candidates: &[(52, Meaning::T), (53, Meaning::Facing), (37, Meaning::Hit)],
                loads: &[],
                scalars: &[(32, Meaning::Zero)],
            }),
            group: &[],
        },
        // The structure of site 3 again (its view load; the base read again at 0x4a0c); the
        // root pointer loaded at 0x4a2c. Entered at 0x4ab0; leaves to 0x5680. Top-level node
        // test at 0x4b08, bottom-level at 0x51b8: t max v28 (10000), origin v10 v12 v13,
        // direction v7 v8 v9. Mask 0xff (0x4cfc); no culling (0x5130); force non-opaque
        // (0x5138); t min 0 (0x5414). As site 3: the body, from 0x5468 to the select at 0x5498,
        // keeps the nearest front face's t in v29 and commits where the hit kind v52 is not
        // 0xfe; the counter-clockwise bit is bit 1 of s24 (0). Committed: triangle pointer v32,
        // t max v28, pass count v37. The candidate: t v54, the denominator's reciprocal v55,
        // triangle pointer v39.
        Site {
            entry: 0x4ab0,
            exit: 0x5680,
            test: 0x4b08,
            bottom: Some(0x51b8),
            ray: [28, 10, 12, 13, 7, 8, 9],
            view: 0x3c4c,
            roots: &[0x4a2c],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (32, Meaning::Hit),
                (28, Meaning::CommittedTOrEntry),
                (37, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x5468,
                j: 0x5498,
                decision: 52,
                commit: Commit::Ne(0xfe),
                candidates: &[(54, Meaning::T), (55, Meaning::Facing), (39, Meaning::Hit)],
                loads: &[],
                scalars: &[(24, Meaning::Zero)],
            }),
            group: &[],
        },
    ],
}
