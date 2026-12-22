// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// a1b20bc47e3c9597 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane), the directional light's distant shadow,
// one wave per tile of 8 x 4 pixels: per pixel (sites 0 and 1), then for its neighbour
// across its 2 x 2 (both coordinates' bit 0 flipped; sites 2 and 3), a ray from the
// pixel's position moved off the surface and 4096 back along the light's direction (the
// root constants s18, s22, s62), traced along it through the view
// at table +0x60 (sites 0 and 2) and, on the lanes whose hit the code after it does not
// take (no hit, or a caster whose record marks it and whose hit is not past the pixel's
// distance), through the view at table +0x20 (sites 1 and 3). The four walks are the
// sun-shadow template, as in 17829ac71aab4e8d (the temporal upsample's two): mask 0xa0,
// back faces culled, an alpha-test candidate body run once per candidate instance
// (`Range::waterfall`), accept the first hit, a pass count from 0 with the cap 0xffff that
// nothing after X reads. After sites 0 and 2 the code reads the committed instance's +52
// and +60 and the triangle's +48; after sites 1 and 3 only the hit and its t.
Entry {
    hash: 0xa1b2_0bc4_7e3c_9597,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x60 (s[80:83], loaded at 0x780; its base copied to s[36:37]); the
        // root pointer loaded at 0x7f8 into s92 (a root not above 0 skips the walk as a
        // miss, 0x8bc to 0x1718). Entered at 0x908, the loop head; leaves to 0x1720.
        // Top-level node test at 0x96c, bottom-level at 0x1050: t max v27, origin v12 v17
        // v18, direction v14 v15 v16. Mask: +48 against 0xa0000000 (0xb5c). The cull
        // multiplier: the constant 1 (0xfcc): cull back faces. A triangle is taken at v22 <=
        // t (0x12c0) and t < t max. The body runs from 0x1318 to the compare at 0x1524 (v43
        // all ones commits); it reads the candidate's t v45 and triangle pointer v29, and in
        // scalars the instance's node pointer s92 and its node offset s[40:41]. v26 counts
        // passes from 0 (cap compare at 0x1644). Committed: triangle v24, instance v25, t max
        // v27. After X: the instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x908,
            exit: 0x1720,
            test: 0x96c,
            bottom: Some(0x1050),
            ray: [27, 12, 17, 18, 14, 15, 16],
            view: 0x780,
            roots: &[0x7f8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 22, test: 0x12c0 },
            outputs: &[(24, Meaning::Hit), (25, Meaning::Instance), (27, Meaning::CommittedTOrEntry), (26, Meaning::Zero)],
            loads: &[(0x1778, Field::Contribution), (0x1798, Field::Base), (0x17c4, Field::Geometry)],
            body: Some(Body {
                c: 0x1318,
                j: 0x1524,
                decision: 43,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(45, Meaning::T), (29, Meaning::Hit)],
                loads: &[(0x134c, Field::Contribution), (0x1384, Field::Base), (0x13b4, Field::Geometry), (0x144c, Field::InstanceId)],
                scalars: &[(40, Meaning::Offset), (41, Meaning::Offset), (92, Meaning::Instance)],
            }),
            group: &[],
        },
        // View at table +0x20 (s[76:79], loaded at 0x790; its base copied to s[36:37] at
        // 0x1900); the root pointer loaded at 0x1934 into s93 (a root not above 0 skips the
        // walk, 0x1968 to 0x27a8). Entered at 0x19a0, the loop head; leaves to 0x27a8.
        // Top-level node test at 0x1a04, bottom-level at 0x20e8: t max v21, origin v12 v17
        // v18, direction v14 v15 v16. Mask 0xa0 (0x1bf4); the cull multiplier the constant 1
        // (0x2064). A triangle is taken at v20 <= t (0x2358) and t < t max. The body runs
        // from 0x23b0 to the compare at 0x25bc (v42 all ones commits); it reads the
        // candidate's t v44 and triangle pointer v28, and in scalars s93 and s[40:41]. v26
        // counts passes from 0 (cap compare at 0x26d4). Committed: triangle v25, t max v21.
        Site {
            entry: 0x19a0,
            exit: 0x27a8,
            test: 0x1a04,
            bottom: Some(0x20e8),
            ray: [21, 12, 17, 18, 14, 15, 16],
            view: 0x790,
            roots: &[0x1934],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 20, test: 0x2358 },
            outputs: &[(25, Meaning::Hit), (21, Meaning::CommittedTOrEntry), (26, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x23b0,
                j: 0x25bc,
                decision: 42,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(44, Meaning::T), (28, Meaning::Hit)],
                loads: &[(0x23e4, Field::Contribution), (0x241c, Field::Base), (0x244c, Field::Geometry), (0x24e4, Field::InstanceId)],
                scalars: &[(40, Meaning::Offset), (41, Meaning::Offset), (93, Meaning::Instance)],
            }),
            group: &[],
        },
        // The neighbour, near: view at table +0x60 (s[80:83], loaded at 0x780); the root
        // pointer loaded at 0x2c10 into s87 (0x2ccc skips to 0x3b28). Entered at 0x2d18;
        // leaves to 0x3b30. Top-level node test at 0x2d7c, bottom-level at 0x3460: t max v28,
        // origin v17 v18 v19, direction v14 v15 v16. Mask 0xa0 (0x2f6c); the cull multiplier
        // the constant 1 (0x33dc). A triangle is taken at v23 <= t (0x36d0) and t < t max.
        // The body runs from 0x3728 to the compare at 0x3934 (v44 all ones commits); it reads
        // the candidate's t v46 and triangle pointer v30, and in scalars s87 and s[16:17].
        // v27 counts passes (cap compare at 0x3a54). Committed: triangle v25, instance v26,
        // t max v28. After X: the instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x2d18,
            exit: 0x3b30,
            test: 0x2d7c,
            bottom: Some(0x3460),
            ray: [28, 17, 18, 19, 14, 15, 16],
            view: 0x780,
            roots: &[0x2c10],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 23, test: 0x36d0 },
            outputs: &[(25, Meaning::Hit), (26, Meaning::Instance), (28, Meaning::CommittedTOrEntry), (27, Meaning::Zero)],
            loads: &[(0x3b88, Field::Contribution), (0x3ba8, Field::Base), (0x3bd4, Field::Geometry)],
            body: Some(Body {
                c: 0x3728,
                j: 0x3934,
                decision: 44,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(46, Meaning::T), (30, Meaning::Hit)],
                loads: &[(0x375c, Field::Contribution), (0x3794, Field::Base), (0x37c4, Field::Geometry), (0x385c, Field::InstanceId)],
                scalars: &[(16, Meaning::Offset), (17, Meaning::Offset), (87, Meaning::Instance)],
            }),
            group: &[],
        },
        // The neighbour, far: view at table +0x20 (s[76:79], loaded at 0x790); the root
        // pointer loaded at 0x3d40 into s86 (0x3d74 skips to 0x4bb8). Entered at 0x3db0;
        // leaves to 0x4bb8. Top-level node test at 0x3e14, bottom-level at 0x44f8: t max v22,
        // origin v17 v18 v19, direction v14 v15 v16. Mask 0xa0 (0x4004); the cull multiplier
        // the constant 1 (0x4474). A triangle is taken at v21 <= t (0x4768) and t < t max.
        // The body runs from 0x47c0 to the compare at 0x49cc (v43 all ones commits); it reads
        // the candidate's t v45 and triangle pointer v29, and in scalars s86 and s[16:17].
        // v27 counts passes (cap compare at 0x4ae4). Committed: triangle v26, t max v22.
        Site {
            entry: 0x3db0,
            exit: 0x4bb8,
            test: 0x3e14,
            bottom: Some(0x44f8),
            ray: [22, 17, 18, 19, 14, 15, 16],
            view: 0x790,
            roots: &[0x3d40],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 21, test: 0x4768 },
            outputs: &[(26, Meaning::Hit), (22, Meaning::CommittedTOrEntry), (27, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x47c0,
                j: 0x49cc,
                decision: 43,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(45, Meaning::T), (29, Meaning::Hit)],
                loads: &[(0x47f4, Field::Contribution), (0x482c, Field::Base), (0x485c, Field::Geometry), (0x48f4, Field::InstanceId)],
                scalars: &[(16, Meaning::Offset), (17, Meaning::Offset), (86, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
