// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 02737aba304c298a (wave32, 32-bit node tests: the top level walked by the whole wave
// together, the bottom level per lane). Per thread eight rays (the loop from 0x150 to the count
// of 8 at 0xfec) from a record's position, or a point moved along its frame, along directions
// spread around its normal; the thread stores the largest t of the rays that hit a back face
// where more than 6 of the 8 did, else 0. One walk of the view at table +0x00 per ray: a
// closest-hit search that culls nothing and takes only opaque triangles (the instance's flags
// and the triangle's opaque bit as D3D12 decides; a non-opaque triangle goes nowhere: cull
// non-opaque). The walk counts its node tests from 0 and stops the bottom level past 0xfffe;
// the code after X counts a ray that committed nothing and whose count passed 0xfffe as a
// back-face hit: the query has no cap, the count is 0.
Entry {
    hash: 0x0273_7aba_304c_298a,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x00 (s[16:19], loaded at 0x98); the root pointer loaded at 0x374 from
        // header +48. Entered at 0x3f8; leaves to 0xfc0. Top-level node test at 0x450,
        // bottom-level at 0xb08: t max v25 (min(1, the record's), 0x368), origin v24 v23 v22,
        // direction v37 v36 v35 (copied at 0x3dc to 0x3e4). Mask: +48 against 0xd5000000
        // (0x644). The cull multiplier at 0xa78 is 0: no culling. Only a triangle that the
        // instance's flags (0xa6c) and its opaque bit (0xd44, 0xd54) make opaque is tested
        // (0xd7c): cull non-opaque. A triangle is taken at v26 <= t (0xda4; the record's half
        // converted at 0x3c4, which the walk does not write) and t < t max (0xdac). A commit
        // does not end the walk. Committed: triangle pointer v28 (0 before the walk), t max
        // v25, hit kind v18 (0xfe for a front face from the denominator's sign and the
        // instance's counter-clockwise bit, 0xdc0 to 0xde0; the previous ray's on a miss),
        // node-test count v33 (0 before the walk). After X the code reads v28 only against 0,
        // v18 against 0xfe, v25 and v33.
        Site {
            entry: 0x3f8,
            exit: 0xfc0,
            test: 0x450,
            bottom: Some(0xb08),
            ray: [25, 24, 23, 22, 37, 36, 35],
            view: 0x98,
            roots: &[0x374],
            flags: CULL_NON_OPAQUE,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 26, test: 0xda4 },
            outputs: &[
                (28, Meaning::Hit),
                (25, Meaning::CommittedTOrEntry),
                (18, Meaning::HitKind),
                (33, Meaning::Zero),
            ],
            loads: &[],
            body: None,
            group: &[],
        },
    ],
}
