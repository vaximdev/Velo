// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 0873f80dd84a3c5c (wave32, 64-bit node test). Per thread a shadow ray from the
// pixel's position, moved along its normal by a distance h the pixel's record holds,
// towards the light (direction the negated constant vector at +0x110 of the constant
// buffer at table +0, the same in every lane; t max a root constant; t min a hundredth
// of h, in v7, which no walk writes). By a uniform root constant either the first
// structure's query, then the second structure's for the lanes it missed that the
// shadow test before it does not settle; or the second structure's query alone. Each
// walk keeps the committed triangle's node pointer (0 before the walk), leaves at the
// first commit, and the code after it reads the pointer only to form 0 for none, 1 for
// a triangle and 2 for another node type (its bit 2) and to test that against 0. The
// node tests' descriptors are constants made in the walk; the nodes' addresses are the
// view's base address shifted plus the node pointer.
Entry {
    hash: 0x0873_f80d_d84a_3c5c,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // First structure: view at table +0x80 (s[0:3], loaded at 0x62c); the root
        // pointer loaded at 0x6b0 from header +48. Entered at 0x6e0 (from 0x6d4); 0x6d8,
        // which puts EXEC back, only by the back edge from 0xddc; leaves to 0xde0, which
        // puts back the EXEC saved before the walk. Ray as the node test at 0x930 names
        // it, copied from the prologue's before E. Instance mask: bit 31 of the
        // instance's +48 (0xa78), mask bit 7. The cull multiplier at 0xbe8 is 0: no
        // culling. No opaque test on the triangle path (force opaque); a commit ends the
        // lane's walk (0xca0: accept the first hit). A triangle is taken at
        // v7 <= t (0xc80) and t < t max. The committed pointer is v15.
        Site {
            entry: 0x6e0,
            exit: 0xde0,
            test: 0x930,
            bottom: None,
            ray: [18, 21, 23, 26, 19, 22, 24],
            view: 0x62c,
            roots: &[0x6b0],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0x80,
            tmin: Tmin::Reg { reg: 7, test: 0xc80 },
            outputs: &[(15, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
        // Second structure, alone: view at table +0x20 (s[4:7], loaded at 0x5dc); the
        // root pointer loaded at 0xec0. Entered at 0xf30 (from 0xf24); 0xf28 only by the
        // back edge from 0x162c; leaves to 0x1630, which puts EXEC back. Node test at
        // 0x1180. Mask: bit 30 (0x12c8), mask bit 6. The cull multiplier at 0x1438 is 1:
        // a negative denominator, a back face, is rejected: cull back faces. Force opaque,
        // first hit as the first walk; t min v7 (0x14d0). The committed pointer is v14.
        Site {
            entry: 0xf30,
            exit: 0x1630,
            test: 0x1180,
            bottom: None,
            ray: [8, 18, 20, 12, 44, 19, 25],
            view: 0x5dc,
            roots: &[0xec0],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0x40,
            tmin: Tmin::Reg { reg: 7, test: 0x14d0 },
            outputs: &[(14, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
        // Second structure after the first: the same view load as the site before; the
        // root pointer loaded at 0xe30. Entered at 0x1660 (from 0xe8c); 0x1658 only by
        // the back edge from 0x1d6c; leaves to 0x1d70, which puts EXEC back. Node test at
        // 0x18b0. Mask bit 30 (0x19f8); cull multiplier 1 (0x1b78): cull back faces; t min
        // v7 (0x1c10). The committed pointer is v14. This walk writes registers the first
        // one writes, among them v15; the lanes that hit at the first site skip this one
        // and read the first site's v15 after it.
        Site {
            entry: 0x1660,
            exit: 0x1d70,
            test: 0x18b0,
            bottom: None,
            ray: [8, 21, 22, 23, 24, 25, 44],
            view: 0x5dc,
            roots: &[0xe30],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0x40,
            tmin: Tmin::Reg { reg: 7, test: 0x1c10 },
            outputs: &[(14, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
