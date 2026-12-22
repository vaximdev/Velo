// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 3adb6fc86da11a5b (wave32, 32-bit node tests: the
// top level walked by the whole wave together, the bottom level per lane): 9ac4b1d124bf5473's
// three queries in the 32-bit form. A lane is one ray of a screen probe (origin the probe's
// position moved 1e-4 along the direction, t max from the cascade search or 10000; lanes whose
// origin or direction is NaN or infinite trace nothing, 0x604 to 0x798). Site 0 traces the
// structure at table +0x60: a closest-hit search that culls back faces, the instance's flags
// and the triangle's opaque bit deciding opacity, a non-opaque candidate going to a body that
// reads a record of a title buffer (s[16:19]) at the candidate instance's contribution plus its
// geometry index and decides by the record's bits (0x1000, 0x800, 0x3c000 and 9) whether to
// commit, keeping the nearest t of some rejected classes (some with the instance's ID or a word
// of the primitive index) in registers of its own (v15 v24, v26, v31 v32, v35 v36, set before
// E) for the code after X. In the 32-bit form the candidate instance is the wave's (its pointer
// s62, its node address the view's base masked with s1 plus the offset s[22:23]); the body has
// no scalar load and no first lane's read. After X the code reads the committed instance's
// contribution and index and the triangle's geometry and primitive. Then on the lanes site 0
// did not hit (or whose instance ID was 0x3ff) the structure at +0xc0 is traced from the
// probe's position (site 1) and, on the other lanes (site 0's hits, 0x27e0), the same structure
// again (site 2): both with every triangle non-opaque and no culling, a body inside one block
// that keeps the nearest front face's t and commits a back face, as 0fa0a1fcb90a8d21's third
// site; the instance's counter-clockwise bit comes from the wave's instance flags in a scalar
// (s32, s24), which the body reads with `v_bfe_u32 .., 1, 1`: 0, as the vector one of 0fa0's.
// Each walk counts its passes from 0 in a register of the lane and leaves where the count
// reaches the cap s50 (a constant-buffer word, loaded at 0x5f4), which the code after X tests:
// the query has no cap, the count is 0.
Entry {
    hash: 0x3adb_6fc8_6da1_1a5b,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x60 (s[20:23], loaded at 0x79c); the root pointer loaded at 0x7fc
        // from header +48. Entered at 0x8b0; leaves to 0x17c8. Top-level node test at 0x908,
        // bottom-level at 0xfc8: t max v27, origin v21 v22 v23, direction v7 v8 v9. Mask: +48
        // against 0xda000000 (0xafc). The cull multiplier at 0xf38 is 1: cull back faces. The
        // opacity bits are the instance's flags (0x1264) and the triangle's bit (0x1284), as
        // D3D12 decides: no opacity flag. A triangle is taken at 0 <= t < t max (0x1224,
        // 0x122c). The body runs from 0x12a8 to the compare at 0x1594 (v59 all ones commits).
        // Committed: triangle pointer v33 and instance pointer v34 (0 before the walk), t max
        // v27, hit kind v28 and barycentrics v29 v30 (0 before the walk), pass count v17. The
        // candidate: t v52, triangle pointer v25; the instance pointer s62, its node offset s22
        // s23 and the mask s1 (0xff, 0x1274) the body makes its address with. The body reads
        // the candidate instance's +52, +60 (twice) and +48 (twice), its triangle's +48 and +52
        // or +56; after X the code reads the committed instance's +52, +60 (three times) and
        // +112 and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x8b0,
            exit: 0x17c8,
            test: 0x908,
            bottom: Some(0xfc8),
            ray: [27, 21, 22, 23, 7, 8, 9],
            view: 0x79c,
            roots: &[0x7fc],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (27, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (29, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (17, Meaning::Zero),
            ],
            loads: &[
                (0x1888, Field::Contribution),
                (0x18b4, Field::Base),
                (0x18e8, Field::Geometry),
                (0x1930, Field::Base),
                (0x1964, Field::Geometry),
                (0x19b4, Field::InstanceIndex),
                (0x19e4, Field::Base),
                (0x1a24, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x12a8,
                j: 0x1594,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (25, Meaning::Hit)],
                loads: &[
                    (0x12d8, Field::Contribution),
                    (0x130c, Field::Base),
                    (0x133c, Field::Geometry),
                    (0x13e0, Field::InstanceId),
                    (0x1470, Field::Base),
                    (0x14b8, Field::Primitive),
                    (0x1534, Field::InstanceId),
                ],
                scalars: &[
                    (1, Meaning::Offset),
                    (22, Meaning::Offset),
                    (23, Meaning::Offset),
                    (62, Meaning::Instance),
                ],
            }),
            group: &[],
        },
        // The structure at table +0xc0 (s[20:23], loaded at 0x1a64) from the probe's position;
        // the root pointer loaded at 0x1acc. Entered at 0x1b50; leaves to 0x2720. Top-level
        // node test at 0x1ba8, bottom-level at 0x2258: t max v26 (10000), origin v10 v12 v13,
        // direction v7 v8 v9. Mask 0xff (+48 above 0xffffff, 0x1d9c); the cull multiplier at
        // 0x21d0 is 0: no culling; the opacity bits the constant 8 (0x21d8): force non-opaque.
        // A triangle is taken at 0 <= t < t max (0x24b4, 0x24bc). The body, from 0x2508 to the
        // select at 0x2538, keeps the nearest front face's t in v27 and commits where the hit
        // kind v49 is not 0xfe, a back face: it makes the kind from the sign of the reciprocal
        // of the triangle's denominator v52 (`Meaning::Facing`) and the instance's
        // counter-clockwise bit, bit 1 of s32 (the wave's instance flags, the readfirstlane at
        // 0x2200: 0). Committed: triangle pointer v32, t max v26, pass count v34. The
        // candidate: t v51, the denominator's reciprocal v52, triangle pointer v36.
        Site {
            entry: 0x1b50,
            exit: 0x2720,
            test: 0x1ba8,
            bottom: Some(0x2258),
            ray: [26, 10, 12, 13, 7, 8, 9],
            view: 0x1a64,
            roots: &[0x1acc],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (32, Meaning::Hit),
                (26, Meaning::CommittedTOrEntry),
                (34, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2508,
                j: 0x2538,
                decision: 49,
                commit: Commit::Ne(0xfe),
                candidates: &[(51, Meaning::T), (52, Meaning::Facing), (36, Meaning::Hit)],
                loads: &[],
                scalars: &[(32, Meaning::Zero)],
            }),
            group: &[],
        },
        // The structure of site 1 again (its view load; the base read again at 0x281c); the
        // root pointer loaded at 0x283c. Entered at 0x28c0; leaves to 0x3490. Top-level node
        // test at 0x2918, bottom-level at 0x2fc8: t max v28 (10000), origin v10 v12 v13,
        // direction v7 v8 v9. Mask 0xff (0x2b0c); no culling (0x2f40); force non-opaque
        // (0x2f48); t min 0 (0x3224). As site 1: the body, from 0x3278 to the select at 0x32a8,
        // keeps the nearest front face's t in v29 and commits where the hit kind v51 is not
        // 0xfe; the counter-clockwise bit is bit 1 of s24 (0). Committed: triangle pointer v36,
        // t max v28, pass count v35. The candidate: t v53, the denominator's reciprocal v54,
        // triangle pointer v38.
        Site {
            entry: 0x28c0,
            exit: 0x3490,
            test: 0x2918,
            bottom: Some(0x2fc8),
            ray: [28, 10, 12, 13, 7, 8, 9],
            view: 0x1a64,
            roots: &[0x283c],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (36, Meaning::Hit),
                (28, Meaning::CommittedTOrEntry),
                (35, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3278,
                j: 0x32a8,
                decision: 51,
                commit: Commit::Ne(0xfe),
                candidates: &[(53, Meaning::T), (54, Meaning::Facing), (38, Meaning::Hit)],
                loads: &[],
                scalars: &[(24, Meaning::Zero)],
            }),
            group: &[],
        },
    ],
}
