// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 559d9f0184e15fe3 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane), the shadow mask's traced lights. Per
// thread one shadow ray from the pixel toward a jittered point of its tile's light, t max
// the distance to it. First hit: a commit keeps the triangle's node pointer and takes
// the lane out of the walk. Until 2026-12-11 only a local replacement shader (made from
// the translation) ran it on a host structure; without one it read title memory that
// nothing builds, and the shadows it makes were missing.
Entry {
    hash: 0x559d_9f01_84e1_5fe3,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Structure view at table +0x60 (s[4:7], loaded at 0x13d8); the root pointer
        // loaded at 0x143c from header +48 into a scalar (a root not above 0 skips the
        // walk as a miss, 0x1460 to 0x20b0). Entered at 0x14a8, the loop head, by falling
        // in from the ray's setup (0x14a4) and by back edges from 0x204c and 0x20a8;
        // leaves to 0x20b8. Top-level node test at 0x1500 (descriptor base from the
        // view), bottom-level node test at 0x1c28. The ray at E is the node test's: t max
        // v15, origin v11 v14 v13, direction v28 v20 v59 (copies of v18 v19 v53 made just
        // before E; the walk rewrites them with the object-space ray and puts them back).
        // Instance mask: +48 above 0x3fffffff (0x16f8), bits 30-31: 0xc0. The cull
        // multiplier: the instance's flags' sign (0x1b68-0x1b88) times the constant 1
        // (0x1ba0): cull back faces. No opaque test on the triangle path (0x1e60-0x1ec4):
        // force opaque. A triangle is taken at 0 <= t < t max (0x1e98, 0x1eb0): t min 0;
        // it sets v17 to its node pointer (0 before the walk) and v15 to t, and the lane
        // leaves the walk (0x1fb4-0x2000: accept the first hit). v24 counts iterations
        // from 0 (0x1498, 0x1c3c); the code after X takes a count past 0xfffe as a hit.
        Site {
            entry: 0x14a8,
            exit: 0x20b8,
            test: 0x1500,
            bottom: Some(0x1c28),
            ray: [15, 11, 14, 13, 28, 20, 59],
            view: 0x13d8,
            roots: &[0x143c],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xc0,
            tmin: Tmin::Const(0.0),
            outputs: &[(17, Meaning::Hit), (24, Meaning::Zero), (15, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
