// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// irradiance probe with far traversal (wave32, 64-bit node test). Per thread a shadow
// ray from the probe's position towards the light (direction the negated constant
// vector at +0x110 of the constant buffer, t max the constant at +0x44): a near query,
// then, when it missed and the far distance is past the near one, a far query against
// the second structure from the moved origin with what is left of t max. Each walk
// keeps the committed triangle's node pointer in v7 (0 before the walk) and leaves at
// the first commit; the code after it reads only whether v7 is 0.
Entry {
    hash: 0xf607_780a_a8e5_02d0,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Near: structure view at table +0x80 (s[20:23], loaded at 0x5c); the root pointer
        // loaded at 0x384 from header +48. The loop is entered at 0x438 (from 0x428);
        // 0x430, which puts EXEC back, is reached only by its back edge from 0xb34; the
        // walk leaves to 0xb38. Instance mask: the instance's bit 30 of +48 (0x7d0), mask
        // bit 6. The cull multiplier folded at 0x940 is 0: no culling. The triangle path
        // commits without an opaque test (force opaque) and a commit ends the lane's walk
        // (0x9f8, 0xb28: accept the first hit). A triangle is taken at 0 <= t < t max
        // (0x9d8, 0x9f0): t min 0.
        Site {
            entry: 0x438,
            exit: 0xb38,
            test: 0x688,
            bottom: None,
            ray: [14, 16, 47, 17, 19, 21, 5],
            view: 0x5c,
            roots: &[0x384],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0x40,
            tmin: Tmin::Const(0.0),
            outputs: &[(7, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
        // Far: structure view at table +0x60 (s[0:3], loaded at 0xb58); the root pointer
        // loaded at 0xbc4. Entered at 0xc30 (from 0xc24); 0xc28 only by the back edge
        // from 0x133c; leaves to 0x1340. Mask bit 6 (0xfc8). The cull multiplier at
        // 0x1148 is -1: with the instance's flags (no cull disable, clockwise front) a
        // positive denominator, a front face, is rejected: cull front faces. Force opaque,
        // first hit and t min 0 as the near walk.
        Site {
            entry: 0xc30,
            exit: 0x1340,
            test: 0xe80,
            bottom: None,
            ray: [46, 14, 15, 9, 17, 18, 13],
            view: 0xb58,
            roots: &[0xbc4],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_FRONT_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0x40,
            tmin: Tmin::Const(0.0),
            outputs: &[(7, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
