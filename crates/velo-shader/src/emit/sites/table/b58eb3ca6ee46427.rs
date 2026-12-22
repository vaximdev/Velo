// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// A probe gather (wave32, 64-bit node tests), built as 3592 is: a wave is one probe, a lane one
// ray from the probe's position along one of its directions; the same eight walks against the
// same three views (s5-table +0x80, +0x40, +0xc0), in the same two phases and the same pairs
// (sites 5 and 8 in the first, 4 and 6 in the second), site 7 last. Each walk is a closest-hit
// search with force non-opaque, no culling and t min 0. The candidate bodies (all but site 7)
// read a material record at the candidate instance's contribution plus its geometry index and
// decide by its flag bits and the face, keeping the nearest t of some rejected classes (some
// with the instance's ID or a word of the record index and primitive index) for the code
// after X; after sites 1 to 6 and 8 the code reads the committed instance's contribution and
// index and the triangle's geometry and primitive through the committed pointers.
Entry {
    hash: 0xb58e_b3ca_6ee4_6427,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Near structure, alone: view at table +0x80 (s[56:59], loaded at 0x98); the root pointer
        // loaded at 0x7f0 from header +48. Entered at 0xd80 (from 0x898); 0xd78, which puts EXEC
        // back, only by the back edge from 0x1848 (and from a block nothing reaches); leaves to
        // 0x1860, which puts back the EXEC saved before the walk. Node test at 0xfe8. Instance mask:
        // +48 against 0x58000000 (0x112c). The cull multiplier at 0x12a0 is 0: no culling. The
        // opacity bits are the constant 2 (0x12a4): force non-opaque. A triangle is taken at
        // 0 <= t < t max (0x1334). The body runs from 0x13b4 to the select at 0x16ec, which commits
        // where v61 is all ones. Committed: triangle pointer v23 and instance pointer v22 (0 before
        // the walk), t max v21, hit kind v12, barycentrics v13 and v14; v45 is all ones when the
        // iteration cap was reached. The candidate: t v43, hit kind v54, triangle pointer v15,
        // instance pointer v28. The body reads the candidate instance's +52, +60 (twice) and +48
        // (twice), its triangle's +48 and +52 or +56; after X the code reads the committed
        // instance's +52, +60 (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0xd80,
            exit: 0x1860,
            test: 0xfe8,
            bottom: None,
            ray: [21, 31, 33, 36, 30, 32, 34],
            view: 0x98,
            roots: &[0x7f0],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (23, Meaning::Hit),
                (22, Meaning::Instance),
                (21, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (45, Meaning::Zero),
            ],
            loads: &[
                (0x190c, Field::Contribution),
                (0x1938, Field::Base),
                (0x1968, Field::Geometry),
                (0x19b0, Field::Base),
                (0x19e0, Field::Geometry),
                (0x1a28, Field::InstanceIndex),
                (0x1a50, Field::Base),
                (0x1aa0, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x13b4,
                j: 0x16ec,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (43, Meaning::T),
                    (54, Meaning::HitKind),
                    (15, Meaning::Hit),
                    (28, Meaning::Instance),
                ],
                loads: &[
                    (0x13ec, Field::Contribution),
                    (0x1418, Field::Base),
                    (0x1448, Field::Geometry),
                    (0x154c, Field::InstanceId),
                    (0x15cc, Field::Base),
                    (0x1618, Field::Primitive),
                    (0x1684, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Far structure, alone: view at table +0x40 (s[52:55], loaded at 0x7c); the root pointer
        // loaded at 0xa54. Entered at 0x1b38 (from 0xaec); 0x1b30 only by the back edge from 0x24f8;
        // leaves to 0x2510, which puts EXEC back. Node test at 0x1da0. Mask 0x58 (0x1ee4); no culling
        // (0x2058); force non-opaque (0x205c). The body runs from 0x216c to the select at 0x239c (v55
        // all ones commits). Committed: triangle pointer v15, instance pointer v17, t max v21, hit
        // kind v12, barycentrics v13 and v14, cap flag v41. The candidate: t v39, hit kind v50,
        // triangle pointer v20, instance pointer v24. The body reads the candidate instance's +52,
        // +60 and +48 and its triangle's +48; after X the loads are site 1's.
        Site {
            entry: 0x1b38,
            exit: 0x2510,
            test: 0x1da0,
            bottom: None,
            ray: [21, 27, 29, 32, 26, 28, 30],
            view: 0x7c,
            roots: &[0xa54],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (15, Meaning::Hit),
                (17, Meaning::Instance),
                (21, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x25a4, Field::Contribution),
                (0x25d0, Field::Base),
                (0x2600, Field::Geometry),
                (0x2648, Field::Base),
                (0x2678, Field::Geometry),
                (0x26c0, Field::InstanceIndex),
                (0x26f0, Field::Base),
                (0x2734, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x216c,
                j: 0x239c,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (39, Meaning::T),
                    (50, Meaning::HitKind),
                    (20, Meaning::Hit),
                    (24, Meaning::Instance),
                ],
                loads: &[
                    (0x21a4, Field::Contribution),
                    (0x21d0, Field::Base),
                    (0x2200, Field::Geometry),
                    (0x2304, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Second phase, far structure alone: the view load of site 2; the root pointer loaded at
        // 0x29d4. Entered at 0x2a68 (from 0x2a5c); 0x2a60 only by the back edge from 0x3428; leaves
        // to 0x3440, which puts EXEC back. Node test at 0x2cd0. Mask 0x58 (0x2e14); no culling
        // (0x2f88); force non-opaque (0x2f8c). The body runs from 0x309c to the select at 0x32cc (v61
        // all ones commits). Committed: triangle pointer v21, instance pointer v22, t max v18, hit
        // kind v12, barycentrics v13 and v14, cap flag v47. The candidate: t v45, hit kind v56,
        // triangle pointer v24, instance pointer v27. The body's loads are site 2's; after X the
        // loads are site 1's.
        Site {
            entry: 0x2a68,
            exit: 0x3440,
            test: 0x2cd0,
            bottom: None,
            ray: [18, 33, 35, 42, 32, 34, 36],
            view: 0x7c,
            roots: &[0x29d4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (21, Meaning::Hit),
                (22, Meaning::Instance),
                (18, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (47, Meaning::Zero),
            ],
            loads: &[
                (0x34d4, Field::Contribution),
                (0x3500, Field::Base),
                (0x3530, Field::Geometry),
                (0x3578, Field::Base),
                (0x35a8, Field::Geometry),
                (0x35ec, Field::InstanceIndex),
                (0x3618, Field::Base),
                (0x3664, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x309c,
                j: 0x32cc,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (45, Meaning::T),
                    (56, Meaning::HitKind),
                    (24, Meaning::Hit),
                    (27, Meaning::Instance),
                ],
                loads: &[
                    (0x30d4, Field::Contribution),
                    (0x3100, Field::Base),
                    (0x3130, Field::Geometry),
                    (0x3234, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Second phase, near structure: the view load of site 1; the root pointer loaded at 0x38c8.
        // Entered at 0x3970 (from 0x3964); 0x3968 only by the back edge from 0x4428; leaves to
        // 0x4440, which puts EXEC back. Node test at 0x3bc8. Mask 0x58 (0x3d0c); no culling (0x3e80);
        // force non-opaque (0x3e84). The body runs from 0x3f94 to the select at 0x42cc (v72 all ones
        // commits). Committed: triangle pointer v21, instance pointer v31, t max v37, hit kind v12,
        // barycentrics v13 and v14, iteration count v33. The candidate: t v54, hit kind v64,
        // triangle pointer v23, instance pointer v38. The body's loads are site 1's. With site 6 a
        // pair: its loads after X are those after both.
        Site {
            entry: 0x3970,
            exit: 0x4440,
            test: 0x3bc8,
            bottom: None,
            ray: [37, 41, 43, 47, 40, 42, 45],
            view: 0x98,
            roots: &[0x38c8],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (21, Meaning::Hit),
                (31, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0x5bf8, Field::Contribution),
                (0x5c24, Field::Base),
                (0x5c54, Field::Geometry),
                (0x5c9c, Field::Base),
                (0x5ccc, Field::Geometry),
                (0x5d18, Field::InstanceIndex),
                (0x5d48, Field::Base),
                (0x5d90, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x3f94,
                j: 0x42cc,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (54, Meaning::T),
                    (64, Meaning::HitKind),
                    (23, Meaning::Hit),
                    (38, Meaning::Instance),
                ],
                loads: &[
                    (0x3fcc, Field::Contribution),
                    (0x3ff8, Field::Base),
                    (0x4028, Field::Geometry),
                    (0x412c, Field::InstanceId),
                    (0x41ac, Field::Base),
                    (0x41f8, Field::Primitive),
                    (0x4264, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[5],
        },
        // First phase, near structure, before site 8: the view load of site 1; the root pointer
        // loaded at 0xc64. Entered at 0x4570 (from 0xd0c); 0x4568 only by the back edge from 0x5028
        // (and from a block nothing reaches); leaves to 0x5040, which puts EXEC back. Node test at
        // 0x47c8. Mask 0x58 (0x490c); no culling (0x4a80); force non-opaque (0x4a84). The body runs
        // from 0x4b94 to the select at 0x4ecc (v64 all ones commits). Committed: triangle pointer
        // v21, instance pointer v26, t max v29, hit kind v12, barycentrics v13 and v14, iteration
        // count v28. The candidate: t v47, hit kind v57, triangle pointer v11, instance pointer v17.
        // The body's loads are site 1's. With site 8 a pair: its loads after X are those after both.
        Site {
            entry: 0x4570,
            exit: 0x5040,
            test: 0x47c8,
            bottom: None,
            ray: [29, 34, 37, 40, 33, 35, 39],
            view: 0x98,
            roots: &[0xc64],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (21, Meaning::Hit),
                (26, Meaning::Instance),
                (29, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[
                (0x8f70, Field::Contribution),
                (0x8f9c, Field::Base),
                (0x8fcc, Field::Geometry),
                (0x9014, Field::Base),
                (0x9044, Field::Geometry),
                (0x9090, Field::InstanceIndex),
                (0x90c4, Field::Base),
                (0x9108, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4b94,
                j: 0x4ecc,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (47, Meaning::T),
                    (57, Meaning::HitKind),
                    (11, Meaning::Hit),
                    (17, Meaning::Instance),
                ],
                loads: &[
                    (0x4bcc, Field::Contribution),
                    (0x4bf8, Field::Base),
                    (0x4c28, Field::Geometry),
                    (0x4d2c, Field::InstanceId),
                    (0x4dac, Field::Base),
                    (0x4df8, Field::Primitive),
                    (0x4e64, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[7],
        },
        // Second phase, far structure after site 4, on the lanes it committed nothing, from where
        // the ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x44f4.
        // Entered at 0x5178 (from 0x4560); 0x5170 only by the back edge from 0x5b20; leaves to
        // 0x5b38, which puts EXEC back. Node test at 0x53d0. Mask 0x58 (0x5514); no culling (0x5688);
        // force non-opaque (0x568c). The body runs from 0x579c to the select at 0x59c4 (v62 all ones
        // commits); it starts from the registers site 4's body kept. Committed as site 4, t max v18.
        // The candidate: t v50, hit kind v60, triangle pointer v23, instance pointer v36. The body
        // reads the candidate instance's +52, +60 and +48 and its triangle's +48.
        Site {
            entry: 0x5178,
            exit: 0x5b38,
            test: 0x53d0,
            bottom: None,
            ray: [18, 37, 39, 40, 41, 42, 43],
            view: 0x7c,
            roots: &[0x44f4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (21, Meaning::Hit),
                (31, Meaning::Instance),
                (18, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x579c,
                j: 0x59c4,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (50, Meaning::T),
                    (60, Meaning::HitKind),
                    (23, Meaning::Hit),
                    (36, Meaning::Instance),
                ],
                loads: &[
                    (0x57d4, Field::Contribution),
                    (0x5800, Field::Base),
                    (0x5830, Field::Geometry),
                    (0x5974, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[3],
        },
        // Last, the third view at table +0xc0 (s[0:3], loaded at 0x6f90); the root pointer loaded at
        // 0x7010. Entered at 0x7050 (from 0x7044); 0x7048 only by the back edge from 0x77b8; leaves
        // to 0x77d0, which puts EXEC back. Node test at 0x72b8. Instance mask: any bit of +48's top
        // byte (0x73fc): 0xff. No culling (0x7568); force non-opaque (0x756c). As 3592's site 7: the
        // body, from 0x766c to the select at 0x7680, keeps the nearest front face's t in v19 and
        // commits where the hit kind v49 is not 0xfe, a back face; it XORs the instance's
        // counter-clockwise bit v51 into the kind from the denominator's sign v49 itself.
        // Committed: triangle pointer v29, t max v18, cap flag v48. The candidate: t v45, the kind
        // v49, the bit v51 (0), triangle pointer v20.
        Site {
            entry: 0x7050,
            exit: 0x77d0,
            test: 0x72b8,
            bottom: None,
            ray: [18, 33, 35, 42, 32, 34, 37],
            view: 0x6f90,
            roots: &[0x7010],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(29, Meaning::Hit), (18, Meaning::CommittedTOrEntry), (48, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x766c,
                j: 0x7680,
                decision: 49,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (45, Meaning::T),
                    (49, Meaning::HitKind),
                    (51, Meaning::Zero),
                    (20, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
        // First phase, far structure after site 5, on the lanes it committed nothing, from where the
        // ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x50f8. Entered
        // at 0x84f0 (from 0x516c); 0x84e8 only by the back edge from 0x8e98; leaves to 0x8eb0, which
        // puts EXEC back. Node test at 0x8748. Mask 0x58 (0x888c); no culling (0x8a00); force
        // non-opaque (0x8a04). The body runs from 0x8b14 to the select at 0x8d3c (v59 all ones
        // commits); it starts from the registers site 5's body kept. Committed as site 5, t max v30.
        // The candidate: t v47, hit kind v57, triangle pointer v33, instance pointer v34. The body
        // reads the candidate instance's +52, +60 and +48 and its triangle's +48.
        Site {
            entry: 0x84f0,
            exit: 0x8eb0,
            test: 0x8748,
            bottom: None,
            ray: [30, 35, 36, 37, 38, 39, 40],
            view: 0x7c,
            roots: &[0x50f8],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (21, Meaning::Hit),
                (26, Meaning::Instance),
                (30, Meaning::CommittedTOrEntry),
                (12, Meaning::HitKind),
                (13, Meaning::BaryI),
                (14, Meaning::BaryJ),
                (28, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x8b14,
                j: 0x8d3c,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (47, Meaning::T),
                    (57, Meaning::HitKind),
                    (33, Meaning::Hit),
                    (34, Meaning::Instance),
                ],
                loads: &[
                    (0x8b4c, Field::Contribution),
                    (0x8b78, Field::Base),
                    (0x8ba8, Field::Geometry),
                    (0x8cec, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[4],
        },
    ],
}
