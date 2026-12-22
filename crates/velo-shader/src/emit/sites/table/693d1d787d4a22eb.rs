// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 693d1d787d4a22eb (wave32, 32-bit node tests: the top level
// walked by the whole wave together, the bottom level per lane), the sun's shadow mask. Six
// triples of walks (sites 3k, 3k + 1, 3k + 2), the same code with other registers per
// triple (triples 1 to 4 one allocation, 5 and 6 another): a near query of the view at
// table +0x60 (mask 0xe5, no culling); a continuation of it from just past the hit, on the
// lanes whose hit the code after it rejects (no hit kind kept); and, on the lanes neither
// hit, a far query of the view at table +0x20 (mask 0xa0) whose cull and non-opaque bits
// are per lane (0x204 | 16 or 32 | 0x80 or 0, made before E). Each walk is accept-first
// with an alpha-test candidate body: for a non-opaque candidate it reads the instance's
// +52, +60 and +48 and the triangle's +48, a record of the title buffer at table +0x100
// and, for an alpha-tested record, samples the material's texture at the hit and commits
// where the alpha passes the record's cut-off (the decision all ones). Opacity comes from
// the instance's flags and the triangle's bit 0 (no opacity flag). The three walks of a
// triple write the same committed registers; after the far walk the code reads the
// committed instance's +52, +60 and the triangle's +48 and +52 or +56 through whichever
// walk's pointers the lane holds, after the near walk the same but the primitive.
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
    hash: 0x693d_1d78_7d4a_22eb,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, triple 1: near. View at table +0x60 (s[16:19], loaded at 0x1d68); the root
        // pointer loaded at 0x1e20. Entered at 0x1ea0 (the loop head, after the s_nop before it); leaves to 0x2d48.
        // Top-level node test at 0x1ef8, bottom-level at 0x2600. Instance mask: +48 against 0xe5000000
        // (0x20f4): 0xe5. A triangle is taken at v48 <= t (0x2870) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x28f8 to J 0x2b2c (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v69, triangle pointer v52.
        Site {
            entry: 0x1ea0,
            exit: 0x2d48,
            test: 0x1ef8,
            bottom: Some(0x2600),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0x1d68,
            roots: &[0x1e20],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x2870 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry), (49, Meaning::HitKind)],
            loads: &[(0x2da4, Field::Contribution), (0x2dc8, Field::Base), (0x2dfc, Field::Geometry)],
            body: Some(Body {
                c: 0x28f8,
                j: 0x2b2c,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (52, Meaning::Hit)],
                loads: &[(0x2928, Field::Contribution), (0x295c, Field::Base), (0x298c, Field::Geometry), (0x2a50, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Site 1, triple 1: near continuation. View at table +0x60 (s[16:19], loaded at 0x1d68); the root
        // pointer loaded at 0x2eb0. Entered at 0x2f38 (the loop head, after the s_nop before it); leaves to 0x3dc0.
        // Top-level node test at 0x2f90, bottom-level at 0x36cc. Instance mask: +48 against 0xe5000000
        // (0x3184): 0xe5. A triangle is taken at v48 <= t (0x3930) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x3990 to J 0x3bbc (v73 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v71, triangle pointer v56.
        Site {
            entry: 0x2f38,
            exit: 0x3dc0,
            test: 0x2f90,
            bottom: Some(0x36cc),
            ray: [49, 50, 47, 34, 31, 32, 33],
            view: 0x1d68,
            roots: &[0x2eb0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x3930 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (49, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x3990,
                j: 0x3bbc,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(71, Meaning::T), (56, Meaning::Hit)],
                loads: &[(0x39b4, Field::Contribution), (0x39ec, Field::Base), (0x3a1c, Field::Geometry), (0x3ae0, Field::InstanceId)],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Site 2, triple 1: far. View at table +0x20 (s[16:19], loaded at 0x3dec); the root
        // pointer loaded at 0x3e3c. Entered at 0x3eb8 (the loop head, after the s_nop before it); leaves to 0x4d88.
        // Top-level node test at 0x3f10, bottom-level at 0x4630. Instance mask: +48 against 0xa0000000
        // (0x410c): 0xa0. A triangle is taken at v41 <= t (0x4904) and t < t max.
        // Flags per lane: v48 = 0x204 | v35 (0x3e08), v35 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x4948 to J 0x4b84 (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v68, triangle pointer v55.
        Site {
            entry: 0x3eb8,
            exit: 0x4d88,
            test: 0x3f10,
            bottom: Some(0x4630),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0x3dec,
            roots: &[0x3e3c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 41, test: 0x4904 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry)],
            loads: &[(0x4e1c, Field::Contribution), (0x4e48, Field::Base), (0x4e78, Field::Geometry), (0x4ea8, Field::Base), (0x4ef4, Field::Primitive)],
            body: Some(Body {
                c: 0x4948,
                j: 0x4b84,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[(0x497c, Field::Contribution), (0x49b4, Field::Base), (0x49e4, Field::Geometry), (0x4aa8, Field::InstanceId)],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Site 3, triple 2: near. View at table +0x60 (s[28:31], loaded at 0x5a74); the root
        // pointer loaded at 0x5b24. Entered at 0x5bc0 (the loop head, after the s_nop before it); leaves to 0x6a48.
        // Top-level node test at 0x5c18, bottom-level at 0x6330. Instance mask: +48 against 0xe5000000
        // (0x5e14): 0xe5. A triangle is taken at v48 <= t (0x65a0) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x6628 to J 0x6824 (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v69, triangle pointer v52.
        Site {
            entry: 0x5bc0,
            exit: 0x6a48,
            test: 0x5c18,
            bottom: Some(0x6330),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0x5a74,
            roots: &[0x5b24],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x65a0 },
            outputs: &[(39, Meaning::BaryI), (40, Meaning::BaryJ), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry), (49, Meaning::HitKind)],
            loads: &[(0x6aa4, Field::Contribution), (0x6ac8, Field::Base), (0x6afc, Field::Geometry)],
            body: Some(Body {
                c: 0x6628,
                j: 0x6824,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (52, Meaning::Hit)],
                loads: &[(0x6658, Field::Contribution), (0x668c, Field::Base), (0x66bc, Field::Geometry), (0x6750, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (70, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Site 4, triple 2: near continuation. View at table +0x60 (s[28:31], loaded at 0x5a74); the root
        // pointer loaded at 0x6ba4. Entered at 0x6c28 (the loop head, after the s_nop before it); leaves to 0x7a88.
        // Top-level node test at 0x6c80, bottom-level at 0x73bc. Instance mask: +48 against 0xe5000000
        // (0x6e74): 0xe5. A triangle is taken at v48 <= t (0x7620) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x7680 to J 0x7884 (v73 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v71, triangle pointer v56.
        Site {
            entry: 0x6c28,
            exit: 0x7a88,
            test: 0x6c80,
            bottom: Some(0x73bc),
            ray: [49, 50, 47, 34, 31, 32, 33],
            view: 0x5a74,
            roots: &[0x6ba4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x7620 },
            outputs: &[(39, Meaning::BaryI), (40, Meaning::BaryJ), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (49, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x7680,
                j: 0x7884,
                decision: 73,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(71, Meaning::T), (56, Meaning::Hit)],
                loads: &[(0x76a4, Field::Contribution), (0x76dc, Field::Base), (0x770c, Field::Geometry), (0x77a0, Field::InstanceId)],
                scalars: &[(34, Meaning::Offset), (35, Meaning::Offset), (78, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Site 5, triple 2: far. View at table +0x20 (s[28:31], loaded at 0x7ab4); the root
        // pointer loaded at 0x7b04. Entered at 0x7b80 (the loop head, after the s_nop before it); leaves to 0x8a60.
        // Top-level node test at 0x7bd8, bottom-level at 0x833c. Instance mask: +48 against 0xa0000000
        // (0x7dcc): 0xa0. A triangle is taken at v41 <= t (0x8604) and t < t max.
        // Flags per lane: v48 = 0x204 | v35 (0x7ad0), v35 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x8648 to J 0x885c (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v68, triangle pointer v55.
        Site {
            entry: 0x7b80,
            exit: 0x8a60,
            test: 0x7bd8,
            bottom: Some(0x833c),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0x7ab4,
            roots: &[0x7b04],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 41, test: 0x8604 },
            outputs: &[(39, Meaning::BaryI), (40, Meaning::BaryJ), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry)],
            loads: &[(0x8af4, Field::Contribution), (0x8b20, Field::Base), (0x8b50, Field::Geometry), (0x8b80, Field::Base), (0x8bcc, Field::Primitive)],
            body: Some(Body {
                c: 0x8648,
                j: 0x885c,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[(0x867c, Field::Contribution), (0x86b4, Field::Base), (0x86e4, Field::Geometry), (0x8778, Field::InstanceId)],
                scalars: &[(36, Meaning::Offset), (37, Meaning::Offset), (72, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Site 6, triple 3: near. View at table +0x60 (s[16:19], loaded at 0xd024); the root
        // pointer loaded at 0xd0dc. Entered at 0xd158 (the loop head, after the s_nop before it); leaves to 0xe000.
        // Top-level node test at 0xd1b0, bottom-level at 0xd8b8. Instance mask: +48 against 0xe5000000
        // (0xd3ac): 0xe5. A triangle is taken at v48 <= t (0xdb28) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0xdbb0 to J 0xdde4 (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v69, triangle pointer v52.
        Site {
            entry: 0xd158,
            exit: 0xe000,
            test: 0xd1b0,
            bottom: Some(0xd8b8),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0xd024,
            roots: &[0xd0dc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0xdb28 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry), (49, Meaning::HitKind)],
            loads: &[(0xe05c, Field::Contribution), (0xe080, Field::Base), (0xe0b4, Field::Geometry)],
            body: Some(Body {
                c: 0xdbb0,
                j: 0xdde4,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (52, Meaning::Hit)],
                loads: &[(0xdbe0, Field::Contribution), (0xdc14, Field::Base), (0xdc44, Field::Geometry), (0xdd08, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Site 7, triple 3: near continuation. View at table +0x60 (s[16:19], loaded at 0xd024); the root
        // pointer loaded at 0xe168. Entered at 0xe1f0 (the loop head, after the s_nop before it); leaves to 0xf078.
        // Top-level node test at 0xe248, bottom-level at 0xe984. Instance mask: +48 against 0xe5000000
        // (0xe43c): 0xe5. A triangle is taken at v48 <= t (0xebe8) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0xec48 to J 0xee74 (v74 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v72, triangle pointer v56.
        Site {
            entry: 0xe1f0,
            exit: 0xf078,
            test: 0xe248,
            bottom: Some(0xe984),
            ray: [50, 49, 47, 34, 31, 32, 33],
            view: 0xd024,
            roots: &[0xe168],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0xebe8 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (50, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0xec48,
                j: 0xee74,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[(0xec6c, Field::Contribution), (0xeca4, Field::Base), (0xecd4, Field::Geometry), (0xed98, Field::InstanceId)],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Site 8, triple 3: far. View at table +0x20 (s[16:19], loaded at 0xf0a4); the root
        // pointer loaded at 0xf0f4. Entered at 0xf170 (the loop head, after the s_nop before it); leaves to 0x10040.
        // Top-level node test at 0xf1c8, bottom-level at 0xf8e8. Instance mask: +48 against 0xa0000000
        // (0xf3c4): 0xa0. A triangle is taken at v41 <= t (0xfbbc) and t < t max.
        // Flags per lane: v48 = 0x204 | v35 (0xf0c0), v35 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0xfc00 to J 0xfe3c (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v68, triangle pointer v55.
        Site {
            entry: 0xf170,
            exit: 0x10040,
            test: 0xf1c8,
            bottom: Some(0xf8e8),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0xf0a4,
            roots: &[0xf0f4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 41, test: 0xfbbc },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry)],
            loads: &[(0x100d4, Field::Contribution), (0x10100, Field::Base), (0x10130, Field::Geometry), (0x10160, Field::Base), (0x101ac, Field::Primitive)],
            body: Some(Body {
                c: 0xfc00,
                j: 0xfe3c,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[(0xfc34, Field::Contribution), (0xfc6c, Field::Base), (0xfc9c, Field::Geometry), (0xfd60, Field::InstanceId)],
                scalars: &[(28, Meaning::Offset), (29, Meaning::Offset), (44, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Site 9, triple 4: near. View at table +0x60 (s[16:19], loaded at 0x10d24); the root
        // pointer loaded at 0x10ddc. Entered at 0x10e58 (the loop head, after the s_nop before it); leaves to 0x11d00.
        // Top-level node test at 0x10eb0, bottom-level at 0x115b8. Instance mask: +48 against 0xe5000000
        // (0x110ac): 0xe5. A triangle is taken at v48 <= t (0x11828) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x118b0 to J 0x11ae4 (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v69, triangle pointer v52.
        Site {
            entry: 0x10e58,
            exit: 0x11d00,
            test: 0x10eb0,
            bottom: Some(0x115b8),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0x10d24,
            roots: &[0x10ddc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x11828 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry), (49, Meaning::HitKind)],
            loads: &[(0x11d5c, Field::Contribution), (0x11d80, Field::Base), (0x11db4, Field::Geometry)],
            body: Some(Body {
                c: 0x118b0,
                j: 0x11ae4,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (52, Meaning::Hit)],
                loads: &[(0x118e0, Field::Contribution), (0x11914, Field::Base), (0x11944, Field::Geometry), (0x11a08, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Site 10, triple 4: near continuation. View at table +0x60 (s[16:19], loaded at 0x10d24); the root
        // pointer loaded at 0x11e68. Entered at 0x11ef0 (the loop head, after the s_nop before it); leaves to 0x12d78.
        // Top-level node test at 0x11f48, bottom-level at 0x12684. Instance mask: +48 against 0xe5000000
        // (0x1213c): 0xe5. A triangle is taken at v48 <= t (0x128e8) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x12948 to J 0x12b74 (v74 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v72, triangle pointer v56.
        Site {
            entry: 0x11ef0,
            exit: 0x12d78,
            test: 0x11f48,
            bottom: Some(0x12684),
            ray: [50, 49, 47, 34, 31, 32, 33],
            view: 0x10d24,
            roots: &[0x11e68],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 48, test: 0x128e8 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (50, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x12948,
                j: 0x12b74,
                decision: 74,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(72, Meaning::T), (56, Meaning::Hit)],
                loads: &[(0x1296c, Field::Contribution), (0x129a4, Field::Base), (0x129d4, Field::Geometry), (0x12a98, Field::InstanceId)],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Site 11, triple 4: far. View at table +0x20 (s[16:19], loaded at 0x12da4); the root
        // pointer loaded at 0x12df4. Entered at 0x12e70 (the loop head, after the s_nop before it); leaves to 0x13d68.
        // Top-level node test at 0x12ec8, bottom-level at 0x1361c. Instance mask: +48 against 0xa0000000
        // (0x130bc): 0xa0. A triangle is taken at v41 <= t (0x138e4) and t < t max.
        // Flags per lane: v48 = 0x204 | v35 (0x12dc0), v35 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x13928 to J 0x13b64 (v72 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v68, triangle pointer v55.
        Site {
            entry: 0x12e70,
            exit: 0x13d68,
            test: 0x12ec8,
            bottom: Some(0x1361c),
            ray: [47, 36, 37, 38, 31, 32, 33],
            view: 0x12da4,
            roots: &[0x12df4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(48),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 41, test: 0x138e4 },
            outputs: &[(39, Meaning::BaryJ), (40, Meaning::BaryI), (43, Meaning::Zero), (44, Meaning::Hit), (45, Meaning::Instance), (47, Meaning::CommittedTOrEntry)],
            loads: &[(0x13dfc, Field::Contribution), (0x13e28, Field::Base), (0x13e58, Field::Geometry), (0x13e88, Field::Base), (0x13ed4, Field::Primitive)],
            body: Some(Body {
                c: 0x13928,
                j: 0x13b64,
                decision: 72,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(68, Meaning::T), (55, Meaning::Hit)],
                loads: &[(0x1395c, Field::Contribution), (0x13994, Field::Base), (0x139c4, Field::Geometry), (0x13a88, Field::InstanceId)],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (44, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
        // Site 12, triple 5: near. View at table +0x60 (s[28:31], loaded at 0x182c8); the root
        // pointer loaded at 0x18378. Entered at 0x18408 (the loop head, after the s_nop before it); leaves to 0x19280.
        // Top-level node test at 0x18460, bottom-level at 0x18b68. Instance mask: +48 against 0xe5000000
        // (0x1865c): 0xe5. A triangle is taken at v37 <= t (0x18dd8) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x18e60 to J 0x19064 (v61 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v58, triangle pointer v41.
        Site {
            entry: 0x18408,
            exit: 0x19280,
            test: 0x18460,
            bottom: Some(0x18b68),
            ray: [36, 25, 26, 27, 20, 21, 22],
            view: 0x182c8,
            roots: &[0x18378],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x18dd8 },
            outputs: &[(28, Meaning::BaryI), (29, Meaning::BaryJ), (32, Meaning::Zero), (33, Meaning::Hit), (34, Meaning::Instance), (36, Meaning::CommittedTOrEntry), (38, Meaning::HitKind)],
            loads: &[(0x192dc, Field::Contribution), (0x19300, Field::Base), (0x19334, Field::Geometry)],
            body: Some(Body {
                c: 0x18e60,
                j: 0x19064,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (41, Meaning::Hit)],
                loads: &[(0x18e90, Field::Contribution), (0x18ec4, Field::Base), (0x18ef4, Field::Geometry), (0x18f88, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[13, 14],
        },
        // Site 13, triple 5: near continuation. View at table +0x60 (s[28:31], loaded at 0x182c8); the root
        // pointer loaded at 0x193dc. Entered at 0x19460 (the loop head, after the s_nop before it); leaves to 0x1a2c0.
        // Top-level node test at 0x194b8, bottom-level at 0x19bf4. Instance mask: +48 against 0xe5000000
        // (0x196ac): 0xe5. A triangle is taken at v37 <= t (0x19e58) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x19eb8 to J 0x1a0bc (v63 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v61, triangle pointer v45.
        Site {
            entry: 0x19460,
            exit: 0x1a2c0,
            test: 0x194b8,
            bottom: Some(0x19bf4),
            ray: [38, 39, 36, 23, 20, 21, 22],
            view: 0x182c8,
            roots: &[0x193dc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x19e58 },
            outputs: &[(28, Meaning::BaryI), (29, Meaning::BaryJ), (32, Meaning::Zero), (33, Meaning::Hit), (34, Meaning::Instance), (38, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x19eb8,
                j: 0x1a0bc,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (45, Meaning::Hit)],
                loads: &[(0x19edc, Field::Contribution), (0x19f14, Field::Base), (0x19f44, Field::Geometry), (0x19fd8, Field::InstanceId)],
                scalars: &[(34, Meaning::Offset), (35, Meaning::Offset), (67, Meaning::Instance)],
            }),
            group: &[12, 14],
        },
        // Site 14, triple 5: far. View at table +0x20 (s[28:31], loaded at 0x1a2ec); the root
        // pointer loaded at 0x1a33c. Entered at 0x1a3b8 (the loop head, after the s_nop before it); leaves to 0x1b288.
        // Top-level node test at 0x1a410, bottom-level at 0x1ab64. Instance mask: +48 against 0xa0000000
        // (0x1a604): 0xa0. A triangle is taken at v30 <= t (0x1ae2c) and t < t max.
        // Flags per lane: v37 = 0x204 | v24 (0x1a308), v24 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x1ae70 to J 0x1b084 (v61 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v57, triangle pointer v44.
        Site {
            entry: 0x1a3b8,
            exit: 0x1b288,
            test: 0x1a410,
            bottom: Some(0x1ab64),
            ray: [36, 25, 26, 27, 20, 21, 22],
            view: 0x1a2ec,
            roots: &[0x1a33c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(37),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 30, test: 0x1ae2c },
            outputs: &[(28, Meaning::BaryI), (29, Meaning::BaryJ), (32, Meaning::Zero), (33, Meaning::Hit), (34, Meaning::Instance), (36, Meaning::CommittedTOrEntry)],
            loads: &[(0x1b31c, Field::Contribution), (0x1b348, Field::Base), (0x1b378, Field::Geometry), (0x1b3a8, Field::Base), (0x1b3f4, Field::Primitive)],
            body: Some(Body {
                c: 0x1ae70,
                j: 0x1b084,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (44, Meaning::Hit)],
                loads: &[(0x1aea4, Field::Contribution), (0x1aedc, Field::Base), (0x1af0c, Field::Geometry), (0x1afa0, Field::InstanceId)],
                scalars: &[(36, Meaning::Offset), (37, Meaning::Offset), (65, Meaning::Instance)],
            }),
            group: &[12, 13],
        },
        // Site 15, triple 6: near. View at table +0x60 (s[28:31], loaded at 0x1bf5c); the root
        // pointer loaded at 0x1c00c. Entered at 0x1c0a8 (the loop head, after the s_nop before it); leaves to 0x1cf18.
        // Top-level node test at 0x1c100, bottom-level at 0x1c808. Instance mask: +48 against 0xe5000000
        // (0x1c2fc): 0xe5. A triangle is taken at v37 <= t (0x1ca78) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x1cb00 to J 0x1ccfc (v61 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v58, triangle pointer v41.
        Site {
            entry: 0x1c0a8,
            exit: 0x1cf18,
            test: 0x1c100,
            bottom: Some(0x1c808),
            ray: [36, 25, 26, 27, 20, 21, 22],
            view: 0x1bf5c,
            roots: &[0x1c00c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x1ca78 },
            outputs: &[(28, Meaning::BaryJ), (29, Meaning::BaryI), (32, Meaning::Zero), (33, Meaning::Hit), (34, Meaning::Instance), (36, Meaning::CommittedTOrEntry), (38, Meaning::HitKind)],
            loads: &[(0x1cf74, Field::Contribution), (0x1cf98, Field::Base), (0x1cfcc, Field::Geometry)],
            body: Some(Body {
                c: 0x1cb00,
                j: 0x1ccfc,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (41, Meaning::Hit)],
                loads: &[(0x1cb30, Field::Contribution), (0x1cb64, Field::Base), (0x1cb94, Field::Geometry), (0x1cc28, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[16, 17],
        },
        // Site 16, triple 6: near continuation. View at table +0x60 (s[28:31], loaded at 0x1bf5c); the root
        // pointer loaded at 0x1d074. Entered at 0x1d0f8 (the loop head, after the s_nop before it); leaves to 0x1df58.
        // Top-level node test at 0x1d150, bottom-level at 0x1d88c. Instance mask: +48 against 0xe5000000
        // (0x1d344): 0xe5. A triangle is taken at v37 <= t (0x1daf0) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x1db50 to J 0x1dd54 (v63 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v61, triangle pointer v45.
        Site {
            entry: 0x1d0f8,
            exit: 0x1df58,
            test: 0x1d150,
            bottom: Some(0x1d88c),
            ray: [40, 38, 36, 23, 20, 21, 22],
            view: 0x1bf5c,
            roots: &[0x1d074],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 37, test: 0x1daf0 },
            outputs: &[(28, Meaning::BaryJ), (29, Meaning::BaryI), (32, Meaning::Zero), (33, Meaning::Hit), (34, Meaning::Instance), (40, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x1db50,
                j: 0x1dd54,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(61, Meaning::T), (45, Meaning::Hit)],
                loads: &[(0x1db74, Field::Contribution), (0x1dbac, Field::Base), (0x1dbdc, Field::Geometry), (0x1dc70, Field::InstanceId)],
                scalars: &[(34, Meaning::Offset), (35, Meaning::Offset), (66, Meaning::Instance)],
            }),
            group: &[15, 17],
        },
        // Site 17, triple 6: far. View at table +0x20 (s[28:31], loaded at 0x1df84); the root
        // pointer loaded at 0x1dfd4. Entered at 0x1e050 (the loop head, after the s_nop before it); leaves to 0x1eef8.
        // Top-level node test at 0x1e0a8, bottom-level at 0x1e7c8. Instance mask: +48 against 0xa0000000
        // (0x1e2a4): 0xa0. A triangle is taken at v30 <= t (0x1ea9c) and t < t max.
        // Flags per lane: v37 = 0x204 | v24 (0x1dfa0), v24 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x1eae0 to J 0x1ecf4 (v61 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v57, triangle pointer v44.
        Site {
            entry: 0x1e050,
            exit: 0x1eef8,
            test: 0x1e0a8,
            bottom: Some(0x1e7c8),
            ray: [36, 25, 26, 27, 20, 21, 22],
            view: 0x1df84,
            roots: &[0x1dfd4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(37),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 30, test: 0x1ea9c },
            outputs: &[(28, Meaning::BaryJ), (29, Meaning::BaryI), (32, Meaning::Zero), (33, Meaning::Hit), (34, Meaning::Instance), (36, Meaning::CommittedTOrEntry)],
            loads: &[(0x1ef8c, Field::Contribution), (0x1efb8, Field::Base), (0x1efe8, Field::Geometry), (0x1f018, Field::Base), (0x1f064, Field::Primitive)],
            body: Some(Body {
                c: 0x1eae0,
                j: 0x1ecf4,
                decision: 61,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (44, Meaning::Hit)],
                loads: &[(0x1eb14, Field::Contribution), (0x1eb4c, Field::Base), (0x1eb7c, Field::Geometry), (0x1ec10, Field::InstanceId)],
                scalars: &[(40, Meaning::Offset), (41, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[15, 16],
        },
    ],
}
