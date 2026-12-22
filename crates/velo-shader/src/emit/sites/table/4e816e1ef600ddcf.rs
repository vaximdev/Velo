// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 4e816e1ef600ddcf (wave64, 64-bit node test), the shadow mask's traced lights at
// full resolution: per thread one shadow ray from the pixel toward a point of its light, t max
// the distance to it (clipped to the light's box). First hit: a commit keeps the triangle's
// node pointer and takes the lane out of the walk, as Checkerboard's (559d) does.
//
// Unread: v7, which the walk uses for an instance's matrix (0x193c). The walk's lanes lie
// in EXEC s[24:25] (saved at 0xce0, put back at 0x1c70); under it the code after X writes
// v7 at 0x1c80 before reading it at 0x1c9c, and again at 0x1dec before the first lane's
// read of it at 0x1dfc, whose lane (the first of s[80:81] and EXEC, 0x1de8) is one of those
// that wrote it; at 0x1e7c it reads v7 in every lane but takes it only in s[80:81] and
// s[24:25], written at 0x1e70. Lanes outside s[24:25] never ran the walk.
Entry {
    hash: 0x4e81_6e1e_f600_ddcf,
    unread: &[7],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Structure view at table +0x60 (s[4:7], loaded at 0x138c); the root pointer loaded at
        // 0x1414 from header +48. Entered at 0x1460 (from 0x1450); 0x1458, which puts EXEC
        // back, only by the back edge from 0x1c14; leaves to 0x1c18, which puts back the EXEC
        // saved before the walk (s[12:13], 0x13d4). Node test at 0x1700: t max v8, origin v47
        // v48 v49, direction v50 v51 v5 (copies of v6 v66 v62 and v11 v12 v52, made again on
        // leaving an instance). Instance mask: +48 above 0x3fffffff (0x186c), bits 30-31:
        // 0xc0. The cull multiplier at 0x19f8 is 1: cull back faces. No opaque test on the
        // triangle path (0x1a58-0x1ad0): force opaque. A triangle is taken at 0 <= t < t max
        // (0x1aa0, 0x1ab4): t min 0; it sets v9 to its node pointer (0 before the walk) and v8
        // to t, and the lane leaves the walk (v31 0, 0x1c08: accept the first hit). s11
        // counts the wave's passes from 0 (0x162c); past 0xfffe v34 is all ones, which the
        // code after X takes as a hit: 0 for the query. Nothing reads structure memory after
        // X: the code reads v9 only as 0, a triangle or another node, and v8.
        Site {
            entry: 0x1460,
            exit: 0x1c18,
            test: 0x1700,
            bottom: None,
            ray: [8, 47, 48, 49, 50, 51, 5],
            view: 0x138c,
            roots: &[0x1414],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xc0,
            tmin: Tmin::Const(0.0),
            outputs: &[(9, Meaning::Hit), (34, Meaning::Zero), (8, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
