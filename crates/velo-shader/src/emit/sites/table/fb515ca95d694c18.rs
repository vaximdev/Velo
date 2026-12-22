// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// fb515ca95d694c18 (wave32, 32-bit node tests: the top level walked by the whole wave
// together, the bottom level per lane), the sun shadows (rtdirectionalshadows). The code of the
// OneOver2RPP_Tiled entry's template with its own registers and offsets. Three sections (structure
// views loaded at 0x1a68/0x1a70, 0x13f98/0x13fa0, 0x26400/0x26408), each of four triples of one
// walk: a near walk of the view at table +0x60; on the lanes it committed on whose hit is not a
// front face nearer than 0.4 with record bit 13 set, a continuation of the same view from just
// past the hit; and on the lanes still without a hit, a far walk of the view at table +0x20 whose
// cull and opacity cull come per lane from a register. Each walk runs a candidate body for a
// non-opaque candidate (the alpha test: a texel of the material's mask at the hit against a
// record's threshold) and ends at the first commit, opaque or by the body. After the near walk the
// code reads the committed instance's contribution and the triangle's geometry; after the far walk
// the same and the primitive, through registers the three walks of a triple all write (each under
// its own lanes), so those loads take the pointers of whichever walk committed. Each walk counts
// its passes from 0 and leaves at the cap 0xffff; the code after X takes a count past 0xfffe as
// shadowed. The body's material index goes through v_readfirstlane and scalar loads (the
// instance's node pointer and node offset in scalars: `Body::scalars`), so each body runs once per
// candidate instance (`Range::waterfall`). The three walks of a triple form a group
// (`Site::group`). The far walks' flags register is 0x204 (ACCEPT_FIRST |
// SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane before the walks
// (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which the walk reads as
// D3D's cull (bits 4-5) and CULL_NON_OPAQUE.
Entry {
    hash: 0xfb51_5ca9_5d69_4c18,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x60 (loaded at 0x1a70); the root pointer loaded at
        // 0x1e08 from header +48. Entered at 0x1ed0, the loop head; leaves to 0x2db8. Top-level
        // node test at 0x1f28, bottom-level at 0x2674: t max v45, origin v36 v37 v38, direction
        // v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v46 <= t (0x28d8) and t < t max. The body runs from 0x2958 to the compare at
        // 0x2b9c (v68 all ones commits); it reads the candidate's t v65 and triangle pointer
        // v49 (the instance pointer is s46, a scalar). v41 counts passes from 0 (cap compare at
        // 0x2cdc). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1ed0,
            exit: 0x2db8,
            test: 0x1f28,
            bottom: Some(0x2674),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x1a70,
            roots: &[0x1e08],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x28d8 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x2e14, Field::Contribution),
                (0x2e38, Field::Base),
                (0x2e6c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2958,
                j: 0x2b9c,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x2988, Field::Contribution),
                    (0x29c4, Field::Base),
                    (0x29f4, Field::Geometry),
                    (0x2ab8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x1a70, as site 0);
        // the root pointer loaded at 0x2f20. Entered at 0x2fa8, the loop head; leaves to
        // 0x3e78. Top-level node test at 0x3000, bottom-level at 0x374c: t max v49, origin v47
        // v45 v25, direction v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x39c8) and t < t max. The body runs from
        // 0x3a30 to the compare at 0x3c64 (v72 all ones commits); it reads the candidate's t
        // v69 and triangle pointer v54 (the instance pointer is s55, a scalar). v41 counts
        // passes from 0 (cap compare at 0x3da4).
        Site {
            entry: 0x2fa8,
            exit: 0x3e78,
            test: 0x3000,
            bottom: Some(0x374c),
            ray: [49, 47, 45, 25, 31, 33, 34],
            view: 0x1a70,
            roots: &[0x2f20],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x39c8 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3a30,
                j: 0x3c64,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x3a54, Field::Contribution),
                    (0x3a8c, Field::Base),
                    (0x3abc, Field::Geometry),
                    (0x3b80, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x1a68); the root pointer loaded at 0x3eec. Entered at 0x3f68, the loop head;
        // leaves to 0x4ea8. Top-level node test at 0x3fc0, bottom-level at 0x471c: t max v45,
        // origin v36 v37 v38, direction v31 v33 v34. Mask: +48 against 0xa0000000. Flags per
        // lane: v46 = 0x204 | v35 (0x3ecc), the walk's cull from its bits 4-5 and the opacity
        // cull from v35's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v40 <= t (0x49e4) and t < t max. The body runs from 0x4a50 to the compare
        // at 0x4c94 (v71 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v53 (the instance pointer is s47, a scalar). v41 counts passes from 0 (cap compare at
        // 0x4dd4). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3f68,
            exit: 0x4ea8,
            test: 0x3fc0,
            bottom: Some(0x471c),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x1a68,
            roots: &[0x3eec],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x49e4 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x4f38, Field::Contribution),
                (0x4f68, Field::Base),
                (0x4f98, Field::Geometry),
                (0x4fcc, Field::Base),
                (0x5014, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4a50,
                j: 0x4c94,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x4a80, Field::Contribution),
                    (0x4abc, Field::Base),
                    (0x4aec, Field::Geometry),
                    (0x4bb0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x60 (loaded at 0x1a70); the root pointer loaded at
        // 0x5c4c from header +48. Entered at 0x5d10, the loop head; leaves to 0x6c10. Top-level
        // node test at 0x5d68, bottom-level at 0x64c4: t max v45, origin v36 v37 v38, direction
        // v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v46 <= t (0x6728) and t < t max. The body runs from 0x67a8 to the compare at
        // 0x69ec (v68 all ones commits); it reads the candidate's t v65 and triangle pointer
        // v49 (the instance pointer is s47, a scalar). v41 counts passes from 0 (cap compare at
        // 0x6b2c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x5d10,
            exit: 0x6c10,
            test: 0x5d68,
            bottom: Some(0x64c4),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x1a70,
            roots: &[0x5c4c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x6728 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x6c6c, Field::Contribution),
                (0x6c90, Field::Base),
                (0x6cc4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x67a8,
                j: 0x69ec,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x67d8, Field::Contribution),
                    (0x6814, Field::Base),
                    (0x6844, Field::Geometry),
                    (0x6908, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x1a70, as site 3);
        // the root pointer loaded at 0x6d78. Entered at 0x6e00, the loop head; leaves to
        // 0x7cd0. Top-level node test at 0x6e58, bottom-level at 0x75a4: t max v49, origin v47
        // v45 v25, direction v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x7820) and t < t max. The body runs from
        // 0x7888 to the compare at 0x7abc (v72 all ones commits); it reads the candidate's t
        // v69 and triangle pointer v54 (the instance pointer is s54, a scalar). v41 counts
        // passes from 0 (cap compare at 0x7bfc).
        Site {
            entry: 0x6e00,
            exit: 0x7cd0,
            test: 0x6e58,
            bottom: Some(0x75a4),
            ray: [49, 47, 45, 25, 31, 33, 34],
            view: 0x1a70,
            roots: &[0x6d78],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x7820 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x7888,
                j: 0x7abc,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x78ac, Field::Contribution),
                    (0x78e4, Field::Base),
                    (0x7914, Field::Geometry),
                    (0x79d8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x1a68); the root pointer loaded at 0x7d44. Entered at 0x7dc0, the loop head;
        // leaves to 0x8d10. Top-level node test at 0x7e18, bottom-level at 0x8584: t max v45,
        // origin v36 v37 v38, direction v31 v33 v34. Mask: +48 against 0xa0000000. Flags per
        // lane: v46 = 0x204 | v35 (0x7d24), the walk's cull from its bits 4-5 and the opacity
        // cull from v35's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v40 <= t (0x884c) and t < t max. The body runs from 0x88b8 to the compare
        // at 0x8afc (v71 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v53 (the instance pointer is s46, a scalar). v41 counts passes from 0 (cap compare at
        // 0x8c3c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x7dc0,
            exit: 0x8d10,
            test: 0x7e18,
            bottom: Some(0x8584),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x1a68,
            roots: &[0x7d44],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x884c },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x8da0, Field::Contribution),
                (0x8dd0, Field::Base),
                (0x8e00, Field::Geometry),
                (0x8e34, Field::Base),
                (0x8e7c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x88b8,
                j: 0x8afc,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x88e8, Field::Contribution),
                    (0x8924, Field::Base),
                    (0x8954, Field::Geometry),
                    (0x8a18, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Triple 2, near: view at table +0x60 (loaded at 0x1a70); the root pointer loaded at
        // 0xb02c from header +48. Entered at 0xb0e8, the loop head; leaves to 0xbf88. Top-level
        // node test at 0xb140, bottom-level at 0xb840: t max v46, origin v37 v38 v39, direction
        // v28 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v47 <= t (0xbab0) and t < t max. The body runs from 0xbb38 to the compare at
        // 0xbd74 (v69 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v50 (the instance pointer is s56, a scalar). v40 counts passes from 0 (cap compare at
        // 0xbeb4). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xb0e8,
            exit: 0xbf88,
            test: 0xb140,
            bottom: Some(0xb840),
            ray: [46, 37, 38, 39, 28, 29, 30],
            view: 0x1a70,
            roots: &[0xb02c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0xbab0 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0xbfe4, Field::Contribution),
                (0xc008, Field::Base),
                (0xc03c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xbb38,
                j: 0xbd74,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0xbb68, Field::Contribution),
                    (0xbb9c, Field::Base),
                    (0xbbcc, Field::Geometry),
                    (0xbc90, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (32, Meaning::Offset), (33, Meaning::Offset), (56, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Triple 2, continuation (the lanes site 6 committed on, from just past its hit; v43
        // and v44 are set to 0 before E): view at table +0x60 (loaded at 0x1a70, as site 6);
        // the root pointer loaded at 0xc0f0. Entered at 0xc178, the loop head; leaves to
        // 0xd008. Top-level node test at 0xc1d0, bottom-level at 0xc90c: t max v48, origin v46
        // v27 v26, direction v28 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v47 <= t (0xcb88) and t < t max. The body runs from
        // 0xcbd0 to the compare at 0xce04 (v71 all ones commits); it reads the candidate's t
        // v69 and triangle pointer v54 (the instance pointer is s60, a scalar). v40 counts
        // passes from 0 (cap compare at 0xcf34).
        Site {
            entry: 0xc178,
            exit: 0xd008,
            test: 0xc1d0,
            bottom: Some(0xc90c),
            ray: [48, 46, 27, 26, 28, 29, 30],
            view: 0x1a70,
            roots: &[0xc0f0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0xcb88 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (48, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xcbd0,
                j: 0xce04,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0xcbf4, Field::Contribution),
                    (0xcc2c, Field::Base),
                    (0xcc5c, Field::Geometry),
                    (0xcd20, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (60, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Triple 2, far (lanes the near sites left with v43 == 0): view at table +0x20 (loaded
        // at 0x1a68); the root pointer loaded at 0xd084. Entered at 0xd0f8, the loop head;
        // leaves to 0xdff8. Top-level node test at 0xd150, bottom-level at 0xd8a4: t max v46,
        // origin v37 v38 v39, direction v28 v29 v30. Mask: +48 against 0xa0000000. Flags per
        // lane: v26 = 0x204 | v36 (0xd068), the walk's cull from its bits 4-5 and the opacity
        // cull from v36's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v42 <= t (0xdb6c) and t < t max. The body runs from 0xdbb0 to the compare
        // at 0xddf4 (v70 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v53 (the instance pointer is s62, a scalar). v40 counts passes from 0 (cap compare at
        // 0xdf24). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xd0f8,
            exit: 0xdff8,
            test: 0xd150,
            bottom: Some(0xd8a4),
            ray: [46, 37, 38, 39, 28, 29, 30],
            view: 0x1a68,
            roots: &[0xd084],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(26),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0xdb6c },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0xe074, Field::Contribution),
                (0xe0a0, Field::Base),
                (0xe0d0, Field::Geometry),
                (0xe100, Field::Base),
                (0xe14c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xdbb0,
                j: 0xddf4,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0xdbe4, Field::Contribution),
                    (0xdc1c, Field::Base),
                    (0xdc4c, Field::Geometry),
                    (0xdd10, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Triple 3, near: view at table +0x60 (loaded at 0x1a70); the root pointer loaded at
        // 0xecfc from header +48. Entered at 0xedb8, the loop head; leaves to 0xfc60. Top-level
        // node test at 0xee10, bottom-level at 0xf518: t max v46, origin v37 v38 v39, direction
        // v28 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v47 <= t (0xf788) and t < t max. The body runs from 0xf810 to the compare at
        // 0xfa4c (v69 all ones commits); it reads the candidate's t v66 and triangle pointer
        // v50 (the instance pointer is s63, a scalar). v40 counts passes from 0 (cap compare at
        // 0xfb8c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xedb8,
            exit: 0xfc60,
            test: 0xee10,
            bottom: Some(0xf518),
            ray: [46, 37, 38, 39, 28, 29, 30],
            view: 0x1a70,
            roots: &[0xecfc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0xf788 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0xfcbc, Field::Contribution),
                (0xfce0, Field::Base),
                (0xfd14, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xf810,
                j: 0xfa4c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0xf840, Field::Contribution),
                    (0xf874, Field::Base),
                    (0xf8a4, Field::Geometry),
                    (0xf968, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Triple 3, continuation (the lanes site 9 committed on, from just past its hit; v43
        // and v44 are set to 0 before E): view at table +0x60 (loaded at 0x1a70, as site 9);
        // the root pointer loaded at 0xfdc8. Entered at 0xfe50, the loop head; leaves to
        // 0x10cc0. Top-level node test at 0xfea8, bottom-level at 0x105b8: t max v48, origin
        // v46 v27 v26, direction v28 v29 v30. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v47 <= t (0x10840) and t < t max. The body runs
        // from 0x10888 to the compare at 0x10abc (v71 all ones commits); it reads the
        // candidate's t v69 and triangle pointer v54 (the instance pointer is s55, a scalar).
        // v40 counts passes from 0 (cap compare at 0x10bec).
        Site {
            entry: 0xfe50,
            exit: 0x10cc0,
            test: 0xfea8,
            bottom: Some(0x105b8),
            ray: [48, 46, 27, 26, 28, 29, 30],
            view: 0x1a70,
            roots: &[0xfdc8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0x10840 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (48, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x10888,
                j: 0x10abc,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x108ac, Field::Contribution),
                    (0x108e4, Field::Base),
                    (0x10914, Field::Geometry),
                    (0x109d8, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Triple 3, far (lanes the near sites left with v43 == 0): view at table +0x20 (loaded
        // at 0x1a68); the root pointer loaded at 0x10d38. Entered at 0x10da8, the loop head;
        // leaves to 0x11c88. Top-level node test at 0x10e00, bottom-level at 0x11520: t max
        // v46, origin v37 v38 v39, direction v28 v29 v30. Mask: +48 against 0xa0000000. Flags
        // per lane: v26 = 0x204 | v36 (0x10d1c), the walk's cull from its bits 4-5 and the
        // opacity cull from v36's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v42 <= t (0x117f4) and t < t max. The body runs from 0x11838 to
        // the compare at 0x11a7c (v70 all ones commits); it reads the candidate's t v66 and
        // triangle pointer v53 (the instance pointer is s63, a scalar). v40 counts passes from
        // 0 (cap compare at 0x11bac). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x10da8,
            exit: 0x11c88,
            test: 0x10e00,
            bottom: Some(0x11520),
            ray: [46, 37, 38, 39, 28, 29, 30],
            view: 0x1a68,
            roots: &[0x10d38],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(26),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x117f4 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x11d04, Field::Contribution),
                (0x11d30, Field::Base),
                (0x11d60, Field::Geometry),
                (0x11d90, Field::Base),
                (0x11ddc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x11838,
                j: 0x11a7c,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x1186c, Field::Contribution),
                    (0x118a4, Field::Base),
                    (0x118d4, Field::Geometry),
                    (0x11998, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
        // Triple 4, near: view at table +0x60 (loaded at 0x13fa0); the root pointer loaded at
        // 0x14338 from header +48. Entered at 0x14400, the loop head; leaves to 0x152e8.
        // Top-level node test at 0x14458, bottom-level at 0x14ba4: t max v45, origin v36 v37
        // v38, direction v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x14e08) and t < t max. The body runs from
        // 0x14e88 to the compare at 0x150cc (v68 all ones commits); it reads the candidate's t
        // v65 and triangle pointer v49 (the instance pointer is s46, a scalar). v41 counts
        // passes from 0 (cap compare at 0x1520c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x14400,
            exit: 0x152e8,
            test: 0x14458,
            bottom: Some(0x14ba4),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x13fa0,
            roots: &[0x14338],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x14e08 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x15344, Field::Contribution),
                (0x15368, Field::Base),
                (0x1539c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x14e88,
                j: 0x150cc,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x14eb8, Field::Contribution),
                    (0x14ef4, Field::Base),
                    (0x14f24, Field::Geometry),
                    (0x14fe8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[13, 14],
        },
        // Triple 4, continuation (the lanes site 12 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x13fa0, as site 12);
        // the root pointer loaded at 0x15450. Entered at 0x154d8, the loop head; leaves to
        // 0x163a8. Top-level node test at 0x15530, bottom-level at 0x15c7c: t max v49, origin
        // v47 v45 v25, direction v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v46 <= t (0x15ef8) and t < t max. The body runs
        // from 0x15f60 to the compare at 0x16194 (v72 all ones commits); it reads the
        // candidate's t v69 and triangle pointer v54 (the instance pointer is s55, a scalar).
        // v41 counts passes from 0 (cap compare at 0x162d4).
        Site {
            entry: 0x154d8,
            exit: 0x163a8,
            test: 0x15530,
            bottom: Some(0x15c7c),
            ray: [49, 47, 45, 25, 31, 33, 34],
            view: 0x13fa0,
            roots: &[0x15450],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x15ef8 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (49, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x15f60,
                j: 0x16194,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x15f84, Field::Contribution),
                    (0x15fbc, Field::Base),
                    (0x15fec, Field::Geometry),
                    (0x160b0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[12, 14],
        },
        // Triple 4, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x13f98); the root pointer loaded at 0x1641c. Entered at 0x16498, the loop head;
        // leaves to 0x173d8. Top-level node test at 0x164f0, bottom-level at 0x16c4c: t max
        // v45, origin v36 v37 v38, direction v31 v33 v34. Mask: +48 against 0xa0000000. Flags
        // per lane: v46 = 0x204 | v35 (0x163fc), the walk's cull from its bits 4-5 and the
        // opacity cull from v35's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v40 <= t (0x16f14) and t < t max. The body runs from 0x16f80 to
        // the compare at 0x171c4 (v71 all ones commits); it reads the candidate's t v66 and
        // triangle pointer v53 (the instance pointer is s47, a scalar). v41 counts passes from
        // 0 (cap compare at 0x17304). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x16498,
            exit: 0x173d8,
            test: 0x164f0,
            bottom: Some(0x16c4c),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x13f98,
            roots: &[0x1641c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x16f14 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x17468, Field::Contribution),
                (0x17498, Field::Base),
                (0x174c8, Field::Geometry),
                (0x174fc, Field::Base),
                (0x17544, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x16f80,
                j: 0x171c4,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x16fb0, Field::Contribution),
                    (0x16fec, Field::Base),
                    (0x1701c, Field::Geometry),
                    (0x170e0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[12, 13],
        },
        // Triple 5, near: view at table +0x60 (loaded at 0x13fa0); the root pointer loaded at
        // 0x1817c from header +48. Entered at 0x18240, the loop head; leaves to 0x19128.
        // Top-level node test at 0x18298, bottom-level at 0x189e4: t max v45, origin v36 v37
        // v38, direction v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v46 <= t (0x18c48) and t < t max. The body runs from
        // 0x18cc8 to the compare at 0x18f0c (v68 all ones commits); it reads the candidate's t
        // v65 and triangle pointer v49 (the instance pointer is s47, a scalar). v41 counts
        // passes from 0 (cap compare at 0x1904c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x18240,
            exit: 0x19128,
            test: 0x18298,
            bottom: Some(0x189e4),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x13fa0,
            roots: &[0x1817c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x18c48 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x19184, Field::Contribution),
                (0x191a8, Field::Base),
                (0x191dc, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x18cc8,
                j: 0x18f0c,
                decision: 68,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x18cf8, Field::Contribution),
                    (0x18d34, Field::Base),
                    (0x18d64, Field::Geometry),
                    (0x18e28, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[16, 17],
        },
        // Triple 5, continuation (the lanes site 15 committed on, from just past its hit; v42
        // and v43 are set to 0 before E): view at table +0x60 (loaded at 0x13fa0, as site 15);
        // the root pointer loaded at 0x19290. Entered at 0x19318, the loop head; leaves to
        // 0x1a1e8. Top-level node test at 0x19370, bottom-level at 0x19abc: t max v48, origin
        // v47 v45 v25, direction v31 v33 v34. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v46 <= t (0x19d38) and t < t max. The body runs
        // from 0x19da0 to the compare at 0x19fd4 (v72 all ones commits); it reads the
        // candidate's t v69 and triangle pointer v54 (the instance pointer is s54, a scalar).
        // v41 counts passes from 0 (cap compare at 0x1a114).
        Site {
            entry: 0x19318,
            exit: 0x1a1e8,
            test: 0x19370,
            bottom: Some(0x19abc),
            ray: [48, 47, 45, 25, 31, 33, 34],
            view: 0x13fa0,
            roots: &[0x19290],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 46, test: 0x19d38 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (48, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x19da0,
                j: 0x19fd4,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x19dc4, Field::Contribution),
                    (0x19dfc, Field::Base),
                    (0x19e2c, Field::Geometry),
                    (0x19ef0, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[15, 17],
        },
        // Triple 5, far (lanes the near sites left with v42 == 0): view at table +0x20 (loaded
        // at 0x13f98); the root pointer loaded at 0x1a25c. Entered at 0x1a2d8, the loop head;
        // leaves to 0x1b218. Top-level node test at 0x1a330, bottom-level at 0x1aa8c: t max
        // v45, origin v36 v37 v38, direction v31 v33 v34. Mask: +48 against 0xa0000000. Flags
        // per lane: v46 = 0x204 | v35 (0x1a23c), the walk's cull from its bits 4-5 and the
        // opacity cull from v35's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v40 <= t (0x1ad54) and t < t max. The body runs from 0x1adc0 to
        // the compare at 0x1b004 (v71 all ones commits); it reads the candidate's t v66 and
        // triangle pointer v53 (the instance pointer is s46, a scalar). v41 counts passes from
        // 0 (cap compare at 0x1b144). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1a2d8,
            exit: 0x1b218,
            test: 0x1a330,
            bottom: Some(0x1aa8c),
            ray: [45, 36, 37, 38, 31, 33, 34],
            view: 0x13f98,
            roots: &[0x1a25c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(46),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 40, test: 0x1ad54 },
            outputs: &[
                (42, Meaning::Hit),
                (43, Meaning::Instance),
                (45, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (41, Meaning::Zero),
            ],
            loads: &[
                (0x1b2a8, Field::Contribution),
                (0x1b2d8, Field::Base),
                (0x1b308, Field::Geometry),
                (0x1b33c, Field::Base),
                (0x1b384, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x1adc0,
                j: 0x1b004,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x1adf0, Field::Contribution),
                    (0x1ae2c, Field::Base),
                    (0x1ae5c, Field::Geometry),
                    (0x1af20, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[15, 16],
        },
        // Triple 6, near: view at table +0x60 (loaded at 0x13fa0); the root pointer loaded at
        // 0x1d528 from header +48. Entered at 0x1d5e8, the loop head; leaves to 0x1e498.
        // Top-level node test at 0x1d640, bottom-level at 0x1dd50: t max v46, origin v37 v38
        // v39, direction v29 v30 v28. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v47 <= t (0x1dfc0) and t < t max. The body runs from
        // 0x1e048 to the compare at 0x1e284 (v69 all ones commits); it reads the candidate's t
        // v66 and triangle pointer v50 (the instance pointer is s55, a scalar). v40 counts
        // passes from 0 (cap compare at 0x1e3c4). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x1d5e8,
            exit: 0x1e498,
            test: 0x1d640,
            bottom: Some(0x1dd50),
            ray: [46, 37, 38, 39, 29, 30, 28],
            view: 0x13fa0,
            roots: &[0x1d528],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0x1dfc0 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x1e4f4, Field::Contribution),
                (0x1e518, Field::Base),
                (0x1e54c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x1e048,
                j: 0x1e284,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0x1e078, Field::Contribution),
                    (0x1e0ac, Field::Base),
                    (0x1e0dc, Field::Geometry),
                    (0x1e1a0, Field::InstanceId),
                ],
                scalars: &[(12, Meaning::Offset), (32, Meaning::Offset), (33, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[19, 20],
        },
        // Triple 6, continuation (the lanes site 18 committed on, from just past its hit; v43
        // and v44 are set to 0 before E): view at table +0x60 (loaded at 0x13fa0, as site 18);
        // the root pointer loaded at 0x1e600. Entered at 0x1e688, the loop head; leaves to
        // 0x1f518. Top-level node test at 0x1e6e0, bottom-level at 0x1ee1c: t max v48, origin
        // v46 v27 v26, direction v29 v30 v28. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v47 <= t (0x1f098) and t < t max. The body runs
        // from 0x1f0e0 to the compare at 0x1f314 (v71 all ones commits); it reads the
        // candidate's t v69 and triangle pointer v54 (the instance pointer is s62, a scalar).
        // v40 counts passes from 0 (cap compare at 0x1f444).
        Site {
            entry: 0x1e688,
            exit: 0x1f518,
            test: 0x1e6e0,
            bottom: Some(0x1ee1c),
            ray: [48, 46, 27, 26, 29, 30, 28],
            view: 0x13fa0,
            roots: &[0x1e600],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0x1f098 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (48, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x1f0e0,
                j: 0x1f314,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x1f104, Field::Contribution),
                    (0x1f13c, Field::Base),
                    (0x1f16c, Field::Geometry),
                    (0x1f230, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[18, 20],
        },
        // Triple 6, far (lanes the near sites left with v43 == 0): view at table +0x20 (loaded
        // at 0x13f98); the root pointer loaded at 0x1f594. Entered at 0x1f608, the loop head;
        // leaves to 0x20508. Top-level node test at 0x1f660, bottom-level at 0x1fdb4: t max
        // v46, origin v37 v38 v39, direction v29 v30 v28. Mask: +48 against 0xa0000000. Flags
        // per lane: v26 = 0x204 | v36 (0x1f578), the walk's cull from its bits 4-5 and the
        // opacity cull from v36's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v42 <= t (0x2007c) and t < t max. The body runs from 0x200c0 to
        // the compare at 0x20304 (v70 all ones commits); it reads the candidate's t v66 and
        // triangle pointer v53 (the instance pointer is s57, a scalar). v40 counts passes from
        // 0 (cap compare at 0x20434). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x1f608,
            exit: 0x20508,
            test: 0x1f660,
            bottom: Some(0x1fdb4),
            ray: [46, 37, 38, 39, 29, 30, 28],
            view: 0x13f98,
            roots: &[0x1f594],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(26),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x2007c },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x20584, Field::Contribution),
                (0x205b0, Field::Base),
                (0x205e0, Field::Geometry),
                (0x20610, Field::Base),
                (0x2065c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x200c0,
                j: 0x20304,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x200f4, Field::Contribution),
                    (0x2012c, Field::Base),
                    (0x2015c, Field::Geometry),
                    (0x20220, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (57, Meaning::Instance)],
            }),
            group: &[18, 19],
        },
        // Triple 7, near: view at table +0x60 (loaded at 0x13fa0); the root pointer loaded at
        // 0x211fc from header +48. Entered at 0x212b8, the loop head; leaves to 0x22168.
        // Top-level node test at 0x21310, bottom-level at 0x21a20: t max v46, origin v37 v38
        // v39, direction v29 v30 v28. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v47 <= t (0x21c90) and t < t max. The body runs from
        // 0x21d18 to the compare at 0x21f54 (v69 all ones commits); it reads the candidate's t
        // v66 and triangle pointer v50 (the instance pointer is s63, a scalar). v40 counts
        // passes from 0 (cap compare at 0x22094). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x212b8,
            exit: 0x22168,
            test: 0x21310,
            bottom: Some(0x21a20),
            ray: [46, 37, 38, 39, 29, 30, 28],
            view: 0x13fa0,
            roots: &[0x211fc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0x21c90 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x221c4, Field::Contribution),
                (0x221e8, Field::Base),
                (0x2221c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x21d18,
                j: 0x21f54,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (50, Meaning::Hit)],
                loads: &[
                    (0x21d48, Field::Contribution),
                    (0x21d7c, Field::Base),
                    (0x21dac, Field::Geometry),
                    (0x21e70, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[22, 23],
        },
        // Triple 7, continuation (the lanes site 21 committed on, from just past its hit; v43
        // and v44 are set to 0 before E): view at table +0x60 (loaded at 0x13fa0, as site 21);
        // the root pointer loaded at 0x222c8. Entered at 0x22358, the loop head; leaves to
        // 0x231c8. Top-level node test at 0x223b0, bottom-level at 0x22ac0: t max v26, origin
        // v48 v46 v27, direction v29 v30 v28. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v47 <= t (0x22d48) and t < t max. The body runs
        // from 0x22d90 to the compare at 0x22fc4 (v71 all ones commits); it reads the
        // candidate's t v69 and triangle pointer v54 (the instance pointer is s54, a scalar).
        // v40 counts passes from 0 (cap compare at 0x230f4).
        Site {
            entry: 0x22358,
            exit: 0x231c8,
            test: 0x223b0,
            bottom: Some(0x22ac0),
            ray: [26, 48, 46, 27, 29, 30, 28],
            view: 0x13fa0,
            roots: &[0x222c8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 47, test: 0x22d48 },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (26, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x22d90,
                j: 0x22fc4,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (54, Meaning::Hit)],
                loads: &[
                    (0x22db4, Field::Contribution),
                    (0x22dec, Field::Base),
                    (0x22e1c, Field::Geometry),
                    (0x22ee0, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[21, 23],
        },
        // Triple 7, far (lanes the near sites left with v43 == 0): view at table +0x20 (loaded
        // at 0x13f98); the root pointer loaded at 0x23240. Entered at 0x232b0, the loop head;
        // leaves to 0x24188. Top-level node test at 0x23308, bottom-level at 0x23a28: t max
        // v46, origin v37 v38 v39, direction v29 v30 v28. Mask: +48 against 0xa0000000. Flags
        // per lane: v26 = 0x204 | v36 (0x23224), the walk's cull from its bits 4-5 and the
        // opacity cull from v36's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v42 <= t (0x23cfc) and t < t max. The body runs from 0x23d40 to
        // the compare at 0x23f84 (v70 all ones commits); it reads the candidate's t v66 and
        // triangle pointer v53 (the instance pointer is s63, a scalar). v40 counts passes from
        // 0 (cap compare at 0x240b4). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x232b0,
            exit: 0x24188,
            test: 0x23308,
            bottom: Some(0x23a28),
            ray: [46, 37, 38, 39, 29, 30, 28],
            view: 0x13f98,
            roots: &[0x23240],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(26),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 42, test: 0x23cfc },
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (46, Meaning::CommittedTOrEntry),
                (24, Meaning::BaryI),
                (23, Meaning::BaryJ),
                (40, Meaning::Zero),
            ],
            loads: &[
                (0x24204, Field::Contribution),
                (0x24230, Field::Base),
                (0x24260, Field::Geometry),
                (0x24290, Field::Base),
                (0x242dc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x23d40,
                j: 0x23f84,
                decision: 70,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (53, Meaning::Hit)],
                loads: &[
                    (0x23d74, Field::Contribution),
                    (0x23dac, Field::Base),
                    (0x23ddc, Field::Geometry),
                    (0x23ea0, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[21, 22],
        },
        // Triple 8, near: view at table +0x60 (loaded at 0x26408); the root pointer loaded at
        // 0x26798 from header +48. Entered at 0x26868, the loop head; leaves to 0x27748.
        // Top-level node test at 0x268c0, bottom-level at 0x27004: t max v34, origin v25 v26
        // v27, direction v16 v22 v23. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x27268) and t < t max. The body runs from
        // 0x272e8 to the compare at 0x2752c (v58 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v38 (the instance pointer is s52, a scalar). v30 counts
        // passes from 0 (cap compare at 0x2766c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x26868,
            exit: 0x27748,
            test: 0x268c0,
            bottom: Some(0x27004),
            ray: [34, 25, 26, 27, 16, 22, 23],
            view: 0x26408,
            roots: &[0x26798],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x27268 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x277a4, Field::Contribution),
                (0x277c8, Field::Base),
                (0x277fc, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x272e8,
                j: 0x2752c,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x27318, Field::Contribution),
                    (0x27354, Field::Base),
                    (0x27384, Field::Geometry),
                    (0x27448, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[25, 26],
        },
        // Triple 8, continuation (the lanes site 24 committed on, from just past its hit; v31
        // and v32 are set to 0 before E): view at table +0x60 (loaded at 0x26408, as site 24);
        // the root pointer loaded at 0x278b0. Entered at 0x27938, the loop head; leaves to
        // 0x28800. Top-level node test at 0x27990, bottom-level at 0x280d4: t max v38, origin
        // v36 v34 v13, direction v16 v22 v23. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v35 <= t (0x28338) and t < t max. The body runs
        // from 0x283b8 to the compare at 0x285ec (v62 all ones commits); it reads the
        // candidate's t v59 and triangle pointer v43 (the instance pointer is s55, a scalar).
        // v30 counts passes from 0 (cap compare at 0x2872c).
        Site {
            entry: 0x27938,
            exit: 0x28800,
            test: 0x27990,
            bottom: Some(0x280d4),
            ray: [38, 36, 34, 13, 16, 22, 23],
            view: 0x26408,
            roots: &[0x278b0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x28338 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x283b8,
                j: 0x285ec,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (43, Meaning::Hit)],
                loads: &[
                    (0x283dc, Field::Contribution),
                    (0x28414, Field::Base),
                    (0x28444, Field::Geometry),
                    (0x28508, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (55, Meaning::Instance)],
            }),
            group: &[24, 26],
        },
        // Triple 8, far (lanes the near sites left with v31 == 0): view at table +0x20 (loaded
        // at 0x26400); the root pointer loaded at 0x28874. Entered at 0x288f0, the loop head;
        // leaves to 0x29830. Top-level node test at 0x28948, bottom-level at 0x290a4: t max
        // v34, origin v25 v26 v27, direction v16 v22 v23. Mask: +48 against 0xa0000000. Flags
        // per lane: v35 = 0x204 | v24 (0x28854), the walk's cull from its bits 4-5 and the
        // opacity cull from v24's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v29 <= t (0x2936c) and t < t max. The body runs from 0x293d8 to
        // the compare at 0x2961c (v60 all ones commits); it reads the candidate's t v55 and
        // triangle pointer v42 (the instance pointer is s53, a scalar). v30 counts passes from
        // 0 (cap compare at 0x2975c). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x288f0,
            exit: 0x29830,
            test: 0x28948,
            bottom: Some(0x290a4),
            ray: [34, 25, 26, 27, 16, 22, 23],
            view: 0x26400,
            roots: &[0x28874],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(35),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x2936c },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x298c0, Field::Contribution),
                (0x298f0, Field::Base),
                (0x29920, Field::Geometry),
                (0x29954, Field::Base),
                (0x2999c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x293d8,
                j: 0x2961c,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0x29408, Field::Contribution),
                    (0x29444, Field::Base),
                    (0x29474, Field::Geometry),
                    (0x29538, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (53, Meaning::Instance)],
            }),
            group: &[24, 25],
        },
        // Triple 9, near: view at table +0x60 (loaded at 0x26408); the root pointer loaded at
        // 0x2a5c4 from header +48. Entered at 0x2a688, the loop head; leaves to 0x2b568.
        // Top-level node test at 0x2a6e0, bottom-level at 0x2ae24: t max v34, origin v25 v26
        // v27, direction v16 v22 v23. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v35 <= t (0x2b088) and t < t max. The body runs from
        // 0x2b108 to the compare at 0x2b34c (v58 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v38 (the instance pointer is s47, a scalar). v30 counts
        // passes from 0 (cap compare at 0x2b48c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x2a688,
            exit: 0x2b568,
            test: 0x2a6e0,
            bottom: Some(0x2ae24),
            ray: [34, 25, 26, 27, 16, 22, 23],
            view: 0x26408,
            roots: &[0x2a5c4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x2b088 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x2b5c4, Field::Contribution),
                (0x2b5e8, Field::Base),
                (0x2b61c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2b108,
                j: 0x2b34c,
                decision: 58,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x2b138, Field::Contribution),
                    (0x2b174, Field::Base),
                    (0x2b1a4, Field::Geometry),
                    (0x2b268, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[28, 29],
        },
        // Triple 9, continuation (the lanes site 27 committed on, from just past its hit; v31
        // and v32 are set to 0 before E): view at table +0x60 (loaded at 0x26408, as site 27);
        // the root pointer loaded at 0x2b6d0. Entered at 0x2b758, the loop head; leaves to
        // 0x2c620. Top-level node test at 0x2b7b0, bottom-level at 0x2bef4: t max v38, origin
        // v36 v34 v13, direction v16 v22 v23. Mask: +48 against 0xe5000000. The cull multiplier
        // is the literal 0: no culling. The instance's flags and the triangle's opaque bit
        // route a candidate to the body (no opacity flag); a commit ends the walk: accept the
        // first hit. A triangle is taken at v35 <= t (0x2c158) and t < t max. The body runs
        // from 0x2c1d8 to the compare at 0x2c40c (v62 all ones commits); it reads the
        // candidate's t v59 and triangle pointer v43 (the instance pointer is s54, a scalar).
        // v30 counts passes from 0 (cap compare at 0x2c54c).
        Site {
            entry: 0x2b758,
            exit: 0x2c620,
            test: 0x2b7b0,
            bottom: Some(0x2bef4),
            ray: [38, 36, 34, 13, 16, 22, 23],
            view: 0x26408,
            roots: &[0x2b6d0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 35, test: 0x2c158 },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (38, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x2c1d8,
                j: 0x2c40c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(59, Meaning::T), (43, Meaning::Hit)],
                loads: &[
                    (0x2c1fc, Field::Contribution),
                    (0x2c234, Field::Base),
                    (0x2c264, Field::Geometry),
                    (0x2c328, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[27, 29],
        },
        // Triple 9, far (lanes the near sites left with v31 == 0): view at table +0x20 (loaded
        // at 0x26400); the root pointer loaded at 0x2c694. Entered at 0x2c710, the loop head;
        // leaves to 0x2d650. Top-level node test at 0x2c768, bottom-level at 0x2cec4: t max
        // v34, origin v25 v26 v27, direction v16 v22 v23. Mask: +48 against 0xa0000000. Flags
        // per lane: v35 = 0x204 | v24 (0x2c674), the walk's cull from its bits 4-5 and the
        // opacity cull from v24's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A
        // triangle is taken at v29 <= t (0x2d18c) and t < t max. The body runs from 0x2d1f8 to
        // the compare at 0x2d43c (v60 all ones commits); it reads the candidate's t v55 and
        // triangle pointer v42 (the instance pointer is s52, a scalar). v30 counts passes from
        // 0 (cap compare at 0x2d57c). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x2c710,
            exit: 0x2d650,
            test: 0x2c768,
            bottom: Some(0x2cec4),
            ray: [34, 25, 26, 27, 16, 22, 23],
            view: 0x26400,
            roots: &[0x2c694],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(35),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 29, test: 0x2d18c },
            outputs: &[
                (31, Meaning::Hit),
                (32, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (30, Meaning::Zero),
            ],
            loads: &[
                (0x2d6e0, Field::Contribution),
                (0x2d710, Field::Base),
                (0x2d740, Field::Geometry),
                (0x2d774, Field::Base),
                (0x2d7bc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x2d1f8,
                j: 0x2d43c,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (42, Meaning::Hit)],
                loads: &[
                    (0x2d228, Field::Contribution),
                    (0x2d264, Field::Base),
                    (0x2d294, Field::Geometry),
                    (0x2d358, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[27, 28],
        },
        // Triple 10, near: view at table +0x60 (loaded at 0x26408); the root pointer loaded at
        // 0x2f958 from header +48. Entered at 0x2fa18, the loop head; leaves to 0x308c0.
        // Top-level node test at 0x2fa70, bottom-level at 0x30178: t max v31, origin v15 v19
        // v20, direction v9 v10 v8. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v32 <= t (0x303e8) and t < t max. The body runs from
        // 0x30470 to the compare at 0x306ac (v55 all ones commits); it reads the candidate's t
        // v52 and triangle pointer v35 (the instance pointer is s51, a scalar). v25 counts
        // passes from 0 (cap compare at 0x307ec). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x2fa18,
            exit: 0x308c0,
            test: 0x2fa70,
            bottom: Some(0x30178),
            ray: [31, 15, 19, 20, 9, 10, 8],
            view: 0x26408,
            roots: &[0x2f958],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 32, test: 0x303e8 },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[
                (0x3091c, Field::Contribution),
                (0x30940, Field::Base),
                (0x30974, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x30470,
                j: 0x306ac,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0x304a0, Field::Contribution),
                    (0x304d4, Field::Base),
                    (0x30504, Field::Geometry),
                    (0x305c8, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (28, Meaning::Offset), (29, Meaning::Offset), (51, Meaning::Instance)],
            }),
            group: &[31, 32],
        },
        // Triple 10, continuation (the lanes site 30 committed on, from just past its hit; v28
        // and v29 are set to 0 before E): view at table +0x60 (loaded at 0x26408, as site 30);
        // the root pointer loaded at 0x30a28. Entered at 0x30ab0, the loop head; leaves to
        // 0x31918. Top-level node test at 0x30b08, bottom-level at 0x31210: t max v33, origin
        // v31 v14 v6, direction v9 v10 v8. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v32 <= t (0x31480) and t < t max. The body runs from
        // 0x314e0 to the compare at 0x31714 (v57 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v39 (the instance pointer is s54, a scalar). v25 counts
        // passes from 0 (cap compare at 0x31844).
        Site {
            entry: 0x30ab0,
            exit: 0x31918,
            test: 0x30b08,
            bottom: Some(0x31210),
            ray: [33, 31, 14, 6, 9, 10, 8],
            view: 0x26408,
            roots: &[0x30a28],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 32, test: 0x31480 },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x314e0,
                j: 0x31714,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (39, Meaning::Hit)],
                loads: &[
                    (0x31504, Field::Contribution),
                    (0x3153c, Field::Base),
                    (0x3156c, Field::Geometry),
                    (0x31630, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (54, Meaning::Instance)],
            }),
            group: &[30, 32],
        },
        // Triple 10, far (lanes the near sites left with v28 == 0): view at table +0x20 (loaded
        // at 0x26400); the root pointer loaded at 0x31994. Entered at 0x31a08, the loop head;
        // leaves to 0x328e0. Top-level node test at 0x31a60, bottom-level at 0x32180: t max
        // v31, origin v15 v19 v20, direction v9 v10 v8. Mask: +48 against 0xa0000000. Flags per
        // lane: v14 = 0x204 | v7 (0x31978), the walk's cull from its bits 4-5 and the opacity
        // cull from v7's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v27 <= t (0x32454) and t < t max. The body runs from 0x32498 to the
        // compare at 0x326dc (v55 all ones commits); it reads the candidate's t v51 and
        // triangle pointer v38 (the instance pointer is s52, a scalar). v25 counts passes from
        // 0 (cap compare at 0x3280c). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x31a08,
            exit: 0x328e0,
            test: 0x31a60,
            bottom: Some(0x32180),
            ray: [31, 15, 19, 20, 9, 10, 8],
            view: 0x26400,
            roots: &[0x31994],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(14),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 27, test: 0x32454 },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[
                (0x3295c, Field::Contribution),
                (0x32988, Field::Base),
                (0x329b8, Field::Geometry),
                (0x329e8, Field::Base),
                (0x32a34, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x32498,
                j: 0x326dc,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(51, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x324cc, Field::Contribution),
                    (0x32504, Field::Base),
                    (0x32534, Field::Geometry),
                    (0x325f8, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (52, Meaning::Instance)],
            }),
            group: &[30, 31],
        },
        // Triple 11, near: view at table +0x60 (loaded at 0x26408); the root pointer loaded at
        // 0x335d8 from header +48. Entered at 0x33698, the loop head; leaves to 0x34540.
        // Top-level node test at 0x336f0, bottom-level at 0x33df8: t max v31, origin v15 v19
        // v20, direction v9 v10 v8. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v32 <= t (0x34068) and t < t max. The body runs from
        // 0x340f0 to the compare at 0x3432c (v55 all ones commits); it reads the candidate's t
        // v52 and triangle pointer v35 (the instance pointer is s47, a scalar). v25 counts
        // passes from 0 (cap compare at 0x3446c). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x33698,
            exit: 0x34540,
            test: 0x336f0,
            bottom: Some(0x33df8),
            ray: [31, 15, 19, 20, 9, 10, 8],
            view: 0x26408,
            roots: &[0x335d8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 32, test: 0x34068 },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (14, Meaning::HitKind),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[
                (0x3459c, Field::Contribution),
                (0x345c0, Field::Base),
                (0x345f4, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x340f0,
                j: 0x3432c,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0x34120, Field::Contribution),
                    (0x34154, Field::Base),
                    (0x34184, Field::Geometry),
                    (0x34248, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[34, 35],
        },
        // Triple 11, continuation (the lanes site 33 committed on, from just past its hit; v28
        // and v29 are set to 0 before E): view at table +0x60 (loaded at 0x26408, as site 33);
        // the root pointer loaded at 0x346a8. Entered at 0x34730, the loop head; leaves to
        // 0x35598. Top-level node test at 0x34788, bottom-level at 0x34e90: t max v34, origin
        // v31 v14 v6, direction v9 v10 v8. Mask: +48 against 0xe5000000. The cull multiplier is
        // the literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v32 <= t (0x35100) and t < t max. The body runs from
        // 0x35160 to the compare at 0x35394 (v57 all ones commits); it reads the candidate's t
        // v55 and triangle pointer v39 (the instance pointer is s50, a scalar). v25 counts
        // passes from 0 (cap compare at 0x354c4).
        Site {
            entry: 0x34730,
            exit: 0x35598,
            test: 0x34788,
            bottom: Some(0x34e90),
            ray: [34, 31, 14, 6, 9, 10, 8],
            view: 0x26408,
            roots: &[0x346a8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 32, test: 0x35100 },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (34, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x35160,
                j: 0x35394,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (39, Meaning::Hit)],
                loads: &[
                    (0x35184, Field::Contribution),
                    (0x351bc, Field::Base),
                    (0x351ec, Field::Geometry),
                    (0x352b0, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[33, 35],
        },
        // Triple 11, far (lanes the near sites left with v28 == 0): view at table +0x20 (loaded
        // at 0x26400); the root pointer loaded at 0x35610. Entered at 0x35680, the loop head;
        // leaves to 0x36558. Top-level node test at 0x356d8, bottom-level at 0x35df8: t max
        // v31, origin v15 v19 v20, direction v9 v10 v8. Mask: +48 against 0xa0000000. Flags per
        // lane: v14 = 0x204 | v7 (0x355f4), the walk's cull from its bits 4-5 and the opacity
        // cull from v7's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v27 <= t (0x360cc) and t < t max. The body runs from 0x36110 to the
        // compare at 0x36354 (v55 all ones commits); it reads the candidate's t v51 and
        // triangle pointer v38 (the instance pointer is s46, a scalar). v25 counts passes from
        // 0 (cap compare at 0x36484). After X: the committed instance's +52 and +60 and the
        // triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x35680,
            exit: 0x36558,
            test: 0x356d8,
            bottom: Some(0x35df8),
            ray: [31, 15, 19, 20, 9, 10, 8],
            view: 0x26400,
            roots: &[0x35610],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(14),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 27, test: 0x360cc },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (12, Meaning::BaryI),
                (11, Meaning::BaryJ),
                (25, Meaning::Zero),
            ],
            loads: &[
                (0x365d4, Field::Contribution),
                (0x36600, Field::Base),
                (0x36630, Field::Geometry),
                (0x36660, Field::Base),
                (0x366ac, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x36110,
                j: 0x36354,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(51, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x36144, Field::Contribution),
                    (0x3617c, Field::Base),
                    (0x361ac, Field::Geometry),
                    (0x36270, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[33, 34],
        },
    ],
}
