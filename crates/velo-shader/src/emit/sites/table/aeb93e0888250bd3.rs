// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// aeb93e0888250bd3 (wave32, 64-bit node tests): 3592426e3e9142d8 without the far
// structure. A wave is one probe, a lane one ray from the probe's position. A first phase
// traces the near structure (table +0x80, site 0); a second phase, on the lanes the first left
// with no hit and no back face, traces it again from a moved origin (site 1); last, some lanes
// trace the third view at table +0xc0 (site 2). Sites 0 and 1 are 3592's walks: closest-hit
// searches whose opacity bits are the constant 2 (force non-opaque) with no culling and t min
// 0, mask 0x58, each with a candidate body that reads a record of a title buffer at the
// candidate instance's contribution plus its geometry index and decides by its flag bits and
// the face whether to commit, keeping the nearest t of some rejected classes (some with the
// instance's ID, or a word of the record index and primitive index) in registers of its own,
// which the code after X reads. A commit sets the committed registers from the candidate's
// and shortens t max; the walk goes on. After sites 0 and 1 the code reads the committed
// instance's contribution and index and the triangle's geometry and primitive (by the
// pointer's kind) through the committed pointers. Site 2 is 3592's last walk.
Entry {
    hash: 0xaeb9_3e08_8825_0bd3,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Near structure, first phase: view at table +0x80 (s[56:59], loaded at 0x70); the root
        // pointer loaded at 0x8bc from header +48. Entered at 0x9a8 (from 0x964); 0x9a0, which
        // puts EXEC back, only by the back edge from 0x1484; leaves to 0x1488, which puts back
        // the EXEC saved before the walk. Node test at 0xc10. Instance mask: +48 against
        // 0x58000000 (0xd54). The cull multiplier at 0xec8 is 0: no culling. The opacity bits
        // are the constant 2 (0xecc): force non-opaque. A triangle is taken at 0 <= t < t max.
        // The body runs from 0xfdc to the select at 0x1314, which commits where v59 is all
        // ones. Committed: triangle pointer v18 and instance pointer v14, t max v10, hit kind
        // v22, the barycentrics v21 and v20; v43 is all ones when the iteration cap was reached
        // (0xb8c). The candidate: t v41, hit kind v52, triangle pointer v12, instance pointer
        // v26. The body reads the candidate instance's +52, +60 (twice) and +48 (twice), its
        // triangle's +48 and +52 or +56; after X the code reads the committed instance's +52,
        // +60 (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x9a8,
            exit: 0x1488,
            test: 0xc10,
            bottom: None,
            ray: [10, 29, 31, 34, 28, 30, 32],
            view: 0x70,
            roots: &[0x8bc],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (18, Meaning::Hit),
                (14, Meaning::Instance),
                (10, Meaning::CommittedTOrEntry),
                (22, Meaning::HitKind),
                (21, Meaning::BaryI),
                (20, Meaning::BaryJ),
                (43, Meaning::Zero),
            ],
            loads: &[
                (0x1534, Field::Contribution),
                (0x1560, Field::Base),
                (0x1590, Field::Geometry),
                (0x15d8, Field::Base),
                (0x1608, Field::Geometry),
                (0x1650, Field::InstanceIndex),
                (0x1680, Field::Base),
                (0x16c8, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xfdc,
                j: 0x1314,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (41, Meaning::T),
                    (52, Meaning::HitKind),
                    (12, Meaning::Hit),
                    (26, Meaning::Instance),
                ],
                loads: &[
                    (0x1014, Field::Contribution),
                    (0x1040, Field::Base),
                    (0x1070, Field::Geometry),
                    (0x1174, Field::InstanceId),
                    (0x11f8, Field::Base),
                    (0x1240, Field::Primitive),
                    (0x12ac, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Near structure, second phase: the view of site 0 (s[56:59]); the root pointer loaded
        // at 0x1948. Entered at 0x1a00 (from 0x19f0); 0x19f8 only by the back edge from 0x24dc;
        // leaves to 0x24e0, which puts EXEC back. Node test at 0x1c68. Mask 0x58 (0x1dac); no
        // culling (0x1f20); force non-opaque (0x1f24). The body runs from 0x2034 to the select
        // at 0x236c (v66 all ones commits). Committed: triangle pointer v23, instance pointer
        // v14, t max v10, hit kind v22, barycentrics v21 and v20 (entering with the values the
        // first phase left), cap flag v50 (0x1be4). The candidate: t v48, hit kind v59,
        // triangle pointer v25, instance pointer v33. The body's loads are as site 0's; after X
        // the code reads the same fields as after site 0.
        Site {
            entry: 0x1a00,
            exit: 0x24e0,
            test: 0x1c68,
            bottom: None,
            ray: [10, 36, 38, 45, 34, 37, 39],
            view: 0x70,
            roots: &[0x1948],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0x58,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (23, Meaning::Hit),
                (14, Meaning::Instance),
                (10, Meaning::CommittedTOrEntry),
                (22, Meaning::HitKind),
                (21, Meaning::BaryI),
                (20, Meaning::BaryJ),
                (50, Meaning::Zero),
            ],
            loads: &[
                (0x258c, Field::Contribution),
                (0x25b8, Field::Base),
                (0x25e8, Field::Geometry),
                (0x2630, Field::Base),
                (0x2660, Field::Geometry),
                (0x26a8, Field::InstanceIndex),
                (0x26d8, Field::Base),
                (0x2720, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2034,
                j: 0x236c,
                decision: 66,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (48, Meaning::T),
                    (59, Meaning::HitKind),
                    (25, Meaning::Hit),
                    (33, Meaning::Instance),
                ],
                loads: &[
                    (0x206c, Field::Contribution),
                    (0x2098, Field::Base),
                    (0x20c8, Field::Geometry),
                    (0x21cc, Field::InstanceId),
                    (0x224c, Field::Base),
                    (0x2298, Field::Primitive),
                    (0x2304, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Last, the third view at table +0xc0 (s[0:3], loaded at 0x3fb0); the root pointer loaded
        // at 0x4030. Entered at 0x4070 (from 0x4064); 0x4068 only by the back edge from 0x47ec;
        // leaves to 0x47f0, which puts EXEC back. Node test at 0x42d8. Instance mask: any bit of
        // +48's top byte (0x441c): 0xff. No culling (0x4584); force non-opaque (0x4588). The
        // non-opaque path is code inside one block: it keeps the nearest front face's t in v22
        // (10000 before the walk) and commits a back face. The body runs from 0x468c to the
        // select at 0x46a0, which takes the candidate's triangle pointer where the hit kind v46
        // is not 0xfe. Before the body the walk has the kind from the denominator's sign in v46
        // and the instance's counter-clockwise bit in v48, which the body XORs together.
        // Committed: triangle pointer v26, t max v21 (10000), cap flag v45 (0x4254). The
        // candidate: t v42, the kind v46, the bit v48 (0: the query's front face holds the
        // instance's winding), triangle pointer v25. Nothing reads structure memory outside the
        // walk but the root.
        Site {
            entry: 0x4070,
            exit: 0x47f0,
            test: 0x42d8,
            bottom: None,
            ray: [21, 30, 32, 39, 29, 31, 34],
            view: 0x3fb0,
            roots: &[0x4030],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(26, Meaning::Hit), (21, Meaning::CommittedTOrEntry), (45, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x468c,
                j: 0x46a0,
                decision: 46,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (42, Meaning::T),
                    (46, Meaning::HitKind),
                    (48, Meaning::Zero),
                    (25, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
