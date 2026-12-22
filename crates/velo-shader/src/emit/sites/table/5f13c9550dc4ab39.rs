// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// irradiance probe shadow traversal (wave32, 64-bit node test, one query). Per thread a shadow
// ray from the probe's position towards the light (direction the negated constant vector
// at +0x110 of the constant buffer at table +0, t max the constant at +0x44): one query
// against the structure at table +0x80. The walk keeps the committed triangle's node
// pointer in v10 (0 before the walk) and leaves at the first commit; the code after it
// reads only whether v10 is 0.
Entry {
    hash: 0x5f13_c955_0dc4_ab39,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Structure view at table +0x80 (s[16:19], loaded at 0x5c); the root pointer loaded
        // at 0x17c from header +48. The loop is entered at 0x3c8 (from 0x3bc); 0x3c0, which
        // puts EXEC back, is reached only by its back edge from 0xacc; the walk leaves to
        // 0xad0. Node test at 0x618. Instance mask: the instance's bit 30 of +48 (0x760),
        // mask bit 6. The cull multiplier (bits 2-3 of v15, 0x968) is folded to 0 at 0x8d8:
        // no culling. The triangle path commits without an opaque test (force opaque) and a
        // commit ends the lane's walk (0x990, 0x998: accept the first hit). A triangle is
        // taken at 0 <= t (0x970) and t < t max (0x988): t min 0.
        Site {
            entry: 0x3c8,
            exit: 0xad0,
            test: 0x618,
            bottom: None,
            ray: [12, 16, 41, 46, 24, 40, 23],
            view: 0x5c,
            roots: &[0x17c],
            flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH,
            lane_flags: None,
            mask: 0x40,
            tmin: Tmin::Const(0.0),
            outputs: &[(10, Meaning::Hit)],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
