// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 47c46db387f30d7e (wave32, 32-bit node tests: the top level walked by the
// whole wave together, the bottom level per lane): 0x645f_9200_02a6_a43f's ray and query in
// the 32-bit form. The code after X reads the same.
Entry {
    hash: 0x47c4_6db3_87f3_0d7e,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x20 (s[12:15], loaded at 0x608); the root pointer loaded at 0x664
        // from header +48 into a scalar (a root not above 0 skips the walk as a miss, 0x680 to
        // 0x127c). Entered at 0x6f8, the loop head, by falling in from the ray's setup and by
        // back edges from 0xcec, 0x125c and 0x1274; leaves to 0x1290. Top-level node test at
        // 0x750, bottom-level at 0xdf8. Instance mask: +48 above 0x3fffffff (0x948): 0xc0.
        // The cull multiplier at 0xd6c is 1: cull back faces. The opacity bits are the
        // constant 1 (0xd78): force opaque. A triangle is taken at 0 <= t < t max (0x1054,
        // 0x105c) and commits at once (0x107c to 0x10b0); the walk goes on. Committed:
        // triangle pointer v19 and instance pointer v22 (the top level's node pointer s51),
        // t max v12, hit kind v15, the barycentrics v14 and v16 (0 before the walk); v20
        // counts passes from 0 (0x708, 0xe0c), and the code after X takes a count at the cap
        // s47 as a hit. After X the code reads the committed instance's +60 (twice) and +112
        // and the triangle's +48 and +52 or +56.
        Site {
            entry: 0x6f8,
            exit: 0x1290,
            test: 0x750,
            bottom: Some(0xdf8),
            ray: [12, 21, 23, 24, 2, 4, 3],
            view: 0x608,
            roots: &[0x664],
            flags: FORCE_OPAQUE | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xc0,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (19, Meaning::Hit),
                (22, Meaning::Instance),
                (12, Meaning::CommittedTOrEntry),
                (15, Meaning::HitKind),
                (14, Meaning::BaryI),
                (16, Meaning::BaryJ),
                (20, Meaning::Zero),
            ],
            loads: &[
                (0x1334, Field::Base),
                (0x1364, Field::Geometry),
                (0x13ac, Field::InstanceIndex),
                (0x13d0, Field::Base),
                (0x1420, Field::Primitive),
            ],
            body: None,
            group: &[],
        },
    ],
}
