// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// c44697c4f620d86e (wave64, 64-bit node tests), the indirect diffuse's gather of the
// pixels the screen probes left: per pixel whose lighting record is set and whose ray is
// finite, one ray from the pixel's position moved 1e-4 along the decoded direction, t max a
// cascade's distance (10000 when negative). A closest-hit search: a commit keeps the triangle
// and shortens t max, and the walk goes on. After X the code reads the committed hit's kind,
// t, barycentrics and the instance's +112 and the triangle's geometry and primitive.
Entry {
    hash: 0xc446_97c4_f620_d86e,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x20 (s[0:3], loaded at 0x610); the root pointer loaded at 0x6b4 from
        // header +48. Entered at 0x710 (from 0x704); 0x708, which puts EXEC back, only by the
        // back edge from 0xeac; leaves to 0xeb0, which puts back the EXEC saved before the walk
        // (s[34:35], 0x678). Node test at 0x988: t max v17, origin v28 v29 v30, direction v31
        // v32 v33 (copies of v11 v12 v13 and v3 v2 v4, made again on leaving an instance).
        // Instance mask: +48 above 0x3fffffff (0xaf4), bits 30-31: 0xc0. The cull multiplier
        // at 0xc68 is 1: cull back faces. No opaque test on the triangle path (0xcc0-0xd6c):
        // force opaque. A triangle is taken at 0 <= t < t max (0xd04, 0xd14): t min 0. A
        // commit sets v21 to the triangle's pointer and v23 to the instance's (0 before the
        // walk), v17 to t, v18 to the hit kind and v19, v20 to the barycentrics (0 before the
        // walk). v37 is all ones once the passes reach the constant-buffer cap s13 (0x8f0),
        // which the code after X takes as no gather: 0 for the query. After X the code reads
        // the committed instance's +60 (twice) and +112, the triangle's +48 and its +52 or +56.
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
