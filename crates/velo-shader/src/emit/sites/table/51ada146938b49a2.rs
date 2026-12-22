// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 51ada146938b49a2 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane). Per thread a shadow ray from the
// pixel's position, moved along its normal, towards the light (direction the negated
// constant vector at +0x110 of the constant buffer at table +0, the same in every lane;
// t max a float made from a root constant; t min a hundredth of a value read from the
// pixel's record, in v7, which no walk writes). By a uniform root constant either the
// first structure's query, then the second structure's for the lanes it missed that the
// test before it does not settle; or the second structure's query alone. Each walk is a
// first-hit search with no candidate body: a commit keeps the triangle's node pointer
// and takes the lane out of the walk. The code after a walk reads its pointer only for
// its kind (bit 2: a triangle or another node type) and against 0 for no hit.
Entry {
    hash: 0x51ad_a146_938b_49a2,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // First structure: view at table +0x80 (s[0:3], loaded at 0x620); the root pointer
        // loaded at 0x66c from header +48 into s33 (a root not above 0 skips the walk as a
        // miss, 0x688 to 0x1218). Entered at 0x6c0, the loop head, by falling in from the
        // ray's setup and by back edges from 0xcbc, 0x11fc and 0x1214; leaves to 0x1218.
        // Top-level node test at 0x718, bottom-level at 0xdc8. Ray as the node test names
        // it: t max v22 (a copy of v11 made at 0x6a0), origin v4 v5 v6, direction v8 v9
        // v10. Instance mask: the instance's bit 31 of +48 (0x90c): mask bit 7. The cull
        // multiplier, bits 2-3 of v33 (0x1018), is folded to 0 at 0xd40: no culling. No
        // opaque test on the triangle path (force opaque); a commit ends the lane's walk
        // (0x1054: accept the first hit). A triangle is taken at v7 <= t (0x1040) and t <
        // t max (0x104c). The committed pointer is v14 (0 before the walk).
        Site {
            entry: 0x6c0,
            exit: 0x1218,
            test: 0x718,
            bottom: Some(0xdc8),
            ray: [22, 4, 5, 6, 8, 9, 10],
            view: 0x620,
            roots: &[0x66c],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0x80,
            tmin: Tmin::Reg { reg: 7, test: 0x1040 },
            outputs: &[(14, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
        // Second structure after the first: view at table +0x20 (s[4:7], loaded at 0x5dc);
        // the root pointer loaded at 0x1250 from header +48 into s33 (a root not above 0
        // skips the walk, 0x1288 to 0x1e20). Entered at 0x12c0, the loop head, by falling
        // in and by back edges from 0x18c4, 0x1e04 and 0x1e1c; leaves to 0x1e20. Node test
        // at 0x1318, bottom-level at 0x19d0. The ray: t max v11, origin v4 v5 v6, direction
        // v8 v9 v10. Mask: bit 30 of the instance's +48 (0x150c): mask bit 6. The cull
        // multiplier is 1 (0x1948): cull back faces. Force opaque, first hit as the first
        // walk; a triangle is taken at v7 <= t (0x1c48) and t < t max (0x1c54). The committed
        // pointer is v13 (0 before the walk).
        Site {
            entry: 0x12c0,
            exit: 0x1e20,
            test: 0x1318,
            bottom: Some(0x19d0),
            ray: [11, 4, 5, 6, 8, 9, 10],
            view: 0x5dc,
            roots: &[0x1250],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0x40,
            tmin: Tmin::Reg { reg: 7, test: 0x1c48 },
            outputs: &[(13, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
        // Second structure alone: the same view load; the root pointer loaded at 0x1efc
        // from header +48 into s27 (a root not above 0 skips the walk, 0x1f34 to 0x2ad0).
        // Entered at 0x1f70, the loop head, by falling in and by back edges from 0x2ab4
        // and 0x2acc; leaves to 0x2ad0. Node test at 0x1fc8, bottom-level at 0x2680. The
        // ray as the site before. Mask bit 30 (0x21bc); cull multiplier 1 (0x25f8): cull
        // back faces; a triangle is taken at v7 <= t (0x28f8) and t < t max (0x2904). The
        // committed pointer is v12 (0 before the walk).
        Site {
            entry: 0x1f70,
            exit: 0x2ad0,
            test: 0x1fc8,
            bottom: Some(0x2680),
            ray: [11, 4, 5, 6, 8, 9, 10],
            view: 0x5dc,
            roots: &[0x1efc],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0x40,
            tmin: Tmin::Reg { reg: 7, test: 0x28f8 },
            outputs: &[(12, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
