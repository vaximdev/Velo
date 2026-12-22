// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 32ed072b9f845048 (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane). Per thread a ray from a light's
// origin along its normalised direction with t max from the light's record; the output
// is t + 0.04 where a triangle was committed, else the largest float. Closest hit: a
// commit keeps the triangle's node pointer and shortens t max to its t, and the walk
// goes on.
Entry {
    hash: 0x32ed_072b_9f84_5048,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Structure view at table +0x20 (s[12:15], loaded at 0x74); the root pointer
        // loaded at 0xc4 from header +48 into a scalar (a root not above 0 skips the walk
        // as a miss, 0xec). Entered at 0x170, the loop head, by falling in from the
        // direction's setup (0x16c) and by back edges from inside the walk; leaves to
        // 0xcc8. The walk keeps EXEC as at E (each narrowing is put back before the walk
        // goes on or leaves). Top-level node test at 0x1c8 (descriptor base from the
        // view), bottom-level node test at 0x880. Instance mask: +48 against 0xd5000000
        // (0x3bc): 0xd5. The cull multiplier at 0x7f0 is 1: cull back faces. No opaque
        // test on the triangle path: force opaque. A triangle is taken at 0 <= t < t max
        // (0xaec, 0xaf8): t min 0; it sets v7 to its node pointer (0 before the walk) and
        // v4 to t. v14 counts iterations from 0 (0x180, 0x894); the code after X takes
        // a count past 0xfffe as a hit.
        Site {
            entry: 0x170,
            exit: 0xcc8,
            test: 0x1c8,
            bottom: Some(0x880),
            ray: [4, 1, 2, 3, 6, 9, 11],
            view: 0x74,
            roots: &[0xc4],
            flags: FORCE_OPAQUE | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Const(0.0),
            outputs: &[(7, Meaning::Hit), (14, Meaning::Zero), (4, Meaning::CommittedTOrEntry)],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
