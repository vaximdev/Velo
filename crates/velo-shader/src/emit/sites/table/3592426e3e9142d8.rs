// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 3592426e3e9142d8 (wave32, 64-bit node tests). A wave is one probe, a lane one
// ray from the probe's position along one of the probe's directions. Eight copies of one walk
// against three structure views (table +0x80, the near structure; +0x40, the far one; +0xc0),
// each a closest-hit search whose opacity bits are the constant 2 (force non-opaque) with no
// culling and t min 0. A first phase traces, by a uniform word of the probe and whether the
// origin lies outside a sphere: the near structure alone (site 1), the far one alone (site 2), or
// the near one (site 5) and then, where it committed nothing, the far one from where the ray
// leaves the sphere with what is left of t max (site 8). A second phase, on the lanes the first
// left with no hit and no back face, traces again from a moved origin: the far structure alone
// (site 3), or the near one (site 4) and then the far one (site 6) as before. Last, some lanes
// trace the third view (site 7). Sites 1 to 6 and 8 run a candidate body: it reads a record of a
// title buffer at the candidate instance's contribution plus its geometry index and decides by
// its flag bits and the face whether to commit; it keeps the nearest t of some rejected classes
// (some with the instance's ID, or a word of the record index and primitive index) in registers
// of its own, which the code after X reads. A commit sets the committed registers from the
// candidate's and shortens t max; the walk goes on. After sites 1 to 6 and 8 the code reads
// the committed instance's contribution and index and the triangle's geometry and primitive
// (by the pointer's kind) through the committed pointers.
Entry {
    hash: 0x3592_426e_3e91_42d8,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Near structure, alone: view at table +0x80 (s[56:59], loaded at 0x34c); the root pointer
        // loaded at 0x8d8 from header +48. Entered at 0xe60 (from 0x97c); 0xe58, which puts EXEC back,
        // only by the back edge from 0x193c; leaves to 0x1940, which puts back the EXEC saved before
        // the walk. Node test at 0x10c8. Instance mask: +48 against 0x58000000 (0x120c). The cull
        // multiplier at 0x1380 is 0: no culling. The opacity bits are the constant 2 (0x1384), so
        // every triangle goes to the body: force non-opaque. A triangle is taken at 0 <= t < t max
        // (0x1414, 0x1424). The body runs from 0x1494 to the select at 0x17cc, which commits where
        // v60 is all ones. Committed: triangle pointer v22 and instance pointer v21 (0 before the
        // walk), t max v20, hit kind v12, the barycentrics v13 and v14; v44 is all ones when the
        // iteration cap was reached. The candidate: t v42, hit kind v53, triangle pointer v10,
        // instance pointer v27. The body reads the candidate instance's +52, +60 (twice) and +48
        // (twice), its triangle's +48 and +52 or +56; after X the code reads the committed
        // instance's +52, +60 (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0xe60,
            exit: 0x1940,
            test: 0x10c8,
            bottom: None,
            ray: [20, 30, 32, 35, 29, 31, 33],
            view: 0x34c,
            roots: &[0x8d8],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (22, Meaning::Hit),
                (21, Meaning::Instance),
                (20, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (44, Meaning::Zero),
            ],
            loads: &[
                (0x19ec, Field::Contribution),
                (0x1a18, Field::Base),
                (0x1a48, Field::Geometry),
                (0x1a90, Field::Base),
                (0x1ac0, Field::Geometry),
                (0x1b08, Field::InstanceIndex),
                (0x1b3c, Field::Base),
                (0x1b80, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1494,
                j: 0x17cc,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (42, Meaning::T),
                    (53, Meaning::HitKind),
                    (10, Meaning::Hit),
                    (27, Meaning::Instance),
                ],
                loads: &[
                    (0x14cc, Field::Contribution),
                    (0x14f8, Field::Base),
                    (0x1528, Field::Geometry),
                    (0x162c, Field::InstanceId),
                    (0x16ac, Field::Base),
                    (0x16f8, Field::Primitive),
                    (0x1764, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Far structure, alone: view at table +0x40 (s[24:27], loaded at 0x344); the root pointer
        // loaded at 0xb38. Entered at 0x1c18 (from 0xbd0); 0x1c10 only by the back edge from 0x25ec;
        // leaves to 0x25f0, which puts EXEC back. Node test at 0x1e80. Mask 0x58 (0x1fc4); no culling
        // (0x2138); force non-opaque (0x213c). The body runs from 0x224c to the select at 0x247c (v54
        // all ones commits). Committed: triangle pointer v11, instance pointer v16, t max v20, hit
        // kind v12, barycentrics v13 and v14, cap flag v40. The candidate: t v38, hit kind v49,
        // triangle pointer v19, instance pointer v22. The body reads the candidate instance's +52,
        // +60 and +48 and its triangle's +48; after X the loads are site 1's.
        Site {
            entry: 0x1c18,
            exit: 0x25f0,
            test: 0x1e80,
            bottom: None,
            ray: [20, 26, 28, 31, 25, 27, 29],
            view: 0x344,
            roots: &[0xb38],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (11, Meaning::Hit),
                (16, Meaning::Instance),
                (20, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x2684, Field::Contribution),
                (0x26b0, Field::Base),
                (0x26e0, Field::Geometry),
                (0x2728, Field::Base),
                (0x2758, Field::Geometry),
                (0x27a0, Field::InstanceIndex),
                (0x27d0, Field::Base),
                (0x2814, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x224c,
                j: 0x247c,
                decision: 54,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (38, Meaning::T),
                    (49, Meaning::HitKind),
                    (19, Meaning::Hit),
                    (22, Meaning::Instance),
                ],
                loads: &[
                    (0x2284, Field::Contribution),
                    (0x22b0, Field::Base),
                    (0x22e0, Field::Geometry),
                    (0x23e4, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Second phase, far structure alone: the view load of site 2; the root pointer loaded at
        // 0x2ab4. Entered at 0x2b48 (from 0x2b3c); 0x2b40 only by the back edge from 0x351c; leaves
        // to 0x3520, which puts EXEC back. Node test at 0x2db0. Mask 0x58 (0x2ef4); no culling
        // (0x3068); force non-opaque (0x306c). The body runs from 0x317c to the select at 0x33ac (v60
        // all ones commits). Committed: triangle pointer v20, instance pointer v21, t max v17, hit
        // kind v12, barycentrics v13 and v14 (entering with the values the first phase left, 0 on
        // its misses), cap flag v46. The candidate: t v44, hit kind v55, triangle pointer v23,
        // instance pointer v26. The body's loads are site 2's; after X the loads are site 1's.
        Site {
            entry: 0x2b48,
            exit: 0x3520,
            test: 0x2db0,
            bottom: None,
            ray: [17, 32, 34, 41, 31, 33, 35],
            view: 0x344,
            roots: &[0x2ab4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (20, Meaning::Hit),
                (21, Meaning::Instance),
                (17, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0x35b4, Field::Contribution),
                (0x35e0, Field::Base),
                (0x3610, Field::Geometry),
                (0x3658, Field::Base),
                (0x3688, Field::Geometry),
                (0x36cc, Field::InstanceIndex),
                (0x36f8, Field::Base),
                (0x3744, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x317c,
                j: 0x33ac,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (44, Meaning::T),
                    (55, Meaning::HitKind),
                    (23, Meaning::Hit),
                    (26, Meaning::Instance),
                ],
                loads: &[
                    (0x31b4, Field::Contribution),
                    (0x31e0, Field::Base),
                    (0x3210, Field::Geometry),
                    (0x3314, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Second phase, near structure: the view load of site 1; the root pointer loaded at 0x39a8.
        // Entered at 0x3a50 (from 0x3a44); 0x3a48 only by the back edge from 0x451c; leaves to
        // 0x4520, which puts EXEC back. Node test at 0x3ca8. Mask 0x58 (0x3dec); no culling (0x3f60);
        // force non-opaque (0x3f64). The body runs from 0x4074 to the select at 0x43ac (v70 all ones
        // commits). Committed: triangle pointer v20, instance pointer v30, t max v36, hit kind v12,
        // barycentrics v13 and v14, iteration count v32 (0 before the walk). The candidate: t v53,
        // hit kind v63, triangle pointer v22, instance pointer v34. The body's loads are site 1's.
        // With site 6 a pair: its loads after X are those after both.
        Site {
            entry: 0x3a50,
            exit: 0x4520,
            test: 0x3ca8,
            bottom: None,
            ray: [36, 40, 43, 46, 39, 41, 45],
            view: 0x34c,
            roots: &[0x39a8],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (20, Meaning::Hit),
                (30, Meaning::Instance),
                (36, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[
                (0x5cd8, Field::Contribution),
                (0x5d04, Field::Base),
                (0x5d34, Field::Geometry),
                (0x5d7c, Field::Base),
                (0x5dac, Field::Geometry),
                (0x5df8, Field::InstanceIndex),
                (0x5e2c, Field::Base),
                (0x5e70, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4074,
                j: 0x43ac,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (53, Meaning::T),
                    (63, Meaning::HitKind),
                    (22, Meaning::Hit),
                    (34, Meaning::Instance),
                ],
                loads: &[
                    (0x40ac, Field::Contribution),
                    (0x40d8, Field::Base),
                    (0x4108, Field::Geometry),
                    (0x420c, Field::InstanceId),
                    (0x4290, Field::Base),
                    (0x42d8, Field::Primitive),
                    (0x4344, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[5],
        },
        // First phase, near structure, before site 8: the view load of site 1; the root pointer
        // loaded at 0xd48. Entered at 0x4650 (from 0xdf0); 0x4648 only by the back edge from 0x511c
        // (and from a block nothing reaches); leaves to 0x5120, which puts EXEC back. Node test at
        // 0x48a8. Mask 0x58 (0x49ec); no culling (0x4b60); force non-opaque (0x4b64). The body runs
        // from 0x4c74 to the select at 0x4fac (v63 all ones commits). Committed: triangle pointer
        // v20, instance pointer v25, t max v28, hit kind v12, barycentrics v13 and v14, iteration
        // count v27. The candidate: t v46, hit kind v56, triangle pointer v10, instance pointer v30.
        // The body's loads are site 1's. With site 8 a pair: its loads after X are those after both.
        Site {
            entry: 0x4650,
            exit: 0x5120,
            test: 0x48a8,
            bottom: None,
            ray: [28, 33, 36, 39, 32, 35, 37],
            view: 0x34c,
            roots: &[0xd48],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (20, Meaning::Hit),
                (25, Meaning::Instance),
                (28, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[
                (0x97a8, Field::Contribution),
                (0x97d4, Field::Base),
                (0x9804, Field::Geometry),
                (0x984c, Field::Base),
                (0x987c, Field::Geometry),
                (0x98c8, Field::InstanceIndex),
                (0x98f4, Field::Base),
                (0x9940, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4c74,
                j: 0x4fac,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (46, Meaning::T),
                    (56, Meaning::HitKind),
                    (10, Meaning::Hit),
                    (30, Meaning::Instance),
                ],
                loads: &[
                    (0x4cac, Field::Contribution),
                    (0x4cd8, Field::Base),
                    (0x4d08, Field::Geometry),
                    (0x4e0c, Field::InstanceId),
                    (0x4e90, Field::Base),
                    (0x4ed8, Field::Primitive),
                    (0x4f44, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[7],
        },
        // Second phase, far structure after site 4, on the lanes it committed nothing, from where
        // the ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x45d4.
        // Entered at 0x5258 (from 0x4640); 0x5250 only by the back edge from 0x5c14; leaves to
        // 0x5c18, which puts EXEC back. Node test at 0x54b0. Mask 0x58 (0x55f4); no culling (0x5768);
        // force non-opaque (0x576c). The body runs from 0x587c to the select at 0x5aa4 (v61 all ones
        // commits); it starts from the registers site 4's body kept. Committed as site 4, t max v17.
        // The candidate: t v49, hit kind v59, triangle pointer v22, instance pointer v35. The body
        // reads the candidate instance's +52, +60 and +48 and its triangle's +48.
        Site {
            entry: 0x5258,
            exit: 0x5c18,
            test: 0x54b0,
            bottom: None,
            ray: [17, 36, 38, 39, 40, 41, 42],
            view: 0x344,
            roots: &[0x45d4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (20, Meaning::Hit),
                (30, Meaning::Instance),
                (17, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (32, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x587c,
                j: 0x5aa4,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (49, Meaning::T),
                    (59, Meaning::HitKind),
                    (22, Meaning::Hit),
                    (35, Meaning::Instance),
                ],
                loads: &[
                    (0x58b4, Field::Contribution),
                    (0x58e0, Field::Base),
                    (0x5910, Field::Geometry),
                    (0x5a54, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[3],
        },
        // Last, the third view at table +0xc0 (s[0:3], loaded at 0x7724); the root pointer loaded at
        // 0x779c. Entered at 0x77e8 (from 0x77d8); 0x77e0 only by the back edge from 0x7f64; leaves
        // to 0x7f68, which puts EXEC back. Node test at 0x7a50. Instance mask: any bit of +48's top
        // byte (0x7b94): 0xff. No culling (0x7cf8); force non-opaque (0x7cfc). The non-opaque path
        // is code inside one block: it keeps the nearest front face's t in v17 and commits a back
        // face. The body runs from 0x7e04 to the select at 0x7e18, which takes the candidate's
        // triangle pointer where the hit kind v47 is not 0xfe. Before the body the walk has the
        // kind from the denominator's sign in v47 and the instance's counter-clockwise bit in v49,
        // which the body XORs together. Committed: triangle pointer v19, t max v14, cap flag v46.
        // The candidate: t v43, the kind v47, the bit v49 (0: the query's front face holds the
        // instance's winding), triangle pointer v18. Nothing reads structure memory outside the
        // walk but the root.
        Site {
            entry: 0x77e8,
            exit: 0x7f68,
            test: 0x7a50,
            bottom: None,
            ray: [14, 31, 33, 40, 30, 32, 35],
            view: 0x7724,
            roots: &[0x779c],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(19, Meaning::Hit), (14, Meaning::CommittedTOrEntry), (46, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x7e04,
                j: 0x7e18,
                decision: 47,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (43, Meaning::T),
                    (47, Meaning::HitKind),
                    (49, Meaning::Zero),
                    (18, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
        // First phase, far structure after site 5, on the lanes it committed nothing, from where the
        // ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x51d8. Entered
        // at 0x8d28 (from 0x524c); 0x8d20 only by the back edge from 0x96e4 (and from a block nothing
        // reaches); leaves to 0x96e8, which puts EXEC back. Node test at 0x8f80. Mask 0x58 (0x90c4);
        // no culling (0x9238); force non-opaque (0x923c). The body runs from 0x934c to the select at
        // 0x9574 (v58 all ones commits); it starts from the registers site 5's body kept. Committed
        // as site 5, t max v29. The candidate: t v46, hit kind v56, triangle pointer v32, instance
        // pointer v33. The body reads the candidate instance's +52, +60 and +48 and its triangle's
        // +48.
        Site {
            entry: 0x8d28,
            exit: 0x96e8,
            test: 0x8f80,
            bottom: None,
            ray: [29, 34, 35, 36, 37, 38, 39],
            view: 0x344,
            roots: &[0x51d8],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (20, Meaning::Hit),
                (25, Meaning::Instance),
                (29, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x934c,
                j: 0x9574,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (46, Meaning::T),
                    (56, Meaning::HitKind),
                    (32, Meaning::Hit),
                    (33, Meaning::Instance),
                ],
                loads: &[
                    (0x9384, Field::Contribution),
                    (0x93b0, Field::Base),
                    (0x93e0, Field::Geometry),
                    (0x9524, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[4],
        },
    ],
}
