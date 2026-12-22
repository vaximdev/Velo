// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// be1e7049f0bd75d0 (wave64, 64-bit node tests): c446's code (the programs differ only
// in the two salt words at 0x0 and 0xc), and so its site.
Entry {
    hash: 0xbe1e_7049_f0bd_75d0,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // As c446's site.
        Site {
            entry: 0x710,
            exit: 0xeb0,
            test: 0x988,
            bottom: None,
            ray: [17, 28, 29, 30, 31, 32, 33],
            view: 0x610,
            roots: &[0x6b4],
            flags: FORCE_OPAQUE | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xc0,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (21, Meaning::Hit),
                (23, Meaning::Instance),
                (17, Meaning::CommittedTOrEntry),
                (18, Meaning::HitKind),
                (19, Meaning::BaryI),
                (20, Meaning::BaryJ),
                (37, Meaning::Zero),
            ],
            loads: &[
                (0xf4c, Field::Base),
                (0xf7c, Field::Geometry),
                (0xfc4, Field::InstanceIndex),
                (0xff0, Field::Base),
                (0x103c, Field::Primitive),
            ],
            body: None,
            group: &[],
        },
    ],
}
