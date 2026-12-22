// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// b0f711280e298008 (wave32, 32-bit node tests: the top level walked by the whole
// wave together, the bottom level per lane). Per thread a shadow ray from the pixel towards
// the light over a segment (t max the segment's length), traced through the structure view
// at table +0x40 (sites 0 and 2) and, on the lanes that left without a hit, through the
// view at table +0x20 (sites 1 and 3); then the same over a second segment along the
// second direction (sites 2 and 3, after the light-record tests that pass). The code after
// each walk reads the instance's contribution and the triangle's geometry index through the
// committed pointers, for the record that decides the shadow. Four walks of one template, no
// candidate body: a commit ends the lane's walk (accept the first hit), and the triangle
// path commits every triangle the culls keep, opaque or not. The ray's flags are a per-lane
// register (v15 = 0x204 | v14, v14 32 or 0xa0): the walk takes its front-face cull from bits
// 4-5 and its non-opaque cull from the 0x80 of v14 (as CULL_NON_OPAQUE). The origin is v70
// v71 v72 and the direction v73 v74 v75 at every site (the direction set again before
// site 2). Each walk counts its passes from 0 with the cap 0xffff; the code after X takes a
// count past 0xfffe as a hit.
Entry {
    hash: 0xb0f7_1128_0e29_8008,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Near, first segment: view at table +0x40 (s[20:23], loaded at 0x1990); the root
        // pointer loaded at 0x1a40 from header +48 into s70 (a root not above 0 skips the walk
        // as a miss, 0x1a78 to 0x2654). Entered at 0x1ab0, the loop head, by falling in from
        // the setup and by back edges from 0x20a4, 0x2634 and 0x264c; leaves to 0x2660.
        // Top-level node test at 0x1b08, bottom-level at 0x21b8. The ray: t max v40, origin
        // v70 v71 v72, direction v73 v74 v75. Instance mask: +48 above 0x3fffffff (0x1d00):
        // bits 30-31, 0xc0. The cull multiplier (0x20ec, from v15's bits 4-5, at least -1) is
        // -1: cull front faces. A triangle is taken at v79 <= t (0x2474) and t < t max; it
        // sets the committed triangle v35, the instance v36 (the walk's node pointer s70) and
        // t max v40. v39 counts passes from 0 (cap compare at 0x2594). After X: the instance's
        // +52 and +60 and the triangle's +48.
        Site {
            entry: 0x1ab0,
            exit: 0x2660,
            test: 0x1b08,
            bottom: Some(0x21b8),
            ray: [40, 70, 71, 72, 73, 74, 75],
            view: 0x1990,
            roots: &[0x1a40],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_FRONT_FACING_TRIANGLES | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(15),
            mask: 0xc0,
            tmin: Tmin::Reg { reg: 79, test: 0x2474 },
            outputs: &[(35, Meaning::Hit), (36, Meaning::Instance), (40, Meaning::CommittedTOrEntry), (39, Meaning::Zero)],
            loads: &[(0x26e0, Field::Contribution), (0x2708, Field::Base), (0x2738, Field::Geometry)],
            body: None,
            group: &[],
        },
        // Far, first segment, for the lanes the near walk left without a hit: view at table
        // +0x20 (s[52:55], loaded at 0x2758); the root pointer loaded at 0x27a0 into s77 (a
        // root not above 0 skips the walk, to 0x33a8 area). Entered at 0x2808, the loop head;
        // back edges from 0x2dfc, 0x3384 and 0x339c; leaves to 0x33b0. Node test at 0x2860,
        // bottom-level at 0x2f10. The ray: t max v33. Mask 0xc0 (0x2a58); the cull as the
        // site before (0x2e44). A triangle is taken at v32 <= t (0x31cc) and t < t max; it
        // sets v35, v36 (s77) and t max v33. v37 counts passes (cap compare at 0x32e4). After
        // X as the site before (0x3428, 0x344c, 0x3480).
        Site {
            entry: 0x2808,
            exit: 0x33b0,
            test: 0x2860,
            bottom: Some(0x2f10),
            ray: [33, 70, 71, 72, 73, 74, 75],
            view: 0x2758,
            roots: &[0x27a0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_FRONT_FACING_TRIANGLES | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(15),
            mask: 0xc0,
            tmin: Tmin::Reg { reg: 32, test: 0x31cc },
            outputs: &[(35, Meaning::Hit), (36, Meaning::Instance), (33, Meaning::CommittedTOrEntry), (37, Meaning::Zero)],
            loads: &[(0x3428, Field::Contribution), (0x344c, Field::Base), (0x3480, Field::Geometry)],
            body: None,
            group: &[],
        },
        // Near, second segment: view as the first site (0x1990); the root pointer loaded at
        // 0x3a64 into s37. Entered at 0x3af8, the loop head; back edges from 0x40f4, 0x467c
        // and 0x4694; leaves to 0x46a8. Node test at 0x3b50, bottom-level at 0x4208. The ray:
        // t max v79 (set at 0x3a74), origin v70 v71 v72, direction v73 v74 v75 (set again at
        // 0x36b4). Mask 0xc0 (0x3d50); the cull from v15 (0x4140). A triangle is taken at
        // v18 <= t (0x44c4) and t < t max; it sets the triangle v19, the instance v20 (s37)
        // and t max v79. v36 counts passes (cap compare at 0x45dc). After X: 0x4710, 0x4738,
        // 0x4768.
        Site {
            entry: 0x3af8,
            exit: 0x46a8,
            test: 0x3b50,
            bottom: Some(0x4208),
            ray: [79, 70, 71, 72, 73, 74, 75],
            view: 0x1990,
            roots: &[0x3a64],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_FRONT_FACING_TRIANGLES | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(15),
            mask: 0xc0,
            tmin: Tmin::Reg { reg: 18, test: 0x44c4 },
            outputs: &[(19, Meaning::Hit), (20, Meaning::Instance), (79, Meaning::CommittedTOrEntry), (36, Meaning::Zero)],
            loads: &[(0x4710, Field::Contribution), (0x4738, Field::Base), (0x4768, Field::Geometry)],
            body: None,
            group: &[],
        },
        // Far, second segment, for the lanes the near walk left without a hit: view as the
        // second site (0x2758); the root pointer loaded at 0x47c0 into s36. Entered at
        // 0x4828, the loop head; back edges from 0x4e24, 0x53ac and 0x53c4; leaves to 0x53d8.
        // Node test at 0x4880, bottom-level at 0x4f38. The ray: t max v17. Mask 0xc0
        // (0x4a80); the cull from v15 (0x4e70). A triangle is taken at v16 <= t (0x51f4) and
        // t < t max; it sets v19, v20 (s36) and t max v17. v35 counts passes (cap compare at
        // 0x530c). After X: 0x5438, 0x545c, 0x5490.
        Site {
            entry: 0x4828,
            exit: 0x53d8,
            test: 0x4880,
            bottom: Some(0x4f38),
            ray: [17, 70, 71, 72, 73, 74, 75],
            view: 0x2758,
            roots: &[0x47c0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_FRONT_FACING_TRIANGLES | SKIP_PROCEDURAL_PRIMITIVES,
            lane_flags: Some(15),
            mask: 0xc0,
            tmin: Tmin::Reg { reg: 16, test: 0x51f4 },
            outputs: &[(19, Meaning::Hit), (20, Meaning::Instance), (17, Meaning::CommittedTOrEntry), (35, Meaning::Zero)],
            loads: &[(0x5438, Field::Contribution), (0x545c, Field::Base), (0x5490, Field::Geometry)],
            body: None,
            group: &[],
        },
    ],
}
