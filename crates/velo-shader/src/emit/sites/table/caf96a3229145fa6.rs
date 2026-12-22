// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// caf96a3229145fa6 (wave64, 64-bit node tests): per thread one ray whose direction
// components are neither NaN nor infinite (0x21c0 to 0x225c), from v37 v38 v41 along v31 v33
// v32, t max v42 (a length and a margin, 10000 where negative, 0x23a8). A closest-hit
// search: a commit keeps the triangle and shortens t max, and the walk goes on. A
// non-opaque candidate runs an alpha-test body: it reads the candidate instance's +52 and
// +60 and the triangle's +48, +52 or +56, the geometry's record (s[20:23] at the
// contribution plus the geometry), fetches the triangle's corners' texture coordinates
// (index and vertex buffers picked from the table s[8:9] by the record's +12 and +16), and
// samples the material's alpha texture there; v69 all ones commits. After X the code reads
// the committed instance's +52, +60 (three times), +112, and the triangle's +48 (twice)
// and +52 or +56.
//
// A wave64 program: on the host each console wave is two host waves of 32. The query and
// the body are per lane, and the thread group is whole console waves (`whole_waves`).
//
// Own lanes: three first lanes' reads in the body take a value of the lane's own
// candidate from the first of the lanes the console runs the body with, which in the
// 64-bit form are any whose walks have a candidate at one pass, not those of one geometry:
// the index buffer's header word (v79, loaded through the lane's own index buffer in a
// loop over the lanes' values at 0x2b78; s16 at 0x2bc8, which the index fetches' offsets
// add, 0x2bcc and 0x2c8c); the vertex buffer's pick (the record's +16 times 32, v77; s0
// at 0x2de8, the offset of the descriptor load at 0x2df4, `s_load_dwordx4 s[0:3], s[8:9],
// s0`, whose dwords only the corner fetches read, as their resource, 0x2e14 to 0x2f08); and
// the stride bits of that buffer's +12 (v76; s14 at 0x2e3c, read by the corner offsets'
// `v_mad_u32_u24` at 0x2e40, 0x2e8c, 0x2edc). Where the lanes in the body together have
// their candidates in geometries with other buffers, the console fetched every such lane's
// corners through the first lane's; each lane takes its own (`own_lane_check`, and its
// own vertex buffer per lane, `resource::Waterfall::loads`), as the code after X does for
// the committed hit, whose fetches pick both buffers in loops over the lanes' values (the
// record's +12 from 0x3568, its +16 at 0x3818 and 0x39a0) and add the header word per lane
// (0x35b8).
Entry {
    hash: 0xcaf9_6a32_2914_5fa6,
    unread: &[],
    own_lanes: &[0x2bc8, 0x2de8, 0x2e3c],
    unrolled: &[],
    sites: &[
        // View at table +0x60 (s[0:3], loaded at 0x227c); the root pointer loaded at 0x233c
        // from header +48. Entered at 0x23c8 (from 0x23b8); 0x23c0, which puts EXEC back,
        // only by the back edge from 0x320c; leaves to 0x3210, which puts back the EXEC saved
        // before the walk (s[44:45], 0x22d0). Node test at 0x2630: t max v42, origin v46 v48
        // v51, direction v45 v47 v49 (copies of v37 v38 v41 and v31 v33 v32, made again on
        // leaving an instance, 0x25c8 to 0x25dc). Instance mask: +48 against s41 << 24
        // (0x2770), a constant-buffer word's bits (0x230c). The cull multiplier is 0 (the
        // instance's facing bits times 0, 0x28f0): no cull. The opaque test (0x29dc) is
        // live: no opacity flag. A triangle is taken at 0 <= t (0x2984) and t < t max
        // (0x2994): t min 0. The body runs from 0x29e8 to J 0x30a4 (v69 all ones commits). The
        // candidate: t v59, I v67, J v68, triangle pointer v34, instance pointer v35.
        // Committed: triangle pointer v43, instance pointer v44, t max v42, the barycentrics
        // v39 and v40. s43 counts the wave's passes from 0 (0x2584); past 0xfffe v57 is all
        // ones, which the code after X takes as a hit (0x3244): 0 for the query.
        Site {
            entry: 0x23c8,
            exit: 0x3210,
            test: 0x2630,
            bottom: None,
            ray: [42, 46, 48, 51, 45, 47, 49],
            view: 0x227c,
            roots: &[0x233c],
            flags: 0,
            lane_flags: None,
            mask: mask_s(41),
            tmin: Tmin::Const(0.0),
            outputs: &[
                (43, Meaning::Hit),
                (44, Meaning::Instance),
                (42, Meaning::CommittedTOrEntry),
                (39, Meaning::BaryI),
                (40, Meaning::BaryJ),
                (57, Meaning::Zero),
            ],
            loads: &[
                (0x32a0, Field::Contribution),
                (0x32cc, Field::Base),
                (0x32fc, Field::Geometry),
                (0x3348, Field::Base),
                (0x3378, Field::Geometry),
                (0x33c4, Field::InstanceIndex),
                (0x33f4, Field::Base),
                (0x3434, Field::Primitive),
            ],
            body: Some(Body {
                c: 0x29e8,
                j: 0x30a4,
                decision: 69,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (59, Meaning::T),
                    (67, Meaning::BaryI),
                    (68, Meaning::BaryJ),
                    (34, Meaning::Hit),
                    (35, Meaning::Instance),
                ],
                loads: &[
                    (0x2a1c, Field::Contribution),
                    (0x2a48, Field::Base),
                    (0x2a78, Field::Geometry),
                    (0x2b08, Field::Base),
                    (0x2b50, Field::Primitive),
                ],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
