// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// ffd9788ba9fec033 (wave32, 32-bit node tests: the top level
// walked by the whole wave together, the bottom level per lane), the sun shadows. Three
// sections (structure views loaded at 0x1b64/0x1b6c, 0x151e8/0x151f0, 0x28778/0x28780), each
// of four triples of one walk: a near walk of the view at table +0x60; on the lanes it
// committed on whose hit is not a front face nearer than 0.4 with record bit 13 set, a
// continuation of the same view from just past the hit; and on the lanes still without a
// hit, a far walk of the view at table +0x20 whose cull and opacity cull come per lane
// from a register. Each walk runs a candidate body for a non-opaque candidate (the alpha
// test: a texel of the material's mask at the hit against a record's threshold) and ends
// at the first commit, opaque or by the body. After the near walk the code reads the
// committed instance's contribution and the triangle's geometry; after the far walk the
// same and the primitive, through registers the three walks of a triple all write (each
// under its own lanes), so those loads take the pointers of whichever walk committed.
// Each walk counts its passes from 0 and leaves at the cap 0xffff; the code after X takes
// a count past 0xfffe as shadowed.
// The body's material index goes through v_readfirstlane and scalar loads (uniform on the
// console, where the wave's lanes in the bottom level are at one instance, its node pointer
// and node offset in scalars: `Body::scalars`), so each body runs once per candidate
// instance (`Range::waterfall`). The three walks of a triple form a group (`Site::group`).
// The far walks' constant flags are 0x204 (ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES), the
// constant part of their per-lane flags register, which adds a cull (0x10 or 0x20) and
// CULL_NON_OPAQUE (0x80) per lane in D3D's encoding, as the 8RPP entry reads it. The far
// loads at the join make their addresses from the far view's base even on lanes whose
// pointers the near walks left; the query's fields, which replace them, make that moot.
Entry {
    hash: 0xffd9_788b_a9fe_c033,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x60 (loaded at 0x1b6c); the root pointer loaded at
        // 0x1f00 from header +48. Entered at 0x1fc8, the loop head; leaves to 0x2ea8. Top-level
        // node test at 0x2020, bottom-level at 0x2760: t max v45, origin v35 v36 v38, direction
        // v32 v33 v30. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v46 <= t (0x29c8) and t < t max. The body runs from 0x2a48 to the compare at
        // 0x2c8c (v69 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v49 (the instance pointer is s47, a scalar). v41 counts passes from 0 (cap compare at
        // 0x2dcc). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1fc8,
            exit: 0x2ea8,
            test: 0x2020,
            bottom: Some(0x2760),
            ray: [45, 35, 36, 38, 32, 33, 30],
            view: 0x1b6c,
            roots: &[0x1f00],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x29c8 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x2f04, Field::Contribution),
                (0x2f28, Field::Base),
                (0x2f5c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2a48,
                j: 0x2c8c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x2a78, Field::Contribution),
                    (0x2ab4, Field::Base),
                    (0x2ae4, Field::Geometry),
                    (0x2ba8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x1b6c, as site 0);
        // the root pointer loaded at 0x3010. Entered at 0x3098, the loop head; leaves to
        // 0x3f60. Top-level node test at 0x30f0, bottom-level at 0x3830: t max v49, origin v47
        // v45 v27, direction v32 v33 v30. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x3a98) and t < t max. The body runs from
        // 0x3b18 to the compare at 0x3d4c (v73 all ones commits); it reads the candidate's t
        // v70 and triangle pointer v54 (the instance pointer is s94, a scalar). v41 counts
        // passes from 0 (cap compare at 0x3e8c).
        Site {
            entry: 0x3098,
            exit: 0x3f60,
            test: 0x30f0,
            bottom: Some(0x3830),
            ray: [49, 47, 45, 27, 32, 33, 30],
            view: 0x1b6c,
            roots: &[0x3010],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x3a98 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3b18,
                j: 0x3d4c,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x3b3c, Field::Contribution),
                    (0x3b74, Field::Base),
                    (0x3ba4, Field::Geometry),
                    (0x3c68, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x1b64); the root pointer loaded at 0x3fd4. Entered at 0x4050, the loop head;
        // leaves to 0x4f90. Top-level node test at 0x40a8, bottom-level at 0x4800: t max v45,
        // origin v35 v36 v38, direction v32 v33 v30. Mask: +48 against 0xa0000000. Flags per
        // lane: v46 = 0x204 | v34 (0x3fb4), the walk's cull from its bits 4-5 and the opacity
        // cull from v34's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v40 <= t (0x4acc) and t < t max. The body runs from 0x4b38 to the compare
        // at 0x4d7c (v71 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v53 (the instance pointer is s55, a scalar). v41 counts passes from 0 (cap compare at
        // 0x4ebc). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x4050,
            exit: 0x4f90,
            test: 0x40a8,
            bottom: Some(0x4800),
            ray: [45, 35, 36, 38, 32, 33, 30],
            view: 0x1b64,
            roots: &[0x3fd4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x4acc },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x5020, Field::Contribution),
                (0x5050, Field::Base),
                (0x5080, Field::Geometry),
                (0x50b4, Field::Base),
                (0x50fc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4b38,
                j: 0x4d7c,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x4b68, Field::Contribution),
                    (0x4ba4, Field::Base),
                    (0x4bd4, Field::Geometry),
                    (0x4c98, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x60 (loaded at 0x1b6c); the root pointer loaded at
        // 0x5d3c from header +48. Entered at 0x5e00, the loop head; leaves to 0x6cf8. Top-level
        // node test at 0x5e58, bottom-level at 0x65ac: t max v45, origin v35 v36 v38, direction
        // v32 v33 v30. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v46 <= t (0x6810) and t < t max. The body runs from 0x6890 to the compare at
        // 0x6ad4 (v69 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v49 (the instance pointer is s46, a scalar). v41 counts passes from 0 (cap compare at
        // 0x6c14). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x5e00,
            exit: 0x6cf8,
            test: 0x5e58,
            bottom: Some(0x65ac),
            ray: [45, 35, 36, 38, 32, 33, 30],
            view: 0x1b6c,
            roots: &[0x5d3c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x6810 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x6d54, Field::Contribution),
                (0x6d78, Field::Base),
                (0x6dac, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x6890,
                j: 0x6ad4,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x68c0, Field::Contribution),
                    (0x68fc, Field::Base),
                    (0x692c, Field::Geometry),
                    (0x69f0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x1b6c, as site 3);
        // the root pointer loaded at 0x6e60. Entered at 0x6ee8, the loop head; leaves to
        // 0x7db0. Top-level node test at 0x6f40, bottom-level at 0x7684: t max v49, origin v47
        // v45 v27, direction v32 v33 v30. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x78e8) and t < t max. The body runs from
        // 0x7968 to the compare at 0x7b9c (v73 all ones commits); it reads the candidate's t
        // v70 and triangle pointer v54 (the instance pointer is s94, a scalar). v41 counts
        // passes from 0 (cap compare at 0x7cdc).
        Site {
            entry: 0x6ee8,
            exit: 0x7db0,
            test: 0x6f40,
            bottom: Some(0x7684),
            ray: [49, 47, 45, 27, 32, 33, 30],
            view: 0x1b6c,
            roots: &[0x6e60],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x78e8 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x7968,
                j: 0x7b9c,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x798c, Field::Contribution),
                    (0x79c4, Field::Base),
                    (0x79f4, Field::Geometry),
                    (0x7ab8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x1b64); the root pointer loaded at 0x7e24. Entered at 0x7ea0, the loop head;
        // leaves to 0x8df0. Top-level node test at 0x7ef8, bottom-level at 0x8664: t max v45,
        // origin v35 v36 v38, direction v32 v33 v30. Mask: +48 against 0xa0000000. Flags per
        // lane: v46 = 0x204 | v34 (0x7e04), the walk's cull from its bits 4-5 and the opacity
        // cull from v34's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v40 <= t (0x892c) and t < t max. The body runs from 0x8998 to the compare
        // at 0x8bdc (v71 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v53 (the instance pointer is s47, a scalar). v41 counts passes from 0 (cap compare at
        // 0x8d1c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x7ea0,
            exit: 0x8df0,
            test: 0x7ef8,
            bottom: Some(0x8664),
            ray: [45, 35, 36, 38, 32, 33, 30],
            view: 0x1b64,
            roots: &[0x7e24],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x892c },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x8e80, Field::Contribution),
                (0x8eb0, Field::Base),
                (0x8ee0, Field::Geometry),
                (0x8f14, Field::Base),
                (0x8f5c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x8998,
                j: 0x8bdc,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x89c8, Field::Contribution),
                    (0x8a04, Field::Base),
                    (0x8a34, Field::Geometry),
                    (0x8af8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Triple 2, near: view at table +0x60 (loaded at 0x1b6c); the root pointer loaded at
        // 0xb11c from header +48. Entered at 0xb1e0, the loop head; leaves to 0xc0b8. Top-level
        // node test at 0xb238, bottom-level at 0xb97c: t max v52, origin v43 v44 v45, direction
        // v37 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v53 <= t (0xbbe0) and t < t max. The body runs from 0xbc64 to the compare at
        // 0xbea4 (v75 all ones commits); it reads the candidate's t v72 and triangle pointer
        // v56 (the instance pointer is s61, a scalar). v46 counts passes from 0 (cap compare at
        // 0xbfe4). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xb1e0,
            exit: 0xc0b8,
            test: 0xb238,
            bottom: Some(0xb97c),
            ray: [52, 43, 44, 45, 37, 40, 41],
            view: 0x1b6c,
            roots: &[0xb11c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0xbbe0 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0xc114, Field::Contribution),
                (0xc138, Field::Base),
                (0xc16c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xbc64,
                j: 0xbea4,
                decision: 75,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0xbc98, Field::Contribution),
                    (0xbccc, Field::Base),
                    (0xbcfc, Field::Geometry),
                    (0xbdc0, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (28, Meaning::Offset), (29, Meaning::Offset), (61, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Triple 2, continuation (the lanes site 6 committed on, from just past its hit; v49
        // and v50 are set to 0 before E): view at table +0x60 (loaded at 0x1b6c, as site 6);
        // the root pointer loaded at 0xc220. Entered at 0xc2a8, the loop head; leaves to
        // 0xd140. Top-level node test at 0xc300, bottom-level at 0xca44: t max v55, origin v52
        // v29 v28, direction v37 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v53 <= t (0xcca8) and t < t max. The body runs from
        // 0xcd08 to the compare at 0xcf3c (v77 all ones commits); it reads the candidate's t
        // v75 and triangle pointer v60 (the instance pointer is s64, a scalar). v46 counts
        // passes from 0 (cap compare at 0xd06c).
        Site {
            entry: 0xc2a8,
            exit: 0xd140,
            test: 0xc300,
            bottom: Some(0xca44),
            ray: [55, 52, 29, 28, 37, 40, 41],
            view: 0x1b6c,
            roots: &[0xc220],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0xcca8 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (55, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xcd08,
                j: 0xcf3c,
                decision: 77,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(75, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0xcd2c, Field::Contribution),
                    (0xcd64, Field::Base),
                    (0xcd94, Field::Geometry),
                    (0xce58, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (64, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Triple 2, far (lanes the near sites left with v49 == 0): view at table +0x20 (loaded
        // at 0x1b64); the root pointer loaded at 0xd1bc. Entered at 0xd230, the loop head;
        // leaves to 0xe138. Top-level node test at 0xd288, bottom-level at 0xd9e4: t max v52,
        // origin v43 v44 v45, direction v37 v40 v41. Mask: +48 against 0xa0000000. Flags per
        // lane: v28 = 0x204 | v42 (0xd1a0), the walk's cull from its bits 4-5 and the opacity
        // cull from v42's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v48 <= t (0xdcac) and t < t max. The body runs from 0xdcf0 to the compare
        // at 0xdf34 (v76 all ones commits); it reads the candidate's t v72 and triangle pointer
        // v59 (the instance pointer is s62, a scalar). v46 counts passes from 0 (cap compare at
        // 0xe064). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xd230,
            exit: 0xe138,
            test: 0xd288,
            bottom: Some(0xd9e4),
            ray: [52, 43, 44, 45, 37, 40, 41],
            view: 0x1b64,
            roots: &[0xd1bc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0xdcac },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0xe1cc, Field::Contribution),
                (0xe1f8, Field::Base),
                (0xe228, Field::Geometry),
                (0xe258, Field::Base),
                (0xe2a4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xdcf0,
                j: 0xdf34,
                decision: 76,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (59, Meaning::Hit)],
                loads: &[
                    (0xdd24, Field::Contribution),
                    (0xdd5c, Field::Base),
                    (0xdd8c, Field::Geometry),
                    (0xde50, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Triple 3, near: view at table +0x60 (loaded at 0x1b6c); the root pointer loaded at
        // 0xee60 from header +48. Entered at 0xef20, the loop head; leaves to 0xfe00. Top-level
        // node test at 0xef78, bottom-level at 0xf6c0: t max v52, origin v43 v44 v45, direction
        // v37 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v53 <= t (0xf928) and t < t max. The body runs from 0xf9ac to the compare at
        // 0xfbec (v75 all ones commits); it reads the candidate's t v72 and triangle pointer
        // v56 (the instance pointer is s47, a scalar). v46 counts passes from 0 (cap compare at
        // 0xfd2c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xef20,
            exit: 0xfe00,
            test: 0xef78,
            bottom: Some(0xf6c0),
            ray: [52, 43, 44, 45, 37, 40, 41],
            view: 0x1b6c,
            roots: &[0xee60],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0xf928 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0xfe5c, Field::Contribution),
                (0xfe80, Field::Base),
                (0xfeb4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xf9ac,
                j: 0xfbec,
                decision: 75,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0xf9e0, Field::Contribution),
                    (0xfa14, Field::Base),
                    (0xfa44, Field::Geometry),
                    (0xfb08, Field::InstanceId),
                ],
                scalars: &[(14, Meaning::Offset), (22, Meaning::Offset), (23, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Triple 3, continuation (the lanes site 9 committed on, from just past its hit; v49
        // and v50 are set to 0 before E): view at table +0x60 (loaded at 0x1b6c, as site 9);
        // the root pointer loaded at 0xff68. Entered at 0xfff0, the loop head; leaves to
        // 0x10e80. Top-level node test at 0x10048, bottom-level at 0x10780: t max v55, origin
        // v52 v29 v28, direction v37 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v53 <= t (0x109e8) and t < t max. The body runs
        // from 0x10a48 to the compare at 0x10c7c (v77 all ones commits); it reads the
        // candidate's t v75 and triangle pointer v60 (the instance pointer is s60, a scalar).
        // v46 counts passes from 0 (cap compare at 0x10dac).
        Site {
            entry: 0xfff0,
            exit: 0x10e80,
            test: 0x10048,
            bottom: Some(0x10780),
            ray: [55, 52, 29, 28, 37, 40, 41],
            view: 0x1b6c,
            roots: &[0xff68],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0x109e8 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (55, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x10a48,
                j: 0x10c7c,
                decision: 77,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(75, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0x10a6c, Field::Contribution),
                    (0x10aa4, Field::Base),
                    (0x10ad4, Field::Geometry),
                    (0x10b98, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Triple 3, far (lanes the near sites left with v49 == 0): view at table +0x20 (loaded
        // at 0x1b64); the root pointer loaded at 0x10ef8. Entered at 0x10f68, the loop head;
        // leaves to 0x11e70. Top-level node test at 0x10fc0, bottom-level at 0x11710: t max
        // v52, origin v43 v44 v45, direction v37 v40 v41. Mask: +48 against 0xa0000000. Flags
        // per lane: v28 = 0x204 | v42 (0x10edc), the walk's cull from its bits 4-5 and the
        // opacity cull from v42's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v48 <= t (0x119dc) and t < t max. The body runs from 0x11a20 to
        // the compare at 0x11c64 (v76 all ones commits); it reads the candidate's t v72 and
        // triangle pointer v59 (the instance pointer is s56, a scalar). v46 counts passes from
        // 0 (cap compare at 0x11d94). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x10f68,
            exit: 0x11e70,
            test: 0x10fc0,
            bottom: Some(0x11710),
            ray: [52, 43, 44, 45, 37, 40, 41],
            view: 0x1b64,
            roots: &[0x10ef8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x119dc },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0x11f04, Field::Contribution),
                (0x11f30, Field::Base),
                (0x11f60, Field::Geometry),
                (0x11f90, Field::Base),
                (0x11fdc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x11a20,
                j: 0x11c64,
                decision: 76,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (59, Meaning::Hit)],
                loads: &[
                    (0x11a54, Field::Contribution),
                    (0x11a8c, Field::Base),
                    (0x11abc, Field::Geometry),
                    (0x11b80, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
        // Triple 4, near: view at table +0x60 (loaded at 0x151f0); the root pointer loaded at
        // 0x15584 from header +48. Entered at 0x15648, the loop head; leaves to 0x16528.
        // Top-level node test at 0x156a0, bottom-level at 0x15de0: t max v45, origin v35 v37
        // v38, direction v30 v32 v33. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x16048) and t < t max. The body runs from
        // 0x160c8 to the compare at 0x1630c (v69 all ones commits); it reads the candidate's t
        // v66 and triangle pointer v49 (the instance pointer is s47, a scalar). v41 counts
        // passes from 0 (cap compare at 0x1644c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x15648,
            exit: 0x16528,
            test: 0x156a0,
            bottom: Some(0x15de0),
            ray: [45, 35, 37, 38, 30, 32, 33],
            view: 0x151f0,
            roots: &[0x15584],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x16048 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x16584, Field::Contribution),
                (0x165a8, Field::Base),
                (0x165dc, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x160c8,
                j: 0x1630c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x160f8, Field::Contribution),
                    (0x16134, Field::Base),
                    (0x16164, Field::Geometry),
                    (0x16228, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[13, 14],
        },
        // Triple 4, continuation (the lanes site 12 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x151f0, as site 12);
        // the root pointer loaded at 0x16690. Entered at 0x16718, the loop head; leaves to
        // 0x175e0. Top-level node test at 0x16770, bottom-level at 0x16eb0: t max v48, origin
        // v47 v45 v27, direction v30 v32 v33. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v46 <= t (0x17118) and t < t max. The body runs
        // from 0x17198 to the compare at 0x173cc (v73 all ones commits); it reads the
        // candidate's t v70 and triangle pointer v54 (the instance pointer is s94, a scalar).
        // v41 counts passes from 0 (cap compare at 0x1750c).
        Site {
            entry: 0x16718,
            exit: 0x175e0,
            test: 0x16770,
            bottom: Some(0x16eb0),
            ray: [48, 47, 45, 27, 30, 32, 33],
            view: 0x151f0,
            roots: &[0x16690],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x17118 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (48, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x17198,
                j: 0x173cc,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x171bc, Field::Contribution),
                    (0x171f4, Field::Base),
                    (0x17224, Field::Geometry),
                    (0x172e8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[12, 14],
        },
        // Triple 4, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x151e8); the root pointer loaded at 0x17654. Entered at 0x176d0, the loop head;
        // leaves to 0x18610. Top-level node test at 0x17728, bottom-level at 0x17e80: t max
        // v45, origin v35 v37 v38, direction v30 v32 v33. Mask: +48 against 0xa0000000. Flags
        // per lane: v46 = 0x204 | v34 (0x17634), the walk's cull from its bits 4-5 and the
        // opacity cull from v34's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v40 <= t (0x1814c) and t < t max. The body runs from 0x181b8 to
        // the compare at 0x183fc (v71 all ones commits); it reads the candidate's t v66 and
        // triangle pointer v53 (the instance pointer is s53, a scalar). v41 counts passes from
        // 0 (cap compare at 0x1853c). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x176d0,
            exit: 0x18610,
            test: 0x17728,
            bottom: Some(0x17e80),
            ray: [45, 35, 37, 38, 30, 32, 33],
            view: 0x151e8,
            roots: &[0x17654],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x1814c },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x186a0, Field::Contribution),
                (0x186d0, Field::Base),
                (0x18700, Field::Geometry),
                (0x18734, Field::Base),
                (0x1877c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x181b8,
                j: 0x183fc,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x181e8, Field::Contribution),
                    (0x18224, Field::Base),
                    (0x18254, Field::Geometry),
                    (0x18318, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (53, Meaning::Instance)],
            }),
            group: &[12, 13],
        },
        // Triple 5, near: view at table +0x60 (loaded at 0x151f0); the root pointer loaded at
        // 0x193bc from header +48. Entered at 0x19480, the loop head; leaves to 0x1a360.
        // Top-level node test at 0x194d8, bottom-level at 0x19c1c: t max v45, origin v35 v37
        // v38, direction v30 v32 v33. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x19e80) and t < t max. The body runs from
        // 0x19f00 to the compare at 0x1a144 (v69 all ones commits); it reads the candidate's t
        // v66 and triangle pointer v49 (the instance pointer is s46, a scalar). v41 counts
        // passes from 0 (cap compare at 0x1a284). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x19480,
            exit: 0x1a360,
            test: 0x194d8,
            bottom: Some(0x19c1c),
            ray: [45, 35, 37, 38, 30, 32, 33],
            view: 0x151f0,
            roots: &[0x193bc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x19e80 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x1a3bc, Field::Contribution),
                (0x1a3e0, Field::Base),
                (0x1a414, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x19f00,
                j: 0x1a144,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x19f30, Field::Contribution),
                    (0x19f6c, Field::Base),
                    (0x19f9c, Field::Geometry),
                    (0x1a060, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[16, 17],
        },
        // Triple 5, continuation (the lanes site 15 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x151f0, as site 15);
        // the root pointer loaded at 0x1a4c8. Entered at 0x1a550, the loop head; leaves to
        // 0x1b418. Top-level node test at 0x1a5a8, bottom-level at 0x1acec: t max v47, origin
        // v48 v45 v27, direction v30 v32 v33. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v46 <= t (0x1af50) and t < t max. The body runs
        // from 0x1afd0 to the compare at 0x1b204 (v73 all ones commits); it reads the
        // candidate's t v70 and triangle pointer v54 (the instance pointer is s94, a scalar).
        // v41 counts passes from 0 (cap compare at 0x1b344).
        Site {
            entry: 0x1a550,
            exit: 0x1b418,
            test: 0x1a5a8,
            bottom: Some(0x1acec),
            ray: [47, 48, 45, 27, 30, 32, 33],
            view: 0x151f0,
            roots: &[0x1a4c8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x1af50 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (47, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x1afd0,
                j: 0x1b204,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(70, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x1aff4, Field::Contribution),
                    (0x1b02c, Field::Base),
                    (0x1b05c, Field::Geometry),
                    (0x1b120, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[15, 17],
        },
        // Triple 5, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x151e8); the root pointer loaded at 0x1b48c. Entered at 0x1b508, the loop head;
        // leaves to 0x1c448. Top-level node test at 0x1b560, bottom-level at 0x1bcbc: t max
        // v45, origin v35 v37 v38, direction v30 v32 v33. Mask: +48 against 0xa0000000. Flags
        // per lane: v46 = 0x204 | v34 (0x1b46c), the walk's cull from its bits 4-5 and the
        // opacity cull from v34's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v40 <= t (0x1bf84) and t < t max. The body runs from 0x1bff0 to
        // the compare at 0x1c234 (v71 all ones commits); it reads the candidate's t v66 and
        // triangle pointer v53 (the instance pointer is s47, a scalar). v41 counts passes from
        // 0 (cap compare at 0x1c374). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1b508,
            exit: 0x1c448,
            test: 0x1b560,
            bottom: Some(0x1bcbc),
            ray: [45, 35, 37, 38, 30, 32, 33],
            view: 0x151e8,
            roots: &[0x1b48c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x1bf84 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x1c4d8, Field::Contribution),
                (0x1c508, Field::Base),
                (0x1c538, Field::Geometry),
                (0x1c56c, Field::Base),
                (0x1c5b4, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1bff0,
                j: 0x1c234,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x1c020, Field::Contribution),
                    (0x1c05c, Field::Base),
                    (0x1c08c, Field::Geometry),
                    (0x1c150, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[15, 16],
        },
        // Triple 6, near: view at table +0x60 (loaded at 0x151f0); the root pointer loaded at
        // 0x1e770 from header +48. Entered at 0x1e830, the loop head; leaves to 0x1f708.
        // Top-level node test at 0x1e888, bottom-level at 0x1efcc: t max v52, origin v43 v44
        // v45, direction v36 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v53 <= t (0x1f230) and t < t max. The body runs from
        // 0x1f2b4 to the compare at 0x1f4f4 (v75 all ones commits); it reads the candidate's t
        // v72 and triangle pointer v56 (the instance pointer is s60, a scalar). v46 counts
        // passes from 0 (cap compare at 0x1f634). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x1e830,
            exit: 0x1f708,
            test: 0x1e888,
            bottom: Some(0x1efcc),
            ray: [52, 43, 44, 45, 36, 40, 41],
            view: 0x151f0,
            roots: &[0x1e770],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0x1f230 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0x1f764, Field::Contribution),
                (0x1f788, Field::Base),
                (0x1f7bc, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x1f2b4,
                j: 0x1f4f4,
                decision: 75,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x1f2e8, Field::Contribution),
                    (0x1f31c, Field::Base),
                    (0x1f34c, Field::Geometry),
                    (0x1f410, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (28, Meaning::Offset), (29, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[19, 20],
        },
        // Triple 6, continuation (the lanes site 18 committed on, from just past its hit; v49
        // and v50 are set to 0 before E): view at table +0x60 (loaded at 0x151f0, as site 18);
        // the root pointer loaded at 0x1f868. Entered at 0x1f8f8, the loop head; leaves to
        // 0x20790. Top-level node test at 0x1f950, bottom-level at 0x20094: t max v28, origin
        // v54 v52 v29, direction v36 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v53 <= t (0x202f8) and t < t max. The body runs
        // from 0x20358 to the compare at 0x2058c (v77 all ones commits); it reads the
        // candidate's t v75 and triangle pointer v60 (the instance pointer is s63, a scalar).
        // v46 counts passes from 0 (cap compare at 0x206bc).
        Site {
            entry: 0x1f8f8,
            exit: 0x20790,
            test: 0x1f950,
            bottom: Some(0x20094),
            ray: [28, 54, 52, 29, 36, 40, 41],
            view: 0x151f0,
            roots: &[0x1f868],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0x202f8 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (28, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x20358,
                j: 0x2058c,
                decision: 77,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(75, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0x2037c, Field::Contribution),
                    (0x203b4, Field::Base),
                    (0x203e4, Field::Geometry),
                    (0x204a8, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[18, 20],
        },
        // Triple 6, far (lanes the near sites left with v49 == 0): view at table +0x20 (loaded
        // at 0x151e8); the root pointer loaded at 0x2080c. Entered at 0x20880, the loop head;
        // leaves to 0x21780. Top-level node test at 0x208d8, bottom-level at 0x2102c: t max
        // v52, origin v43 v44 v45, direction v36 v40 v41. Mask: +48 against 0xa0000000. Flags
        // per lane: v28 = 0x204 | v42 (0x207f0), the walk's cull from its bits 4-5 and the
        // opacity cull from v42's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v48 <= t (0x212f4) and t < t max. The body runs from 0x21338 to
        // the compare at 0x2157c (v76 all ones commits); it reads the candidate's t v72 and
        // triangle pointer v59 (the instance pointer is s61, a scalar). v46 counts passes from
        // 0 (cap compare at 0x216ac). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x20880,
            exit: 0x21780,
            test: 0x208d8,
            bottom: Some(0x2102c),
            ray: [52, 43, 44, 45, 36, 40, 41],
            view: 0x151e8,
            roots: &[0x2080c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x212f4 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0x21814, Field::Contribution),
                (0x21840, Field::Base),
                (0x21870, Field::Geometry),
                (0x218a0, Field::Base),
                (0x218ec, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x21338,
                j: 0x2157c,
                decision: 76,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (59, Meaning::Hit)],
                loads: &[
                    (0x2136c, Field::Contribution),
                    (0x213a4, Field::Base),
                    (0x213d4, Field::Geometry),
                    (0x21498, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (61, Meaning::Instance)],
            }),
            group: &[18, 19],
        },
        // Triple 7, near: view at table +0x60 (loaded at 0x151f0); the root pointer loaded at
        // 0x22498 from header +48. Entered at 0x22558, the loop head; leaves to 0x23430.
        // Top-level node test at 0x225b0, bottom-level at 0x22cf0: t max v52, origin v43 v44
        // v45, direction v36 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v53 <= t (0x22f58) and t < t max. The body runs from
        // 0x22fdc to the compare at 0x2321c (v75 all ones commits); it reads the candidate's t
        // v72 and triangle pointer v56 (the instance pointer is s47, a scalar). v46 counts
        // passes from 0 (cap compare at 0x2335c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x22558,
            exit: 0x23430,
            test: 0x225b0,
            bottom: Some(0x22cf0),
            ray: [52, 43, 44, 45, 36, 40, 41],
            view: 0x151f0,
            roots: &[0x22498],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0x22f58 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (28, Meaning::HitKind),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0x2348c, Field::Contribution),
                (0x234b0, Field::Base),
                (0x234e4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x22fdc,
                j: 0x2321c,
                decision: 75,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[
                    (0x23010, Field::Contribution),
                    (0x23044, Field::Base),
                    (0x23074, Field::Geometry),
                    (0x23138, Field::InstanceId),
                ],
                scalars: &[(14, Meaning::Offset), (22, Meaning::Offset), (23, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[22, 23],
        },
        // Triple 7, continuation (the lanes site 21 committed on, from just past its hit; v49
        // and v50 are set to 0 before E): view at table +0x60 (loaded at 0x151f0, as site 21);
        // the root pointer loaded at 0x23598. Entered at 0x23620, the loop head; leaves to
        // 0x244b0. Top-level node test at 0x23678, bottom-level at 0x23db0: t max v55, origin
        // v52 v29 v28, direction v36 v40 v41. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v53 <= t (0x24018) and t < t max. The body runs
        // from 0x24078 to the compare at 0x242ac (v77 all ones commits); it reads the
        // candidate's t v75 and triangle pointer v60 (the instance pointer is s62, a scalar).
        // v46 counts passes from 0 (cap compare at 0x243dc).
        Site {
            entry: 0x23620,
            exit: 0x244b0,
            test: 0x23678,
            bottom: Some(0x23db0),
            ray: [55, 52, 29, 28, 36, 40, 41],
            view: 0x151f0,
            roots: &[0x23598],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 53, test: 0x24018 },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (55, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x24078,
                j: 0x242ac,
                decision: 77,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(75, Meaning::T), (60, Meaning::Hit)],
                loads: &[
                    (0x2409c, Field::Contribution),
                    (0x240d4, Field::Base),
                    (0x24104, Field::Geometry),
                    (0x241c8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[21, 23],
        },
        // Triple 7, far (lanes the near sites left with v49 == 0): view at table +0x20 (loaded
        // at 0x151e8); the root pointer loaded at 0x24528. Entered at 0x24598, the loop head;
        // leaves to 0x25498. Top-level node test at 0x245f0, bottom-level at 0x24d40: t max
        // v52, origin v43 v44 v45, direction v36 v40 v41. Mask: +48 against 0xa0000000. Flags
        // per lane: v28 = 0x204 | v42 (0x2450c), the walk's cull from its bits 4-5 and the
        // opacity cull from v42's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v48 <= t (0x2500c) and t < t max. The body runs from 0x25050 to
        // the compare at 0x25294 (v76 all ones commits); it reads the candidate's t v72 and
        // triangle pointer v59 (the instance pointer is s55, a scalar). v46 counts passes from
        // 0 (cap compare at 0x253c4). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x24598,
            exit: 0x25498,
            test: 0x245f0,
            bottom: Some(0x24d40),
            ray: [52, 43, 44, 45, 36, 40, 41],
            view: 0x151e8,
            roots: &[0x24528],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(28),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 48, test: 0x2500c },
            outputs: &[
                (49, Meaning::Hit),
                (50, Meaning::Instance),
                (52, Meaning::CommittedTOrEntry),
                (26, Meaning::BaryI),
                (25, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0x2552c, Field::Contribution),
                (0x25558, Field::Base),
                (0x25588, Field::Geometry),
                (0x255b8, Field::Base),
                (0x25604, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x25050,
                j: 0x25294,
                decision: 76,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (59, Meaning::Hit)],
                loads: &[
                    (0x25084, Field::Contribution),
                    (0x250bc, Field::Base),
                    (0x250ec, Field::Geometry),
                    (0x251b0, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[21, 22],
        },
        // Triple 8, near: view at table +0x60 (loaded at 0x28780); the root pointer loaded at
        // 0x28b14 from header +48. Entered at 0x28bd8, the loop head; leaves to 0x29ab8.
        // Top-level node test at 0x28c30, bottom-level at 0x29370: t max v34, origin v24 v26
        // v27, direction v19 v21 v22. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x295d8) and t < t max. The body runs from
        // 0x29658 to the compare at 0x2989c (v58 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v38 (the instance pointer is s47, a scalar). v30 counts
        // passes from 0 (cap compare at 0x299dc). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x28bd8,
            exit: 0x29ab8,
            test: 0x28c30,
            bottom: Some(0x29370),
            ray: [34, 24, 26, 27, 19, 21, 22],
            view: 0x28780,
            roots: &[0x28b14],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x295d8 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x29b14, Field::Contribution),
                (0x29b38, Field::Base),
                (0x29b6c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x29658,
                j: 0x2989c,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x29688, Field::Contribution),
                    (0x296c4, Field::Base),
                    (0x296f4, Field::Geometry),
                    (0x297b8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[25, 26],
        },
        // Triple 8, continuation (the lanes site 24 committed on, from just past its hit; v31
        // and v32 are set to 0 before E): view at table +0x60 (loaded at 0x28780, as site 24);
        // the root pointer loaded at 0x29c20. Entered at 0x29ca8, the loop head; leaves to
        // 0x2ab70. Top-level node test at 0x29d00, bottom-level at 0x2a440: t max v38, origin
        // v36 v34 v16, direction v19 v21 v22. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v35 <= t (0x2a6a8) and t < t max. The body runs
        // from 0x2a728 to the compare at 0x2a95c (v62 all ones commits); it reads the
        // candidate's t v59 and triangle pointer v43 (the instance pointer is s56, a scalar).
        // v30 counts passes from 0 (cap compare at 0x2aa9c).
        Site {
            entry: 0x29ca8,
            exit: 0x2ab70,
            test: 0x29d00,
            bottom: Some(0x2a440),
            ray: [38, 36, 34, 16, 19, 21, 22],
            view: 0x28780,
            roots: &[0x29c20],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x2a6a8 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2a728,
                j: 0x2a95c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (43, Meaning::Hit)],
                loads: &[
                    (0x2a74c, Field::Contribution),
                    (0x2a784, Field::Base),
                    (0x2a7b4, Field::Geometry),
                    (0x2a878, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[24, 26],
        },
        // Triple 8, far (lanes the near sites left with v31 == 0): view at table +0x20 (loaded
        // at 0x28778); the root pointer loaded at 0x2abe4. Entered at 0x2ac60, the loop head;
        // leaves to 0x2bba0. Top-level node test at 0x2acb8, bottom-level at 0x2b410: t max
        // v34, origin v24 v26 v27, direction v19 v21 v22. Mask: +48 against 0xa0000000. Flags
        // per lane: v35 = 0x204 | v23 (0x2abc4), the walk's cull from its bits 4-5 and the
        // opacity cull from v23's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v29 <= t (0x2b6dc) and t < t max. The body runs from 0x2b748 to
        // the compare at 0x2b98c (v60 all ones commits); it reads the candidate's t v55 and
        // triangle pointer v42 (the instance pointer is s50, a scalar). v30 counts passes from
        // 0 (cap compare at 0x2bacc). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x2ac60,
            exit: 0x2bba0,
            test: 0x2acb8,
            bottom: Some(0x2b410),
            ray: [34, 24, 26, 27, 19, 21, 22],
            view: 0x28778,
            roots: &[0x2abe4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(35),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x2b6dc },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x2bc30, Field::Contribution),
                (0x2bc60, Field::Base),
                (0x2bc90, Field::Geometry),
                (0x2bcc4, Field::Base),
                (0x2bd0c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2b748,
                j: 0x2b98c,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0x2b778, Field::Contribution),
                    (0x2b7b4, Field::Base),
                    (0x2b7e4, Field::Geometry),
                    (0x2b8a8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[24, 25],
        },
        // Triple 9, near: view at table +0x60 (loaded at 0x28780); the root pointer loaded at
        // 0x2c93c from header +48. Entered at 0x2ca00, the loop head; leaves to 0x2d8e0.
        // Top-level node test at 0x2ca58, bottom-level at 0x2d19c: t max v34, origin v24 v26
        // v27, direction v19 v21 v22. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x2d400) and t < t max. The body runs from
        // 0x2d480 to the compare at 0x2d6c4 (v58 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v38 (the instance pointer is s46, a scalar). v30 counts
        // passes from 0 (cap compare at 0x2d804). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x2ca00,
            exit: 0x2d8e0,
            test: 0x2ca58,
            bottom: Some(0x2d19c),
            ray: [34, 24, 26, 27, 19, 21, 22],
            view: 0x28780,
            roots: &[0x2c93c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x2d400 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x2d93c, Field::Contribution),
                (0x2d960, Field::Base),
                (0x2d994, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2d480,
                j: 0x2d6c4,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x2d4b0, Field::Contribution),
                    (0x2d4ec, Field::Base),
                    (0x2d51c, Field::Geometry),
                    (0x2d5e0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[28, 29],
        },
        // Triple 9, continuation (the lanes site 27 committed on, from just past its hit; v31
        // and v32 are set to 0 before E): view at table +0x60 (loaded at 0x28780, as site 27);
        // the root pointer loaded at 0x2da40. Entered at 0x2dad0, the loop head; leaves to
        // 0x2e998. Top-level node test at 0x2db28, bottom-level at 0x2e26c: t max v37, origin
        // v36 v34 v16, direction v19 v21 v22. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v35 <= t (0x2e4d0) and t < t max. The body runs
        // from 0x2e550 to the compare at 0x2e784 (v62 all ones commits); it reads the
        // candidate's t v59 and triangle pointer v43 (the instance pointer is s51, a scalar).
        // v30 counts passes from 0 (cap compare at 0x2e8c4).
        Site {
            entry: 0x2dad0,
            exit: 0x2e998,
            test: 0x2db28,
            bottom: Some(0x2e26c),
            ray: [37, 36, 34, 16, 19, 21, 22],
            view: 0x28780,
            roots: &[0x2da40],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x2e4d0 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2e550,
                j: 0x2e784,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (43, Meaning::Hit)],
                loads: &[
                    (0x2e574, Field::Contribution),
                    (0x2e5ac, Field::Base),
                    (0x2e5dc, Field::Geometry),
                    (0x2e6a0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[27, 29],
        },
        // Triple 9, far (lanes the near sites left with v31 == 0): view at table +0x20 (loaded
        // at 0x28778); the root pointer loaded at 0x2ea0c. Entered at 0x2ea88, the loop head;
        // leaves to 0x2f9c8. Top-level node test at 0x2eae0, bottom-level at 0x2f23c: t max
        // v34, origin v24 v26 v27, direction v19 v21 v22. Mask: +48 against 0xa0000000. Flags
        // per lane: v35 = 0x204 | v23 (0x2e9ec), the walk's cull from its bits 4-5 and the
        // opacity cull from v23's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v29 <= t (0x2f504) and t < t max. The body runs from 0x2f570 to
        // the compare at 0x2f7b4 (v60 all ones commits); it reads the candidate's t v55 and
        // triangle pointer v42 (the instance pointer is s47, a scalar). v30 counts passes from
        // 0 (cap compare at 0x2f8f4). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x2ea88,
            exit: 0x2f9c8,
            test: 0x2eae0,
            bottom: Some(0x2f23c),
            ray: [34, 24, 26, 27, 19, 21, 22],
            view: 0x28778,
            roots: &[0x2ea0c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(35),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x2f504 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x2fa58, Field::Contribution),
                (0x2fa88, Field::Base),
                (0x2fab8, Field::Geometry),
                (0x2faec, Field::Base),
                (0x2fb34, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2f570,
                j: 0x2f7b4,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0x2f5a0, Field::Contribution),
                    (0x2f5dc, Field::Base),
                    (0x2f60c, Field::Geometry),
                    (0x2f6d0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[27, 28],
        },
        // Triple 10, near: view at table +0x60 (loaded at 0x28780); the root pointer loaded at
        // 0x31ce8 from header +48. Entered at 0x31da8, the loop head; leaves to 0x32c58.
        // Top-level node test at 0x31e00, bottom-level at 0x32510: t max v41, origin v32 v33
        // v34, direction v25 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v42 <= t (0x32780) and t < t max. The body runs from
        // 0x32804 to the compare at 0x32a44 (v65 all ones commits); it reads the candidate's t
        // v62 and triangle pointer v45 (the instance pointer is s52, a scalar). v35 counts
        // passes from 0 (cap compare at 0x32b84). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x31da8,
            exit: 0x32c58,
            test: 0x31e00,
            bottom: Some(0x32510),
            ray: [41, 32, 33, 34, 25, 29, 30],
            view: 0x28780,
            roots: &[0x31ce8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 42, test: 0x32780 },
            outputs: &[
                (38, Meaning::Hit),
                (39, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[
                (0x32cb4, Field::Contribution),
                (0x32cd8, Field::Base),
                (0x32d0c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x32804,
                j: 0x32a44,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(62, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x32838, Field::Contribution),
                    (0x3286c, Field::Base),
                    (0x3289c, Field::Geometry),
                    (0x32960, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (32, Meaning::Offset), (33, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[31, 32],
        },
        // Triple 10, continuation (the lanes site 30 committed on, from just past its hit; v38
        // and v39 are set to 0 before E): view at table +0x60 (loaded at 0x28780, as site 30);
        // the root pointer loaded at 0x32dc0. Entered at 0x32e48, the loop head; leaves to
        // 0x33cd8. Top-level node test at 0x32ea0, bottom-level at 0x335dc: t max v43, origin
        // v41 v18 v17, direction v25 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v42 <= t (0x33840) and t < t max. The body runs
        // from 0x338a0 to the compare at 0x33ad4 (v67 all ones commits); it reads the
        // candidate's t v65 and triangle pointer v49 (the instance pointer is s56, a scalar).
        // v35 counts passes from 0 (cap compare at 0x33c04).
        Site {
            entry: 0x32e48,
            exit: 0x33cd8,
            test: 0x32ea0,
            bottom: Some(0x335dc),
            ray: [43, 41, 18, 17, 25, 29, 30],
            view: 0x28780,
            roots: &[0x32dc0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 42, test: 0x33840 },
            outputs: &[
                (38, Meaning::Hit),
                (39, Meaning::Instance),
                (43, Meaning::CommittedTOrEntry),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x338a0,
                j: 0x33ad4,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x338c4, Field::Contribution),
                    (0x338fc, Field::Base),
                    (0x3392c, Field::Geometry),
                    (0x339f0, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[30, 32],
        },
        // Triple 10, far (lanes the near sites left with v38 == 0): view at table +0x20 (loaded
        // at 0x28778); the root pointer loaded at 0x33d54. Entered at 0x33dc8, the loop head;
        // leaves to 0x34cc8. Top-level node test at 0x33e20, bottom-level at 0x34574: t max
        // v41, origin v32 v33 v34, direction v25 v29 v30. Mask: +48 against 0xa0000000. Flags
        // per lane: v17 = 0x204 | v31 (0x33d38), the walk's cull from its bits 4-5 and the
        // opacity cull from v31's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v37 <= t (0x3483c) and t < t max. The body runs from 0x34880 to
        // the compare at 0x34ac4 (v65 all ones commits); it reads the candidate's t v61 and
        // triangle pointer v48 (the instance pointer is s54, a scalar). v35 counts passes from
        // 0 (cap compare at 0x34bf4). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x33dc8,
            exit: 0x34cc8,
            test: 0x33e20,
            bottom: Some(0x34574),
            ray: [41, 32, 33, 34, 25, 29, 30],
            view: 0x28778,
            roots: &[0x33d54],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(17),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 37, test: 0x3483c },
            outputs: &[
                (38, Meaning::Hit),
                (39, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[
                (0x34d5c, Field::Contribution),
                (0x34d88, Field::Base),
                (0x34db8, Field::Geometry),
                (0x34de8, Field::Base),
                (0x34e34, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x34880,
                j: 0x34ac4,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (48, Meaning::Hit)],
                loads: &[
                    (0x348b4, Field::Contribution),
                    (0x348ec, Field::Base),
                    (0x3491c, Field::Geometry),
                    (0x349e0, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[30, 31],
        },
        // Triple 11, near: view at table +0x60 (loaded at 0x28780); the root pointer loaded at
        // 0x359e4 from header +48. Entered at 0x35aa0, the loop head; leaves to 0x36950.
        // Top-level node test at 0x35af8, bottom-level at 0x36208: t max v41, origin v32 v33
        // v34, direction v25 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v42 <= t (0x36478) and t < t max. The body runs from
        // 0x364fc to the compare at 0x3673c (v65 all ones commits); it reads the candidate's t
        // v62 and triangle pointer v45 (the instance pointer is s63, a scalar). v35 counts
        // passes from 0 (cap compare at 0x3687c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x35aa0,
            exit: 0x36950,
            test: 0x35af8,
            bottom: Some(0x36208),
            ray: [41, 32, 33, 34, 25, 29, 30],
            view: 0x28780,
            roots: &[0x359e4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 42, test: 0x36478 },
            outputs: &[
                (38, Meaning::Hit),
                (39, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (17, Meaning::HitKind),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[
                (0x369ac, Field::Contribution),
                (0x369d0, Field::Base),
                (0x36a04, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x364fc,
                j: 0x3673c,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(62, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x36530, Field::Contribution),
                    (0x36564, Field::Base),
                    (0x36594, Field::Geometry),
                    (0x36658, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[34, 35],
        },
        // Triple 11, continuation (the lanes site 33 committed on, from just past its hit; v38
        // and v39 are set to 0 before E): view at table +0x60 (loaded at 0x28780, as site 33);
        // the root pointer loaded at 0x36ab8. Entered at 0x36b40, the loop head; leaves to
        // 0x379d0. Top-level node test at 0x36b98, bottom-level at 0x372d0: t max v43, origin
        // v41 v18 v17, direction v25 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v42 <= t (0x37538) and t < t max. The body runs
        // from 0x37598 to the compare at 0x377cc (v67 all ones commits); it reads the
        // candidate's t v65 and triangle pointer v49 (the instance pointer is s52, a scalar).
        // v35 counts passes from 0 (cap compare at 0x378fc).
        Site {
            entry: 0x36b40,
            exit: 0x379d0,
            test: 0x36b98,
            bottom: Some(0x372d0),
            ray: [43, 41, 18, 17, 25, 29, 30],
            view: 0x28780,
            roots: &[0x36ab8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 42, test: 0x37538 },
            outputs: &[
                (38, Meaning::Hit),
                (39, Meaning::Instance),
                (43, Meaning::CommittedTOrEntry),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x37598,
                j: 0x377cc,
                decision: 67,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x375bc, Field::Contribution),
                    (0x375f4, Field::Base),
                    (0x37624, Field::Geometry),
                    (0x376e8, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[33, 35],
        },
        // Triple 11, far (lanes the near sites left with v38 == 0): view at table +0x20 (loaded
        // at 0x28778); the root pointer loaded at 0x37a48. Entered at 0x37ab8, the loop head;
        // leaves to 0x389b8. Top-level node test at 0x37b10, bottom-level at 0x38260: t max
        // v41, origin v32 v33 v34, direction v25 v29 v30. Mask: +48 against 0xa0000000. Flags
        // per lane: v17 = 0x204 | v31 (0x37a2c), the walk's cull from its bits 4-5 and the
        // opacity cull from v31's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v37 <= t (0x3852c) and t < t max. The body runs from 0x38570 to
        // the compare at 0x387b4 (v65 all ones commits); it reads the candidate's t v61 and
        // triangle pointer v48 (the instance pointer is s48, a scalar). v35 counts passes from
        // 0 (cap compare at 0x388e4). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x37ab8,
            exit: 0x389b8,
            test: 0x37b10,
            bottom: Some(0x38260),
            ray: [41, 32, 33, 34, 25, 29, 30],
            view: 0x28778,
            roots: &[0x37a48],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(17),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 37, test: 0x3852c },
            outputs: &[
                (38, Meaning::Hit),
                (39, Meaning::Instance),
                (41, Meaning::CommittedTOrEntry),
                (15, Meaning::BaryI),
                (7, Meaning::BaryJ),
                (35, Meaning::Zero),
            ],
            loads: &[
                (0x38a4c, Field::Contribution),
                (0x38a78, Field::Base),
                (0x38aa8, Field::Geometry),
                (0x38ad8, Field::Base),
                (0x38b24, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x38570,
                j: 0x387b4,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (48, Meaning::Hit)],
                loads: &[
                    (0x385a4, Field::Contribution),
                    (0x385dc, Field::Base),
                    (0x3860c, Field::Geometry),
                    (0x386d0, Field::InstanceId),
                ],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (48, Meaning::Instance)],
            }),
            group: &[33, 34],
        },
    ],
}
