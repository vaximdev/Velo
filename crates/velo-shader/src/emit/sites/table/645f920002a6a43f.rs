// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 645f920002a6a43f (wave32, 64-bit node tests), the deferred indirect light's
// gather. Per thread one ray from the pixel's position along an octahedral-decoded direction,
// the origin moved 1e-4 along it, t max the pixel's (10000 when negative): an opaque
// closest-hit walk with no candidate body. The code after X reads whether a triangle was
// committed (or the pass cap was reached), its t, hit kind (against 0xfe: the front face)
// and barycentrics, and through the committed pointers the instance's index and the
// triangle's geometry and primitive (by the pointer's kind).
Entry {
    hash: 0x645f_9200_02a6_a43f,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x20 (s[0:3], loaded at 0x610); the root pointer loaded at 0x6b4 from
        // header +48. Entered at 0x708 (from 0x6fc); 0x700, which puts EXEC back, only by the
        // back edge from 0xea4; leaves to 0xea8, which puts back the EXEC saved before the walk
        // (s17, 0x6b0). Node test at 0x984. Instance mask: +48 above 0x3fffffff (0xaec), bits
        // 30-31: 0xc0. The cull multiplier at 0xc5c is 1: cull back faces. The opacity bits are
        // the constant 1 (0xc60): force opaque. A triangle is taken at 0 <= t < t max (0xcfc,
        // 0xd0c) and commits at once (0xd28 to 0xd60); the walk goes on. Committed: triangle
        // pointer v21 and instance pointer v22 (0 before the walk), t max v17, hit kind v18,
        // the barycentrics v19 and v20 (I and J over the denominator; 0 before the walk); v37
        // is all ones when the pass cap s13 was reached (0x8e8). After X the code reads the
        // committed instance's +60 (twice) and +112 and the triangle's +48 and +52 or +56.
        Site {
            entry: 0x708,
            exit: 0xea8,
            test: 0x984,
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
                (22, Meaning::Instance),
                (17, Meaning::CommittedTOrEntry),
                (18, Meaning::HitKind),
                (19, Meaning::BaryI),
                (20, Meaning::BaryJ),
                (37, Meaning::Zero),
            ],
            loads: &[
                (0xf44, Field::Base),
                (0xf74, Field::Geometry),
                (0xfbc, Field::InstanceIndex),
                (0xfe8, Field::Base),
                (0x1034, Field::Primitive),
            ],
            body: None,
            group: &[],
        },
    ],
}
