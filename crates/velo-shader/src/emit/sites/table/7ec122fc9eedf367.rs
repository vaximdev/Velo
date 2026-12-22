// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 7ec122fc9eedf367 (wave32, 32-bit node tests: the top level
// walked by the whole wave together, the bottom level per lane), the sun's shadow mask. Six
// triples of walks (sites 3k, 3k + 1, 3k + 2), the same code with other registers per
// triple: a near query of the view at table +0x60 (mask 0xe5, no culling); a continuation
// of it from just past the hit, on the lanes whose hit the code after it rejects (hit kind
// 0xfe, t under 0.4 and the record's bit 13; no hit kind kept); and, on the lanes neither
// hit (the committed triangle pointer 0), a far query of the view at table +0x20 (mask
// 0xa0). Each walk is accept-first with an alpha-test candidate body: for a non-opaque
// candidate it reads the instance's +52, +60 and +48 and the triangle's +48, a record of
// the title buffer at table +0x100 and, for an alpha-tested record, samples the material's
// texture at the hit and commits where the alpha passes the record's cut-off (the decision
// all ones). The material's index goes through v_readfirstlane and scalar loads (uniform on
// the console, where the wave's lanes in the bottom level are at one instance, the
// instance's pointer in a scalar), so the body runs once per candidate instance
// (`Range::waterfall`). Opacity comes from the instance's flags and the triangle's bit 0
// (no opacity flag).
//
// The far walks' flags are per lane and in D3D's encoding: v43 (v32 in triples 5 and 6) is
// made before the walks as 32 or 16 (v_cndmask_b32 v43, 32, 16 at 0x1c10) or'd with 0x80
// or 0 (0x1d34 to 0x1d40); before each far walk v56 = 0x204 | v43 (0x3ec0). The walk reads
// bits 4 and 5 as the cull sign (v_bfe_i32 v.., v56, 4, 2 at 0x4610: 0x10 culls back faces,
// 0x20 front faces) and tests a candidate against 0x40 where it is opaque and 0x80 where
// not (v_cndmask_b32 v77, 0x80, 64 at 0x4950, and'd with v43 at 0x495c): CULL_OPAQUE and
// CULL_NON_OPAQUE. 0x4 is ACCEPT_FIRST (a commit ends the walk), 0x200 SKIP_PROCEDURAL.
//
// The three walks of a triple write the same committed registers and form a group: after
// the near walk the code reads the committed instance's +52, +60 and the triangle's +48
// (on lanes with a hit); at the far walk's join, on the lanes of all three, the instance's
// +52, +60 and the triangle's +48 and +52 or +56. Those far loads make their addresses from
// the far view's base (v[56:57] from s30 and s31) even on lanes whose pointers came from
// the near walks, which would be the wrong structure's memory on the console were it not
// laid out alike; the query's fields, which replace the loads, make that moot. The two
// view descriptors are loaded again before each triple's walks (12 loads, two views).
Entry {
    hash: 0x7ec1_22fc_9eed_f367,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0, triple 1: near. View at table +0x60 (s[28:31], loaded at 0x1e7c); the root
        // pointer loaded at 0x1f34. Entered at 0x1fc0 (the loop head, after the s_nop before it); leaves to 0x2e38.
        // Top-level node test at 0x2018, bottom-level at 0x2720. Instance mask: +48 against 0xe5000000
        // (0x2214): 0xe5. A triangle is taken at v56 <= t (0x2990) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x2a18 to J 0x2c1c (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v77, triangle pointer v60; in scalars the instance's node pointer
        // s63 and, read only into the addresses of the body's listed loads, s8, s30, s31.
        Site {
            entry: 0x1fc0,
            exit: 0x2e38,
            test: 0x2018,
            bottom: Some(0x2720),
            ray: [55, 44, 45, 46, 41, 39, 40],
            view: 0x1e7c,
            roots: &[0x1f34],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0x2990 },
            outputs: &[(47, Meaning::BaryI), (48, Meaning::BaryJ), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry), (57, Meaning::HitKind)],
            loads: &[(0x2e94, Field::Contribution), (0x2eb8, Field::Base), (0x2eec, Field::Geometry)],
            body: Some(Body {
                c: 0x2a18,
                j: 0x2c1c,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(77, Meaning::T), (60, Meaning::Hit)],
                loads: &[(0x2a48, Field::Contribution), (0x2a7c, Field::Base), (0x2aac, Field::Geometry), (0x2b40, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (63, Meaning::Instance)],
            }),
            group: &[1, 2],
        },
        // Site 1, triple 1: near continuation. View at table +0x60 (s[28:31], loaded at 0x1e7c); the root
        // pointer loaded at 0x2f94. Entered at 0x3018 (the loop head, after the s_nop before it); leaves to 0x3e78.
        // Top-level node test at 0x3070, bottom-level at 0x37ac. Instance mask: +48 against 0xe5000000
        // (0x3264): 0xe5. A triangle is taken at v56 <= t (0x3a10) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x3a70 to J 0x3c74 (v81 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v79, triangle pointer v64; in scalars the instance's node pointer
        // s78 and, read only into the addresses of the body's listed loads, s34, s35.
        Site {
            entry: 0x3018,
            exit: 0x3e78,
            test: 0x3070,
            bottom: Some(0x37ac),
            ray: [58, 57, 55, 42, 41, 39, 40],
            view: 0x1e7c,
            roots: &[0x2f94],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0x3a10 },
            outputs: &[(47, Meaning::BaryI), (48, Meaning::BaryJ), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (58, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x3a70,
                j: 0x3c74,
                decision: 81,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(79, Meaning::T), (64, Meaning::Hit)],
                loads: &[(0x3a94, Field::Contribution), (0x3acc, Field::Base), (0x3afc, Field::Geometry), (0x3b90, Field::InstanceId)],
                scalars: &[(34, Meaning::Offset), (35, Meaning::Offset), (78, Meaning::Instance)],
            }),
            group: &[0, 2],
        },
        // Site 2, triple 1: far. View at table +0x20 (s[28:31], loaded at 0x3ea4); the root
        // pointer loaded at 0x3ef4. Entered at 0x3f70 (the loop head, after the s_nop before it); leaves to 0x4e18.
        // Top-level node test at 0x3fc8, bottom-level at 0x46e8. Instance mask: +48 against 0xa0000000
        // (0x41c4): 0xa0. A triangle is taken at v49 <= t (0x49bc) and t < t max.
        // Flags per lane: v56 = 0x204 | v43 (0x3ec0), v43 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them. The
        // constant part 0x204 is ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x4a00 to J 0x4c14 (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v76, triangle pointer v63; in scalars the instance's node pointer
        // s70 and, read only into the addresses of the body's listed loads, s40, s41.
        Site {
            entry: 0x3f70,
            exit: 0x4e18,
            test: 0x3fc8,
            bottom: Some(0x46e8),
            ray: [55, 44, 45, 46, 41, 39, 40],
            view: 0x3ea4,
            roots: &[0x3ef4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(56),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 49, test: 0x49bc },
            outputs: &[(47, Meaning::BaryI), (48, Meaning::BaryJ), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry)],
            loads: &[(0x4eac, Field::Contribution), (0x4ed8, Field::Base), (0x4f08, Field::Geometry), (0x4f38, Field::Base), (0x4f84, Field::Primitive)],
            body: Some(Body {
                c: 0x4a00,
                j: 0x4c14,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(76, Meaning::T), (63, Meaning::Hit)],
                loads: &[(0x4a34, Field::Contribution), (0x4a6c, Field::Base), (0x4a9c, Field::Geometry), (0x4b30, Field::InstanceId)],
                scalars: &[(40, Meaning::Offset), (41, Meaning::Offset), (70, Meaning::Instance)],
            }),
            group: &[0, 1],
        },
        // Site 3, triple 2: near. View at table +0x60 (s[28:31], loaded at 0x5afc); the root
        // pointer loaded at 0x5bac. Entered at 0x5c48 (the loop head, after the s_nop before it); leaves to 0x6ad0.
        // Top-level node test at 0x5ca0, bottom-level at 0x63b8. Instance mask: +48 against 0xe5000000
        // (0x5e9c): 0xe5. A triangle is taken at v56 <= t (0x6628) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x66b0 to J 0x68ac (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v77, triangle pointer v60; in scalars the instance's node pointer
        // s62 and, read only into the addresses of the body's listed loads, s8, s30, s31.
        Site {
            entry: 0x5c48,
            exit: 0x6ad0,
            test: 0x5ca0,
            bottom: Some(0x63b8),
            ray: [55, 44, 45, 46, 41, 39, 40],
            view: 0x5afc,
            roots: &[0x5bac],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0x6628 },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry), (57, Meaning::HitKind)],
            loads: &[(0x6b2c, Field::Contribution), (0x6b50, Field::Base), (0x6b84, Field::Geometry)],
            body: Some(Body {
                c: 0x66b0,
                j: 0x68ac,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(77, Meaning::T), (60, Meaning::Hit)],
                loads: &[(0x66e0, Field::Contribution), (0x6714, Field::Base), (0x6744, Field::Geometry), (0x67d8, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (30, Meaning::Offset), (31, Meaning::Offset), (62, Meaning::Instance)],
            }),
            group: &[4, 5],
        },
        // Site 4, triple 2: near continuation. View at table +0x60 (s[28:31], loaded at 0x5afc); the root
        // pointer loaded at 0x6c2c. Entered at 0x6cb0 (the loop head, after the s_nop before it); leaves to 0x7b10.
        // Top-level node test at 0x6d08, bottom-level at 0x7444. Instance mask: +48 against 0xe5000000
        // (0x6efc): 0xe5. A triangle is taken at v56 <= t (0x76a8) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x7708 to J 0x790c (v81 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v79, triangle pointer v64; in scalars the instance's node pointer
        // s73 and, read only into the addresses of the body's listed loads, s34, s35.
        Site {
            entry: 0x6cb0,
            exit: 0x7b10,
            test: 0x6d08,
            bottom: Some(0x7444),
            ray: [57, 58, 55, 42, 41, 39, 40],
            view: 0x5afc,
            roots: &[0x6c2c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0x76a8 },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (57, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x7708,
                j: 0x790c,
                decision: 81,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(79, Meaning::T), (64, Meaning::Hit)],
                loads: &[(0x772c, Field::Contribution), (0x7764, Field::Base), (0x7794, Field::Geometry), (0x7828, Field::InstanceId)],
                scalars: &[(34, Meaning::Offset), (35, Meaning::Offset), (73, Meaning::Instance)],
            }),
            group: &[3, 5],
        },
        // Site 5, triple 2: far. View at table +0x20 (s[28:31], loaded at 0x7b3c); the root
        // pointer loaded at 0x7b8c. Entered at 0x7c08 (the loop head, after the s_nop before it); leaves to 0x8ae8.
        // Top-level node test at 0x7c60, bottom-level at 0x83c4. Instance mask: +48 against 0xa0000000
        // (0x7e54): 0xa0. A triangle is taken at v49 <= t (0x868c) and t < t max.
        // Flags per lane: v56 = 0x204 | v43 (0x7b58), v43 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them. The
        // constant part 0x204 is ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x86d0 to J 0x88e4 (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v76, triangle pointer v63; in scalars the instance's node pointer
        // s70 and, read only into the addresses of the body's listed loads, s36, s37.
        Site {
            entry: 0x7c08,
            exit: 0x8ae8,
            test: 0x7c60,
            bottom: Some(0x83c4),
            ray: [55, 44, 45, 46, 41, 39, 40],
            view: 0x7b3c,
            roots: &[0x7b8c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(56),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 49, test: 0x868c },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry)],
            loads: &[(0x8b7c, Field::Contribution), (0x8ba8, Field::Base), (0x8bd8, Field::Geometry), (0x8c08, Field::Base), (0x8c54, Field::Primitive)],
            body: Some(Body {
                c: 0x86d0,
                j: 0x88e4,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(76, Meaning::T), (63, Meaning::Hit)],
                loads: &[(0x8704, Field::Contribution), (0x873c, Field::Base), (0x876c, Field::Geometry), (0x8800, Field::InstanceId)],
                scalars: &[(36, Meaning::Offset), (37, Meaning::Offset), (70, Meaning::Instance)],
            }),
            group: &[3, 4],
        },
        // Site 6, triple 3: near. View at table +0x60 (s[16:19], loaded at 0xf3c4); the root
        // pointer loaded at 0xf47c. Entered at 0xf4f8 (the loop head, after the s_nop before it); leaves to 0x103a0.
        // Top-level node test at 0xf550, bottom-level at 0xfc58. Instance mask: +48 against 0xe5000000
        // (0xf74c): 0xe5. A triangle is taken at v56 <= t (0xfec8) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0xff50 to J 0x10184 (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v77, triangle pointer v60; in scalars the instance's node pointer
        // s46 and, read only into the addresses of the body's listed loads, s8, s18, s19.
        Site {
            entry: 0xf4f8,
            exit: 0x103a0,
            test: 0xf550,
            bottom: Some(0xfc58),
            ray: [55, 44, 45, 46, 39, 40, 41],
            view: 0xf3c4,
            roots: &[0xf47c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0xfec8 },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry), (57, Meaning::HitKind)],
            loads: &[(0x103fc, Field::Contribution), (0x10420, Field::Base), (0x10454, Field::Geometry)],
            body: Some(Body {
                c: 0xff50,
                j: 0x10184,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(77, Meaning::T), (60, Meaning::Hit)],
                loads: &[(0xff80, Field::Contribution), (0xffb4, Field::Base), (0xffe4, Field::Geometry), (0x100a8, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[7, 8],
        },
        // Site 7, triple 3: near continuation. View at table +0x60 (s[16:19], loaded at 0xf3c4); the root
        // pointer loaded at 0x10508. Entered at 0x10590 (the loop head, after the s_nop before it); leaves to 0x11418.
        // Top-level node test at 0x105e8, bottom-level at 0x10d24. Instance mask: +48 against 0xe5000000
        // (0x107dc): 0xe5. A triangle is taken at v56 <= t (0x10f88) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x10fe8 to J 0x11214 (v82 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v80, triangle pointer v64; in scalars the instance's node pointer
        // s47 and, read only into the addresses of the body's listed loads, s22, s23.
        Site {
            entry: 0x10590,
            exit: 0x11418,
            test: 0x105e8,
            bottom: Some(0x10d24),
            ray: [57, 58, 55, 42, 39, 40, 41],
            view: 0xf3c4,
            roots: &[0x10508],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0x10f88 },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (57, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x10fe8,
                j: 0x11214,
                decision: 82,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(80, Meaning::T), (64, Meaning::Hit)],
                loads: &[(0x1100c, Field::Contribution), (0x11044, Field::Base), (0x11074, Field::Geometry), (0x11138, Field::InstanceId)],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[6, 8],
        },
        // Site 8, triple 3: far. View at table +0x20 (s[16:19], loaded at 0x11444); the root
        // pointer loaded at 0x11494. Entered at 0x11510 (the loop head, after the s_nop before it); leaves to 0x12408.
        // Top-level node test at 0x11568, bottom-level at 0x11cbc. Instance mask: +48 against 0xa0000000
        // (0x1175c): 0xa0. A triangle is taken at v49 <= t (0x11f84) and t < t max.
        // Flags per lane: v56 = 0x204 | v43 (0x11460), v43 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them. The
        // constant part 0x204 is ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x11fc8 to J 0x12204 (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v76, triangle pointer v63; in scalars the instance's node pointer
        // s45 and, read only into the addresses of the body's listed loads, s24, s25.
        Site {
            entry: 0x11510,
            exit: 0x12408,
            test: 0x11568,
            bottom: Some(0x11cbc),
            ray: [55, 44, 45, 46, 39, 40, 41],
            view: 0x11444,
            roots: &[0x11494],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(56),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 49, test: 0x11f84 },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry)],
            loads: &[(0x1249c, Field::Contribution), (0x124c8, Field::Base), (0x124f8, Field::Geometry), (0x12528, Field::Base), (0x12574, Field::Primitive)],
            body: Some(Body {
                c: 0x11fc8,
                j: 0x12204,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(76, Meaning::T), (63, Meaning::Hit)],
                loads: &[(0x11ffc, Field::Contribution), (0x12034, Field::Base), (0x12064, Field::Geometry), (0x12128, Field::InstanceId)],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (45, Meaning::Instance)],
            }),
            group: &[6, 7],
        },
        // Site 9, triple 4: near. View at table +0x60 (s[16:19], loaded at 0x130ec); the root
        // pointer loaded at 0x131a4. Entered at 0x13220 (the loop head, after the s_nop before it); leaves to 0x140c8.
        // Top-level node test at 0x13278, bottom-level at 0x13980. Instance mask: +48 against 0xe5000000
        // (0x13474): 0xe5. A triangle is taken at v56 <= t (0x13bf0) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x13c78 to J 0x13eac (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v77, triangle pointer v60; in scalars the instance's node pointer
        // s46 and, read only into the addresses of the body's listed loads, s8, s18, s19.
        Site {
            entry: 0x13220,
            exit: 0x140c8,
            test: 0x13278,
            bottom: Some(0x13980),
            ray: [55, 44, 45, 46, 39, 40, 41],
            view: 0x130ec,
            roots: &[0x131a4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0x13bf0 },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry), (57, Meaning::HitKind)],
            loads: &[(0x14124, Field::Contribution), (0x14148, Field::Base), (0x1417c, Field::Geometry)],
            body: Some(Body {
                c: 0x13c78,
                j: 0x13eac,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(77, Meaning::T), (60, Meaning::Hit)],
                loads: &[(0x13ca8, Field::Contribution), (0x13cdc, Field::Base), (0x13d0c, Field::Geometry), (0x13dd0, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[10, 11],
        },
        // Site 10, triple 4: near continuation. View at table +0x60 (s[16:19], loaded at 0x130ec); the root
        // pointer loaded at 0x14230. Entered at 0x142b8 (the loop head, after the s_nop before it); leaves to 0x15140.
        // Top-level node test at 0x14310, bottom-level at 0x14a4c. Instance mask: +48 against 0xe5000000
        // (0x14504): 0xe5. A triangle is taken at v56 <= t (0x14cb0) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x14d10 to J 0x14f3c (v82 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v80, triangle pointer v64; in scalars the instance's node pointer
        // s46 and, read only into the addresses of the body's listed loads, s22, s23.
        Site {
            entry: 0x142b8,
            exit: 0x15140,
            test: 0x14310,
            bottom: Some(0x14a4c),
            ray: [58, 57, 55, 42, 39, 40, 41],
            view: 0x130ec,
            roots: &[0x14230],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 56, test: 0x14cb0 },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (58, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x14d10,
                j: 0x14f3c,
                decision: 82,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(80, Meaning::T), (64, Meaning::Hit)],
                loads: &[(0x14d34, Field::Contribution), (0x14d6c, Field::Base), (0x14d9c, Field::Geometry), (0x14e60, Field::InstanceId)],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[9, 11],
        },
        // Site 11, triple 4: far. View at table +0x20 (s[16:19], loaded at 0x1516c); the root
        // pointer loaded at 0x151bc. Entered at 0x15238 (the loop head, after the s_nop before it); leaves to 0x16130.
        // Top-level node test at 0x15290, bottom-level at 0x159e4. Instance mask: +48 against 0xa0000000
        // (0x15484): 0xa0. A triangle is taken at v49 <= t (0x15cac) and t < t max.
        // Flags per lane: v56 = 0x204 | v43 (0x15188), v43 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them. The
        // constant part 0x204 is ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x15cf0 to J 0x15f2c (v80 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v76, triangle pointer v63; in scalars the instance's node pointer
        // s44 and, read only into the addresses of the body's listed loads, s24, s25.
        Site {
            entry: 0x15238,
            exit: 0x16130,
            test: 0x15290,
            bottom: Some(0x159e4),
            ray: [55, 44, 45, 46, 39, 40, 41],
            view: 0x1516c,
            roots: &[0x151bc],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(56),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 49, test: 0x15cac },
            outputs: &[(47, Meaning::BaryJ), (48, Meaning::BaryI), (51, Meaning::Zero), (52, Meaning::Hit), (53, Meaning::Instance), (55, Meaning::CommittedTOrEntry)],
            loads: &[(0x161c4, Field::Contribution), (0x161f0, Field::Base), (0x16220, Field::Geometry), (0x16250, Field::Base), (0x1629c, Field::Primitive)],
            body: Some(Body {
                c: 0x15cf0,
                j: 0x15f2c,
                decision: 80,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(76, Meaning::T), (63, Meaning::Hit)],
                loads: &[(0x15d24, Field::Contribution), (0x15d5c, Field::Base), (0x15d8c, Field::Geometry), (0x15e50, Field::InstanceId)],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (44, Meaning::Instance)],
            }),
            group: &[9, 10],
        },
        // Site 12, triple 5: near. View at table +0x60 (s[16:19], loaded at 0x1c9a4); the root
        // pointer loaded at 0x1ca54. Entered at 0x1cad8 (the loop head, after the s_nop before it); leaves to 0x1d980.
        // Top-level node test at 0x1cb30, bottom-level at 0x1d238. Instance mask: +48 against 0xe5000000
        // (0x1cd2c): 0xe5. A triangle is taken at v45 <= t (0x1d4a8) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x1d530 to J 0x1d764 (v69 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v66, triangle pointer v49; in scalars the instance's node pointer
        // s46 and, read only into the addresses of the body's listed loads, s8, s18, s19.
        Site {
            entry: 0x1cad8,
            exit: 0x1d980,
            test: 0x1cb30,
            bottom: Some(0x1d238),
            ray: [44, 33, 34, 35, 28, 29, 30],
            view: 0x1c9a4,
            roots: &[0x1ca54],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 45, test: 0x1d4a8 },
            outputs: &[(36, Meaning::BaryJ), (37, Meaning::BaryI), (40, Meaning::Zero), (41, Meaning::Hit), (42, Meaning::Instance), (44, Meaning::CommittedTOrEntry), (46, Meaning::HitKind)],
            loads: &[(0x1d9dc, Field::Contribution), (0x1da00, Field::Base), (0x1da34, Field::Geometry)],
            body: Some(Body {
                c: 0x1d530,
                j: 0x1d764,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (49, Meaning::Hit)],
                loads: &[(0x1d560, Field::Contribution), (0x1d594, Field::Base), (0x1d5c4, Field::Geometry), (0x1d688, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[13, 14],
        },
        // Site 13, triple 5: near continuation. View at table +0x60 (s[16:19], loaded at 0x1c9a4); the root
        // pointer loaded at 0x1dae8. Entered at 0x1db70 (the loop head, after the s_nop before it); leaves to 0x1e9f8.
        // Top-level node test at 0x1dbc8, bottom-level at 0x1e304. Instance mask: +48 against 0xe5000000
        // (0x1ddbc): 0xe5. A triangle is taken at v45 <= t (0x1e568) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x1e5c8 to J 0x1e7f4 (v71 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v69, triangle pointer v53; in scalars the instance's node pointer
        // s47 and, read only into the addresses of the body's listed loads, s22, s23.
        Site {
            entry: 0x1db70,
            exit: 0x1e9f8,
            test: 0x1dbc8,
            bottom: Some(0x1e304),
            ray: [46, 47, 44, 31, 28, 29, 30],
            view: 0x1c9a4,
            roots: &[0x1dae8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 45, test: 0x1e568 },
            outputs: &[(36, Meaning::BaryJ), (37, Meaning::BaryI), (40, Meaning::Zero), (41, Meaning::Hit), (42, Meaning::Instance), (46, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x1e5c8,
                j: 0x1e7f4,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (53, Meaning::Hit)],
                loads: &[(0x1e5ec, Field::Contribution), (0x1e624, Field::Base), (0x1e654, Field::Geometry), (0x1e718, Field::InstanceId)],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (47, Meaning::Instance)],
            }),
            group: &[12, 14],
        },
        // Site 14, triple 5: far. View at table +0x20 (s[16:19], loaded at 0x1ea24); the root
        // pointer loaded at 0x1ea74. Entered at 0x1eaf0 (the loop head, after the s_nop before it); leaves to 0x1f9e8.
        // Top-level node test at 0x1eb48, bottom-level at 0x1f29c. Instance mask: +48 against 0xa0000000
        // (0x1ed3c): 0xa0. A triangle is taken at v38 <= t (0x1f564) and t < t max.
        // Flags per lane: v45 = 0x204 | v32 (0x1ea40), v32 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them. The
        // constant part 0x204 is ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x1f5a8 to J 0x1f7e4 (v69 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v65, triangle pointer v52; in scalars the instance's node pointer
        // s45 and, read only into the addresses of the body's listed loads, s24, s25.
        Site {
            entry: 0x1eaf0,
            exit: 0x1f9e8,
            test: 0x1eb48,
            bottom: Some(0x1f29c),
            ray: [44, 33, 34, 35, 28, 29, 30],
            view: 0x1ea24,
            roots: &[0x1ea74],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(45),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 38, test: 0x1f564 },
            outputs: &[(36, Meaning::BaryJ), (37, Meaning::BaryI), (40, Meaning::Zero), (41, Meaning::Hit), (42, Meaning::Instance), (44, Meaning::CommittedTOrEntry)],
            loads: &[(0x1fa7c, Field::Contribution), (0x1faa8, Field::Base), (0x1fad8, Field::Geometry), (0x1fb08, Field::Base), (0x1fb54, Field::Primitive)],
            body: Some(Body {
                c: 0x1f5a8,
                j: 0x1f7e4,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (52, Meaning::Hit)],
                loads: &[(0x1f5dc, Field::Contribution), (0x1f614, Field::Base), (0x1f644, Field::Geometry), (0x1f708, Field::InstanceId)],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (45, Meaning::Instance)],
            }),
            group: &[12, 13],
        },
        // Site 15, triple 6: near. View at table +0x60 (s[16:19], loaded at 0x206cc); the root
        // pointer loaded at 0x2077c. Entered at 0x20800 (the loop head, after the s_nop before it); leaves to 0x216a8.
        // Top-level node test at 0x20858, bottom-level at 0x20f60. Instance mask: +48 against 0xe5000000
        // (0x20a54): 0xe5. A triangle is taken at v45 <= t (0x211d0) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x21258 to J 0x2148c (v69 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v66, triangle pointer v49; in scalars the instance's node pointer
        // s46 and, read only into the addresses of the body's listed loads, s8, s18, s19.
        Site {
            entry: 0x20800,
            exit: 0x216a8,
            test: 0x20858,
            bottom: Some(0x20f60),
            ray: [44, 33, 34, 35, 28, 29, 30],
            view: 0x206cc,
            roots: &[0x2077c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 45, test: 0x211d0 },
            outputs: &[(36, Meaning::BaryJ), (37, Meaning::BaryI), (40, Meaning::Zero), (41, Meaning::Hit), (42, Meaning::Instance), (44, Meaning::CommittedTOrEntry), (46, Meaning::HitKind)],
            loads: &[(0x21704, Field::Contribution), (0x21728, Field::Base), (0x2175c, Field::Geometry)],
            body: Some(Body {
                c: 0x21258,
                j: 0x2148c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(66, Meaning::T), (49, Meaning::Hit)],
                loads: &[(0x21288, Field::Contribution), (0x212bc, Field::Base), (0x212ec, Field::Geometry), (0x213b0, Field::InstanceId)],
                scalars: &[(8, Meaning::Offset), (18, Meaning::Offset), (19, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[16, 17],
        },
        // Site 16, triple 6: near continuation. View at table +0x60 (s[16:19], loaded at 0x206cc); the root
        // pointer loaded at 0x21810. Entered at 0x21898 (the loop head, after the s_nop before it); leaves to 0x22720.
        // Top-level node test at 0x218f0, bottom-level at 0x2202c. Instance mask: +48 against 0xe5000000
        // (0x21ae4): 0xe5. A triangle is taken at v45 <= t (0x22290) and t < t max.
        // The cull multiplier is the constant 0 (v_mul_i32_i24 by 0): no culling.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x222f0 to J 0x2251c (v71 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v69, triangle pointer v53; in scalars the instance's node pointer
        // s46 and, read only into the addresses of the body's listed loads, s22, s23.
        Site {
            entry: 0x21898,
            exit: 0x22720,
            test: 0x218f0,
            bottom: Some(0x2202c),
            ray: [46, 47, 44, 31, 28, 29, 30],
            view: 0x206cc,
            roots: &[0x21810],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0xe5,
            tmin: Tmin::Reg { reg: 45, test: 0x22290 },
            outputs: &[(36, Meaning::BaryJ), (37, Meaning::BaryI), (40, Meaning::Zero), (41, Meaning::Hit), (42, Meaning::Instance), (46, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: Some(Body {
                c: 0x222f0,
                j: 0x2251c,
                decision: 71,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(69, Meaning::T), (53, Meaning::Hit)],
                loads: &[(0x22314, Field::Contribution), (0x2234c, Field::Base), (0x2237c, Field::Geometry), (0x22440, Field::InstanceId)],
                scalars: &[(22, Meaning::Offset), (23, Meaning::Offset), (46, Meaning::Instance)],
            }),
            group: &[15, 17],
        },
        // Site 17, triple 6: far. View at table +0x20 (s[16:19], loaded at 0x2274c); the root
        // pointer loaded at 0x2279c. Entered at 0x22818 (the loop head, after the s_nop before it); leaves to 0x23710.
        // Top-level node test at 0x22870, bottom-level at 0x22fc4. Instance mask: +48 against 0xa0000000
        // (0x22a64): 0xa0. A triangle is taken at v38 <= t (0x2328c) and t < t max.
        // Flags per lane: v45 = 0x204 | v32 (0x22768), v32 16 or 32 (cull back or front) | 0x80 or 0
        // (cull non-opaque) per lane; the walk reads the cull and non-opaque bits from them. The
        // constant part 0x204 is ACCEPT_FIRST | SKIP_PROCEDURAL_PRIMITIVES.
        // Opacity from the instance's flags and the triangle's bit 0: no opacity flag. The body
        // runs from 0x232d0 to J 0x2350c (v69 all ones commits; a commit ends the walk: accept first).
        // The candidate: t v65, triangle pointer v52; in scalars the instance's node pointer
        // s44 and, read only into the addresses of the body's listed loads, s24, s25.
        Site {
            entry: 0x22818,
            exit: 0x23710,
            test: 0x22870,
            bottom: Some(0x22fc4),
            ray: [44, 33, 34, 35, 28, 29, 30],
            view: 0x2274c,
            roots: &[0x2279c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(45),
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 38, test: 0x2328c },
            outputs: &[(36, Meaning::BaryJ), (37, Meaning::BaryI), (40, Meaning::Zero), (41, Meaning::Hit), (42, Meaning::Instance), (44, Meaning::CommittedTOrEntry)],
            loads: &[(0x237a4, Field::Contribution), (0x237d0, Field::Base), (0x23800, Field::Geometry), (0x23830, Field::Base), (0x2387c, Field::Primitive)],
            body: Some(Body {
                c: 0x232d0,
                j: 0x2350c,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(65, Meaning::T), (52, Meaning::Hit)],
                loads: &[(0x23304, Field::Contribution), (0x2333c, Field::Base), (0x2336c, Field::Geometry), (0x23430, Field::InstanceId)],
                scalars: &[(24, Meaning::Offset), (25, Meaning::Offset), (44, Meaning::Instance)],
            }),
            group: &[15, 16],
        },
    ],
}
