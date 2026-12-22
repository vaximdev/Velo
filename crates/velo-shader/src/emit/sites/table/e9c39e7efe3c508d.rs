// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// e9c39e7efe3c508d (wave32, 32-bit node tests: the top level walked by the whole wave
// together, the bottom level per lane), the sun shadows (rtdirectionalshadows), the non-tiled form
// of the HQ_Tiled entry (fb51): its walks with their own registers and offsets, but the near
// structure view at table +0x40 (the tiled forms read +0x60) and fewer sections. Two sections,
// each of two triples, with the two structure views loaded together at the start of each (the far
// view at table +0x20 and the near view at table +0x40: 0x1878/0x1880, 0xc000/0xc008). A triple is
// a near walk of the near view; on the lanes it committed on whose hit is not a front face nearer
// than 0.4 with record bit 13 set, a continuation of the same view from just past the hit; and on
// the lanes still without a hit, a far walk of the view at table +0x20 whose cull and opacity cull
// come per lane from a register. Each walk runs a candidate body for a non-opaque candidate (the
// alpha test: a texel of the material's mask at the hit against a record's threshold) and ends at
// the first commit, opaque or by the body. Each walk counts its passes from 0 and leaves at the
// cap 0xffff; the code after X takes a count past 0xfffe as shadowed. The body's material index
// goes through v_readfirstlane and scalar loads (the instance's node pointer and node offset in
// scalars: `Body::scalars`), so each body runs once per candidate instance (`Range::waterfall`).
// After the near walk the code reads the committed instance's contribution and the triangle's
// geometry; after the far walk the same and the primitive, through registers the three walks of a
// triple all write (each under its own lanes), so those loads take the pointers of whichever walk
// committed. The three walks of a triple form a group (`Site::group`). Nothing after sites 4, 5,
// 10 and 11 reads the hit kind, which they do not list. The far walks' flags register is 0x204
// (ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES) or'd with 32 or 16 and 0x80 or 0 made per lane
// before the walks (v_cndmask_b32 .., 32, 16, then or'd with a v_cndmask_b32 .., 0x80, 0), which
// the walk reads as D3D's cull (bits 4-5) and CULL_NON_OPAQUE.
Entry {
    hash: 0xe9c3_9e7e_fe3c_508d,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Triple 0, near: view at table +0x40 (loaded at 0x1880); the root pointer loaded at
        // 0x1c50 from header +48. Entered at 0x1d18, the loop head; leaves to 0x2bf8. Top-level
        // node test at 0x1d70, bottom-level at 0x24b4: t max v37, origin v28 v29 v30, direction
        // v22 v24 v25. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v38 <= t (0x2718) and t < t max. The body runs from 0x2798 to the compare at
        // 0x29dc (v61 all ones commits); it reads the candidate's t v58 and triangle pointer
        // v41 (the instance pointer is s62, a scalar). v33 counts passes from 0 (cap compare at
        // 0x2b1c). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1d18,
            exit: 0x2bf8,
            test: 0x1d70,
            bottom: Some(0x24b4),
            ray: [37, 28, 29, 30, 22, 24, 25],
            view: 0x1880,
            roots: &[0x1c50],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 38, test: 0x2718 },
            outputs: &[
                (34, Meaning::Hit),
                (35, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (21, Meaning::HitKind),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0x2c54, Field::Contribution),
                (0x2c78, Field::Base),
                (0x2cac, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x2798,
                j: 0x29dc,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (41, Meaning::Hit)],
                loads: &[
                    (0x27c8, Field::Contribution),
                    (0x2804, Field::Base),
                    (0x2834, Field::Geometry),
                    (0x28f8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Triple 0, continuation (the lanes site 0 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1880, as site 0); the root pointer loaded at 0x2d60.
        // Entered at 0x2de8, the loop head; leaves to 0x3cb0. Top-level node test at 0x2e40,
        // bottom-level at 0x3584: t max v40, origin v39 v37 v20, direction v22 v24 v25. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v38 <= t (0x37e8) and t < t max. The body runs from 0x3868 to the compare at 0x3a9c
        // (v65 all ones commits); it reads the candidate's t v62 and triangle pointer v46 (the
        // instance pointer is s65, a scalar). v33 counts passes from 0 (cap compare at 0x3bdc).
        Site {
            entry: 0x2de8,
            exit: 0x3cb0,
            test: 0x2e40,
            bottom: Some(0x3584),
            ray: [40, 39, 37, 20, 22, 24, 25],
            view: 0x1880,
            roots: &[0x2d60],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 38, test: 0x37e8 },
            outputs: &[
                (34, Meaning::Hit),
                (35, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (21, Meaning::HitKind),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x3868,
                j: 0x3a9c,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(62, Meaning::T), (46, Meaning::Hit)],
                loads: &[
                    (0x388c, Field::Contribution),
                    (0x38c4, Field::Base),
                    (0x38f4, Field::Geometry),
                    (0x39b8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (65, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Triple 0, far (lanes the near sites left with v34 == 0): view at table +0x20 (loaded
        // at 0x1878); the root pointer loaded at 0x3d24. Entered at 0x3da0, the loop head;
        // leaves to 0x4ce0. Top-level node test at 0x3df8, bottom-level at 0x4554: t max v37,
        // origin v28 v29 v30, direction v22 v24 v25. Mask: +48 against 0xa0000000. Flags per
        // lane: v38 = 0x204 | v27 (0x3d04), the walk's cull from its bits 4-5 and the opacity
        // cull from v27's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v32 <= t (0x481c) and t < t max. The body runs from 0x4888 to the compare
        // at 0x4acc (v63 all ones commits); it reads the candidate's t v58 and triangle pointer
        // v45 (the instance pointer is s63, a scalar). v33 counts passes from 0 (cap compare at
        // 0x4c0c). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x3da0,
            exit: 0x4ce0,
            test: 0x3df8,
            bottom: Some(0x4554),
            ray: [37, 28, 29, 30, 22, 24, 25],
            view: 0x1878,
            roots: &[0x3d24],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(38),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 32, test: 0x481c },
            outputs: &[
                (34, Meaning::Hit),
                (35, Meaning::Instance),
                (37, Meaning::CommittedTOrEntry),
                (21, Meaning::HitKind),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (33, Meaning::Zero),
            ],
            loads: &[
                (0x4d70, Field::Contribution),
                (0x4da0, Field::Base),
                (0x4dd0, Field::Geometry),
                (0x4e04, Field::Base),
                (0x4e4c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x4888,
                j: 0x4acc,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x48b8, Field::Contribution),
                    (0x48f4, Field::Base),
                    (0x4924, Field::Geometry),
                    (0x49e8, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Triple 1, near: view at table +0x40 (loaded at 0x1880); the root pointer loaded at
        // 0x6e84 from header +48. Entered at 0x6f40, the loop head; leaves to 0x7de8. Top-level
        // node test at 0x6f98, bottom-level at 0x76a0: t max v40, origin v31 v32 v33, direction
        // v23 v28 v29. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v41 <= t (0x7910) and t < t max. The body runs from 0x7998 to the compare at
        // 0x7bd4 (v65 all ones commits); it reads the candidate's t v62 and triangle pointer
        // v45 (the instance pointer is s50, a scalar). v34 counts passes from 0 (cap compare at
        // 0x7d14). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x6f40,
            exit: 0x7de8,
            test: 0x6f98,
            bottom: Some(0x76a0),
            ray: [40, 31, 32, 33, 23, 28, 29],
            view: 0x1880,
            roots: &[0x6e84],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 41, test: 0x7910 },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (21, Meaning::HitKind),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (34, Meaning::Zero),
            ],
            loads: &[
                (0x7e44, Field::Contribution),
                (0x7e68, Field::Base),
                (0x7e9c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x7998,
                j: 0x7bd4,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(62, Meaning::T), (45, Meaning::Hit)],
                loads: &[
                    (0x79c8, Field::Contribution),
                    (0x79fc, Field::Base),
                    (0x7a2c, Field::Geometry),
                    (0x7af0, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Triple 1, continuation (the lanes site 3 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0x1880, as site 3); the root pointer loaded at 0x7f50.
        // Entered at 0x7fd8, the loop head; leaves to 0x8e48. Top-level node test at 0x8030,
        // bottom-level at 0x8740: t max v21, origin v43 v42 v40, direction v23 v28 v29. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v41 <= t (0x89b0) and t < t max. The body runs from 0x8a10 to the compare at 0x8c44
        // (v66 all ones commits); it reads the candidate's t v64 and triangle pointer v49 (the
        // instance pointer is s53, a scalar). v34 counts passes from 0 (cap compare at 0x8d74).
        // Nothing after X reads the hit kind.
        Site {
            entry: 0x7fd8,
            exit: 0x8e48,
            test: 0x8030,
            bottom: Some(0x8740),
            ray: [21, 43, 42, 40, 23, 28, 29],
            view: 0x1880,
            roots: &[0x7f50],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 41, test: 0x89b0 },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (21, Meaning::CommittedTOrEntry),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (34, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x8a10,
                j: 0x8c44,
                decision: 66,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(64, Meaning::T), (49, Meaning::Hit)],
                loads: &[
                    (0x8a34, Field::Contribution),
                    (0x8a6c, Field::Base),
                    (0x8a9c, Field::Geometry),
                    (0x8b60, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (53, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Triple 1, far (lanes the near sites left with v37 == 0): view at table +0x20 (loaded
        // at 0x1878); the root pointer loaded at 0x8ec0. Entered at 0x8f30, the loop head;
        // leaves to 0x9e08. Top-level node test at 0x8f88, bottom-level at 0x96a8: t max v40,
        // origin v31 v32 v33, direction v23 v28 v29. Mask: +48 against 0xa0000000. Flags per
        // lane: v21 = 0x204 | v30 (0x8ea4), the walk's cull from its bits 4-5 and the opacity
        // cull from v30's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v36 <= t (0x997c) and t < t max. The body runs from 0x99c0 to the compare
        // at 0x9c04 (v65 all ones commits); it reads the candidate's t v61 and triangle pointer
        // v48 (the instance pointer is s49, a scalar). v34 counts passes from 0 (cap compare at
        // 0x9d34). Nothing after X reads the hit kind. After X: the committed instance's +52
        // and +60 and the triangle's +48, then +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0x8f30,
            exit: 0x9e08,
            test: 0x8f88,
            bottom: Some(0x96a8),
            ray: [40, 31, 32, 33, 23, 28, 29],
            view: 0x1878,
            roots: &[0x8ec0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(21),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 36, test: 0x997c },
            outputs: &[
                (37, Meaning::Hit),
                (38, Meaning::Instance),
                (40, Meaning::CommittedTOrEntry),
                (19, Meaning::BaryI),
                (18, Meaning::BaryJ),
                (34, Meaning::Zero),
            ],
            loads: &[
                (0x9e80, Field::Contribution),
                (0x9eb0, Field::Base),
                (0x9ee0, Field::Geometry),
                (0x9f14, Field::Base),
                (0x9f5c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x99c0,
                j: 0x9c04,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (48, Meaning::Hit)],
                loads: &[
                    (0x99f4, Field::Contribution),
                    (0x9a2c, Field::Base),
                    (0x9a5c, Field::Geometry),
                    (0x9b20, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (49, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Triple 2, near: view at table +0x40 (loaded at 0xc008); the root pointer loaded at
        // 0xc3d8 from header +48. Entered at 0xc4a0, the loop head; leaves to 0xd398. Top-level
        // node test at 0xc4f8, bottom-level at 0xcc4c: t max v31, origin v22 v23 v24, direction
        // v16 v18 v19. Mask: +48 against 0xe5000000. The cull multiplier is the literal 0: no
        // culling. The instance's flags and the triangle's opaque bit route a candidate to the
        // body (no opacity flag); a commit ends the walk: accept the first hit. A triangle is
        // taken at v32 <= t (0xceb0) and t < t max. The body runs from 0xcf30 to the compare at
        // 0xd174 (v55 all ones commits); it reads the candidate's t v52 and triangle pointer
        // v35 (the instance pointer is s62, a scalar). v27 counts passes from 0 (cap compare at
        // 0xd2b4). After X: the committed instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0xc4a0,
            exit: 0xd398,
            test: 0xc4f8,
            bottom: Some(0xcc4c),
            ray: [31, 22, 23, 24, 16, 18, 19],
            view: 0xc008,
            roots: &[0xc3d8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 32, test: 0xceb0 },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (15, Meaning::HitKind),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[
                (0xd3f4, Field::Contribution),
                (0xd418, Field::Base),
                (0xd44c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0xcf30,
                j: 0xd174,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0xcf60, Field::Contribution),
                    (0xcf9c, Field::Base),
                    (0xcfcc, Field::Geometry),
                    (0xd090, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Triple 2, continuation (the lanes site 6 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0xc008, as site 6); the root pointer loaded at 0xd500.
        // Entered at 0xd588, the loop head; leaves to 0xe450. Top-level node test at 0xd5e0,
        // bottom-level at 0xdd24: t max v33, origin v34 v31 v14, direction v16 v18 v19. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v32 <= t (0xdf88) and t < t max. The body runs from 0xe008 to the compare at 0xe23c
        // (v59 all ones commits); it reads the candidate's t v56 and triangle pointer v40 (the
        // instance pointer is s61, a scalar). v27 counts passes from 0 (cap compare at 0xe37c).
        Site {
            entry: 0xd588,
            exit: 0xe450,
            test: 0xd5e0,
            bottom: Some(0xdd24),
            ray: [33, 34, 31, 14, 16, 18, 19],
            view: 0xc008,
            roots: &[0xd500],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 32, test: 0xdf88 },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (33, Meaning::CommittedTOrEntry),
                (15, Meaning::HitKind),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0xe008,
                j: 0xe23c,
                decision: 59,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(56, Meaning::T), (40, Meaning::Hit)],
                loads: &[
                    (0xe02c, Field::Contribution),
                    (0xe064, Field::Base),
                    (0xe094, Field::Geometry),
                    (0xe158, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (61, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Triple 2, far (lanes the near sites left with v28 == 0): view at table +0x20 (loaded
        // at 0xc000); the root pointer loaded at 0xe4c4. Entered at 0xe540, the loop head;
        // leaves to 0xf490. Top-level node test at 0xe598, bottom-level at 0xed04: t max v31,
        // origin v22 v23 v24, direction v16 v18 v19. Mask: +48 against 0xa0000000. Flags per
        // lane: v32 = 0x204 | v21 (0xe4a4), the walk's cull from its bits 4-5 and the opacity
        // cull from v21's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v26 <= t (0xefcc) and t < t max. The body runs from 0xf038 to the compare
        // at 0xf27c (v57 all ones commits); it reads the candidate's t v52 and triangle pointer
        // v39 (the instance pointer is s62, a scalar). v27 counts passes from 0 (cap compare at
        // 0xf3bc). After X: the committed instance's +52 and +60 and the triangle's +48, then
        // +60 again and +52 or +56 by the pointer's kind.
        Site {
            entry: 0xe540,
            exit: 0xf490,
            test: 0xe598,
            bottom: Some(0xed04),
            ray: [31, 22, 23, 24, 16, 18, 19],
            view: 0xc000,
            roots: &[0xe4c4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(32),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 26, test: 0xefcc },
            outputs: &[
                (28, Meaning::Hit),
                (29, Meaning::Instance),
                (31, Meaning::CommittedTOrEntry),
                (15, Meaning::HitKind),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (27, Meaning::Zero),
            ],
            loads: &[
                (0xf520, Field::Contribution),
                (0xf550, Field::Base),
                (0xf580, Field::Geometry),
                (0xf5b4, Field::Base),
                (0xf5fc, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xf038,
                j: 0xf27c,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (39, Meaning::Hit)],
                loads: &[
                    (0xf068, Field::Contribution),
                    (0xf0a4, Field::Base),
                    (0xf0d4, Field::Geometry),
                    (0xf198, Field::InstanceId),
                ],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Triple 3, near: view at table +0x40 (loaded at 0xc008); the root pointer loaded at
        // 0x11628 from header +48. Entered at 0x116e0, the loop head; leaves to 0x12598.
        // Top-level node test at 0x11738, bottom-level at 0x11e50: t max v30, origin v7 v22
        // v23, direction v8 v9 v17. Mask: +48 against 0xe5000000. The cull multiplier is the
        // literal 0: no culling. The instance's flags and the triangle's opaque bit route a
        // candidate to the body (no opacity flag); a commit ends the walk: accept the first
        // hit. A triangle is taken at v31 <= t (0x120c0) and t < t max. The body runs from
        // 0x12148 to the compare at 0x12384 (v55 all ones commits); it reads the candidate's t
        // v52 and triangle pointer v35 (the instance pointer is s45, a scalar). v24 counts
        // passes from 0 (cap compare at 0x124c4). After X: the committed instance's +52 and +60
        // and the triangle's +48.
        Site {
            entry: 0x116e0,
            exit: 0x12598,
            test: 0x11738,
            bottom: Some(0x11e50),
            ray: [30, 7, 22, 23, 8, 9, 17],
            view: 0xc008,
            roots: &[0x11628],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 31, test: 0x120c0 },
            outputs: &[
                (27, Meaning::Hit),
                (28, Meaning::Instance),
                (30, Meaning::CommittedTOrEntry),
                (15, Meaning::HitKind),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (24, Meaning::Zero),
            ],
            loads: &[
                (0x125f4, Field::Contribution),
                (0x12618, Field::Base),
                (0x1264c, Field::Geometry),
            ],
            body: Some(Body {
                c: 0x12148,
                j: 0x12384,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(52, Meaning::T), (35, Meaning::Hit)],
                loads: &[
                    (0x12178, Field::Contribution),
                    (0x121ac, Field::Base),
                    (0x121dc, Field::Geometry),
                    (0x122a0, Field::InstanceId),
                ],
                scalars: &[(8, Meaning::Offset), (26, Meaning::Offset), (27, Meaning::Offset), (45, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Triple 3, continuation (the lanes site 9 committed on, from just past its hit): view
        // at table +0x40 (loaded at 0xc008, as site 9); the root pointer loaded at 0x12700.
        // Entered at 0x12788, the loop head; leaves to 0x135f0. Top-level node test at 0x127e0,
        // bottom-level at 0x12ee8: t max v15, origin v33 v32 v30, direction v8 v9 v17. Mask:
        // +48 against 0xe5000000. The cull multiplier is the literal 0: no culling. The
        // instance's flags and the triangle's opaque bit route a candidate to the body (no
        // opacity flag); a commit ends the walk: accept the first hit. A triangle is taken at
        // v31 <= t (0x13158) and t < t max. The body runs from 0x131b8 to the compare at
        // 0x133ec (v57 all ones commits); it reads the candidate's t v55 and triangle pointer
        // v39 (the instance pointer is s48, a scalar). v24 counts passes from 0 (cap compare at
        // 0x1351c). Nothing after X reads the hit kind.
        Site {
            entry: 0x12788,
            exit: 0x135f0,
            test: 0x127e0,
            bottom: Some(0x12ee8),
            ray: [15, 33, 32, 30, 8, 9, 17],
            view: 0xc008,
            roots: &[0x12700],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 31, test: 0x13158 },
            outputs: &[
                (27, Meaning::Hit),
                (28, Meaning::Instance),
                (15, Meaning::CommittedTOrEntry),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (24, Meaning::Zero),
            ],
            loads: &[],
            body: Some(Body {
                c: 0x131b8,
                j: 0x133ec,
                decision: 57,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(55, Meaning::T), (39, Meaning::Hit)],
                loads: &[
                    (0x131dc, Field::Contribution),
                    (0x13214, Field::Base),
                    (0x13244, Field::Geometry),
                    (0x13308, Field::InstanceId),
                ],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (48, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Triple 3, far (lanes the near sites left with v27 == 0): view at table +0x20 (loaded
        // at 0xc000); the root pointer loaded at 0x13668. Entered at 0x136d8, the loop head;
        // leaves to 0x145c0. Top-level node test at 0x13730, bottom-level at 0x13e60: t max
        // v30, origin v7 v22 v23, direction v8 v9 v17. Mask: +48 against 0xa0000000. Flags per
        // lane: v15 = 0x204 | v6 (0x1364c), the walk's cull from its bits 4-5 and the opacity
        // cull from v6's 0x40/0x80, as D3D's; allocateRayQuery keeps accept-first. A triangle
        // is taken at v26 <= t (0x14134) and t < t max. The body runs from 0x14178 to the
        // compare at 0x143bc (v55 all ones commits); it reads the candidate's t v51 and
        // triangle pointer v38 (the instance pointer is s44, a scalar). v24 counts passes from
        // 0 (cap compare at 0x144ec). Nothing after X reads the hit kind. After X: the
        // committed instance's +52 and +60 and the triangle's +48, then +60 again and +52 or
        // +56 by the pointer's kind.
        Site {
            entry: 0x136d8,
            exit: 0x145c0,
            test: 0x13730,
            bottom: Some(0x13e60),
            ray: [30, 7, 22, 23, 8, 9, 17],
            view: 0xc000,
            roots: &[0x13668],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(15),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 26, test: 0x14134 },
            outputs: &[
                (27, Meaning::Hit),
                (28, Meaning::Instance),
                (30, Meaning::CommittedTOrEntry),
                (11, Meaning::BaryI),
                (10, Meaning::BaryJ),
                (24, Meaning::Zero),
            ],
            loads: &[
                (0x1463c, Field::Contribution),
                (0x14668, Field::Base),
                (0x14698, Field::Geometry),
                (0x146c8, Field::Base),
                (0x14714, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x14178,
                j: 0x143bc,
                decision: 55,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(51, Meaning::T), (38, Meaning::Hit)],
                loads: &[
                    (0x141ac, Field::Contribution),
                    (0x141e4, Field::Base),
                    (0x14214, Field::Geometry),
                    (0x142d8, Field::InstanceId),
                ],
                scalars: &[(26, Meaning::Offset), (27, Meaning::Offset), (44, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
    ],
}
