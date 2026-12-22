// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// afeea48bbb9913ad (wave32, 32-bit node tests: the
// top level walked by the whole wave together, the bottom level per lane), the distant
// shadow of one pixel of each 2 x 2, built as 17829ac71aab4e8d with a contact ray first:
// a ray of t max 20 from the pixel's position, moved off the surface along the light's
// direction, through the view at table +0xa0 (site 0: mask 0x10, no culling, non-opaque
// triangles skipped, the first hit ends the walk, no candidate body); then 1782's two
// walks, the view at table +0x60 (site 1) and, on the lanes whose hit the code after it
// does not take, the view at table +0x20 (site 2): mask 0xa0, back faces culled, an
// alpha-test candidate body run once per candidate instance, accept the first hit. Each
// walk counts its passes from 0 with the cap 0xffff; the code after site 0 takes a count
// past 0xfffe as shadowed (the query's 0 never is). After site 1 the code reads the
// committed instance's +52 and +60 and the triangle's +48; after the others only the hit
// and its t.
//
// Site 0's walk keeps the direction's x and z in scalars (s61, s60; the reciprocals of the
// direction in v62, s59, s58) and copies them into the node test's operands v41 and v44
// just before the test (0x9c0, 0x9c4), after using those VGPRs for its stack bookkeeping:
// at E they hold something else, and the query takes the scalars (`ray_s`). Site 0 started
// from pluto-launcher's patch 37, which lists it with v41 and v44 and without accept-first,
// and lists neither of the other two.
Entry {
    hash: 0xafee_a48b_bb99_13ad,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // The contact ray: view at table +0xa0 (s[28:31], loaded at 0x830); the root pointer
        // loaded at 0x870 into s67 (a root not above 0 skips the walk as a miss, 0x8a4 to
        // 0x15b4). Entered at 0x978, the loop head; leaves to 0x15b8. Top-level node test at
        // 0x9e4, bottom-level at 0x1118: t max v36 (20, 0x94c), origin v24 v30 v32,
        // direction s61 v63 s60. Mask: +48's bit 28 (0xbdc to 0xbe4): 0x10. The cull
        // multiplier is the constant 0 (0x108c): no culling. A triangle is taken only where
        // the instance's flags and its bit 0 make it opaque (0x1374, 0x139c): non-opaque
        // ones are culled; then at 0 <= t (0x13c4) and t < t max, which sets v33 to its node
        // pointer (0 before the walk) and v36 to t and ends the walk (v57 0: accept the first
        // hit). v35 counts passes from 0 (cap compare at 0x14dc); the code after X takes a
        // count past 0xfffe as a hit (0x15d4).
        Site {
            entry: 0x978,
            exit: 0x15b8,
            test: 0x9e4,
            bottom: Some(0x1118),
            ray: [36, 24, 30, 32, ray_s(61), 63, ray_s(60)],
            view: 0x830,
            roots: &[0x870],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_NON_OPAQUE,
            lane_flags: None,
            mask: 0x10,
            tmin: Tmin::Const(0.0),
            outputs: &[(33, Meaning::Hit), (35, Meaning::Zero), (36, Meaning::CommittedTOrEntry), (8, Meaning::Stack)],
            loads: &[],
            body: None,
            group: &[],
        },
        // Near: view at table +0x60 (s[60:63], loaded at 0x160c); the root pointer loaded at
        // 0x1698 into s83 (a root not above 0 skips the walk, to 0x25d4). Entered at 0x1788,
        // the loop head; leaves to 0x25d8. Top-level node test at 0x17e0, bottom-level at
        // 0x1f18: t max v38, origin v21 v22 v23, direction v18 v19 v20. Mask: +48 against
        // 0xa0000000 (0x19d4). The cull multiplier: the constant 1 (0x1e88): cull back
        // faces. A triangle is taken at v28 <= t (0x2188) and t < t max. The body runs from
        // 0x21e0 to the compare at 0x23dc (v52 all ones commits); it reads the candidate's t
        // v54 and triangle pointer v37, and in scalars the instance's node pointer s83 and
        // its node offset s[12:13]. v35 counts passes from 0 (cap compare at 0x24fc).
        // Committed: triangle v30, instance v34, t max v38. After X: the instance's +52 and
        // +60 and the triangle's +48.
        Site {
            entry: 0x1788,
            exit: 0x25d8,
            test: 0x17e0,
            bottom: Some(0x1f18),
            ray: [38, 21, 22, 23, 18, 19, 20],
            view: 0x160c,
            roots: &[0x1698],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 28, test: 0x2188 },
            outputs: &[(30, Meaning::Hit), (34, Meaning::Instance), (38, Meaning::CommittedTOrEntry), (35, Meaning::Zero)],
            loads: &[(0x2630, Field::Contribution), (0x264c, Field::Base), (0x267c, Field::Geometry)],
            body: Some(Body {
                c: 0x21e0,
                j: 0x23dc,
                decision: 52,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (37, Meaning::Hit)],
                loads: &[(0x2214, Field::Contribution), (0x224c, Field::Base), (0x227c, Field::Geometry), (0x230c, Field::InstanceId)],
                scalars: &[(12, Meaning::Offset), (13, Meaning::Offset), (83, Meaning::Instance)],
            }),
            group: &[],
        },
        // Far: view at table +0x20 (s[52:55], loaded at 0x27b8); the root pointer loaded at
        // 0x281c into s73. Entered at 0x2888; leaves to 0x36c8. Top-level node test at
        // 0x28e0, bottom-level at 0x3018: t max v25, origin v21 v22 v23, direction v18 v19
        // v20. Mask 0xa0 (0x2ad4); the cull multiplier the constant 1 (0x2f8c). A triangle
        // is taken at v27 <= t (0x3288) and t < t max. The body runs from 0x32e0 to the
        // compare at 0x34dc (v51 all ones commits); it reads the candidate's t v53 and
        // triangle pointer v37, and in scalars s73 and s[12:13]. v35 counts passes (cap
        // compare at 0x35f4). Committed: triangle v30, t max v25.
        Site {
            entry: 0x2888,
            exit: 0x36c8,
            test: 0x28e0,
            bottom: Some(0x3018),
            ray: [25, 21, 22, 23, 18, 19, 20],
            view: 0x27b8,
            roots: &[0x281c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 27, test: 0x3288 },
            outputs: &[(30, Meaning::Hit), (25, Meaning::CommittedTOrEntry), (35, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x32e0,
                j: 0x34dc,
                decision: 51,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(53, Meaning::T), (37, Meaning::Hit)],
                loads: &[(0x3314, Field::Contribution), (0x334c, Field::Base), (0x337c, Field::Geometry), (0x340c, Field::InstanceId)],
                scalars: &[(12, Meaning::Offset), (13, Meaning::Offset), (73, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
