// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 17829ac71aab4e8d (wave32, 32-bit node tests: the top
// level walked by the whole wave together, the bottom level per lane), the directional
// light's distant shadow for one pixel of each 2 x 2 of a tile. A ray from the pixel's
// position, moved off the surface and 4096 back along the light's direction (the root
// constants s10, s14, s18), traced along it: through the view at table +0x60 (site 0)
// and, on the lanes whose hit the code after it does not take (no hit, or a caster whose
// record marks it and whose hit is not past the pixel's distance), through the view at
// table +0x20 (site 1). Both walks are the sun-shadow template: mask 0xa0, back faces
// culled, the instance's flags and the triangle's opaque bit routing a candidate to an
// alpha-test body (a texel of the material's mask at the hit against the record's
// threshold, the material's index through v_readfirstlane and scalar loads: the body runs
// once per candidate instance, `Range::waterfall`), and a commit, opaque or by the body,
// ends the walk: accept the first hit. Each walk counts its passes from 0 and leaves at the
// cap 0xffff; nothing after X reads the count. After site 0 the code reads the committed
// instance's +52 and +60 and the triangle's +48; after site 1 only the hit and its t.
Entry {
    hash: 0x1782_9ac7_1aab_4e8d,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x60 (s[56:59], loaded at 0x7ec); the root pointer loaded at 0x88c
        // from header +48 into s94 (a root not above 0 skips the walk as a miss, 0x910 to
        // 0x17d4). Entered at 0x970, the loop head; leaves to 0x17d8. Top-level node test at
        // 0x9d4, bottom-level at 0x1110: t max v30, origin v19 v20 v21, direction v17 v18
        // v22. Mask: +48 against 0xa0000000 (0xbc4). The cull multiplier: the instance's
        // flags' sign times the constant 1 (0x1084): cull back faces. A triangle is taken at
        // v25 <= t (0x1380) and t < t max. The body runs from 0x13d8 to the compare at 0x15dc
        // (v46 all ones commits); it reads the candidate's t v48 and triangle pointer v33,
        // and in scalars the instance's node pointer s94 and its node offset s[12:13]. v31
        // counts passes from 0 (cap compare at 0x16fc). Committed: triangle v28, instance
        // v29, t max v30. After X: the instance's +52 and +60 and the triangle's +48.
        Site {
            entry: 0x970,
            exit: 0x17d8,
            test: 0x9d4,
            bottom: Some(0x1110),
            ray: [30, 19, 20, 21, 17, 18, 22],
            view: 0x7ec,
            roots: &[0x88c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 25, test: 0x1380 },
            outputs: &[(28, Meaning::Hit), (29, Meaning::Instance), (30, Meaning::CommittedTOrEntry), (31, Meaning::Zero)],
            loads: &[(0x1830, Field::Contribution), (0x1850, Field::Base), (0x187c, Field::Geometry)],
            body: Some(Body {
                c: 0x13d8,
                j: 0x15dc,
                decision: 46,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(48, Meaning::T), (33, Meaning::Hit)],
                loads: &[(0x140c, Field::Contribution), (0x1444, Field::Base), (0x1474, Field::Geometry), (0x150c, Field::InstanceId)],
                scalars: &[(12, Meaning::Offset), (13, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[],
        },
        // View at table +0x20 (s[56:59], loaded at 0x19c4); the root pointer loaded at
        // 0x1a28 into s81 (a root not above 0 skips the walk, 0x1a4c to 0x28f0). Entered at
        // 0x1a98, the loop head; leaves to 0x28f0. Top-level node test at 0x1afc,
        // bottom-level at 0x2238: t max v26, origin v19 v20 v21, direction v17 v18 v22. Mask:
        // +48 against 0xa0000000 (0x1cec). The cull multiplier: the constant 1 (0x21ac): cull
        // back faces. A triangle is taken at v24 <= t (0x24a8) and t < t max. The body runs
        // from 0x2500 to the compare at 0x2704 (v45 all ones commits); it reads the
        // candidate's t v47 and triangle pointer v32, and in scalars s81 and s[12:13]. v30
        // counts passes from 0 (cap compare at 0x281c). Committed: triangle v28, t max v26
        // (the walk keeps no instance pointer: nothing after X reads one).
        Site {
            entry: 0x1a98,
            exit: 0x28f0,
            test: 0x1afc,
            bottom: Some(0x2238),
            ray: [26, 19, 20, 21, 17, 18, 22],
            view: 0x19c4,
            roots: &[0x1a28],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xa0,
            tmin: Tmin::Reg { reg: 24, test: 0x24a8 },
            outputs: &[(28, Meaning::Hit), (26, Meaning::CommittedTOrEntry), (30, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x2500,
                j: 0x2704,
                decision: 45,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(47, Meaning::T), (32, Meaning::Hit)],
                loads: &[(0x2534, Field::Contribution), (0x256c, Field::Base), (0x259c, Field::Geometry), (0x2634, Field::InstanceId)],
                scalars: &[(12, Meaning::Offset), (13, Meaning::Offset), (81, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
