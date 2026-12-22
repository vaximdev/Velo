// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 9ac4b1d124bf5473 (wave32, 64-bit node tests),
// f22a's program without its far structure: no sphere, so its sites 1 and 3 (the structure at
// s5-table +0x20) are gone; its site 2 is site 0 here and its sites 4 and 5 are sites 1 and 2.
// A lane is one ray of a screen probe: its origin the probe's position moved 1e-4 along the
// direction, its direction decoded from the ray's word, t max from a cascade search (10000
// when negative); lanes whose origin or direction is NaN or infinite trace nothing. Site 0
// traces the structure at +0x60: a closest-hit search that culls back faces, the instance's
// flags and the triangle's opaque bit deciding opacity as D3D12 does, a non-opaque candidate
// going to a body that reads a record of a title buffer at the candidate instance's
// contribution plus its geometry index and decides by its flag bits whether to commit,
// keeping the nearest t of some rejected classes (some with the instance's ID or a word of the
// record index and primitive index) in registers of its own for the code after X. After it
// the code reads the committed instance's contribution and index and the triangle's geometry
// and primitive (by the pointer's kind). Then, where the probe's word has bit 28 clear
// (0x2a8, 0x2f8), on the lanes with no hit the structure at +0xc0 is traced (site 1) and on
// the lanes with a hit the same structure again (site 2), both from the probe's position:
// both with every triangle non-opaque and no culling, a body inside one block that keeps
// the nearest front face's t and commits a back face, as f22a's sites 4 and 5. Each walk
// counts its passes in a scalar from 0 and leaves at the cap s32 (a constant-buffer word,
// loaded at 0x60c), setting a flag all ones that the code after X reads (after site 0 a
// capped lane takes the loads and goes on to site 1): the query has no cap, and the flag is
// 0, as f22a's.
Entry {
    hash: 0x9ac4_b1d1_24bf_5473,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x60 (s[0:3], loaded at 0x7b4); the root pointer loaded at 0x84c from
        // header +48. Entered at 0x8d0 (from 0x8c4); 0x8c8, which puts EXEC back, only by the
        // back edge from 0x142c; leaves to 0x1430, which puts back the EXEC saved before the
        // walk (s21, 0x8b0). Node test at 0xb7c. Instance mask: +48 against 0xda000000
        // (0xce4). The cull multiplier at 0xe68 is 1: cull back faces. The opacity bits are
        // the instance's flags (0xe60) and the triangle's opaque bit decides with them
        // (0xf58, 0xf84), as D3D12 does: no opacity flag; an opaque triangle commits without
        // the body. A triangle is taken at 0 <= t < t max (0xf04, 0xf14). A commit does not
        // end the walk. The body runs from 0xf90 to the select at 0x128c, which commits where
        // v65 is all ones. Committed: triangle pointer v33 and instance pointer v34 (0 before
        // the walk, 0x810 and 0x80c), t max v27, hit kind v32, the barycentrics v28 and v29
        // (0 before the walk; the candidate's I and J over the denominator, 0xf60 and 0xf40);
        // v46 is all ones when the iteration cap was reached (0xac8). The candidate: t v48,
        // triangle pointer v18, instance pointer v24 (its hit kind, v58, and barycentrics,
        // v56 and v57, only the select at J reads). The body reads the candidate instance's
        // +52, +60 (twice) and +48 (twice), its triangle's +48 and +52 or +56; after X the
        // code reads the committed instance's +52, +60 (three times) and +112 and the
        // triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x8d0,
            exit: 0x1430,
            test: 0xb7c,
            bottom: None,
            ray: [27, 36, 38, 45, 26, 35, 39],
            view: 0x7b4,
            roots: &[0x84c],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (33, Meaning::Hit),
                (34, Meaning::Instance),
                (27, Meaning::CommittedTOrEntry),
                (32, Meaning::HitKind),
                (28, Meaning::BaryI),
                (29, Meaning::BaryJ),
                (46, Meaning::Zero),
            ],
            loads: &[
                (0x1508, Field::Contribution),
                (0x1534, Field::Base),
                (0x1568, Field::Geometry),
                (0x15b8, Field::Base),
                (0x15ec, Field::Geometry),
                (0x1648, Field::InstanceIndex),
                (0x167c, Field::Base),
                (0x16c8, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xf90,
                j: 0x128c,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (48, Meaning::T),
                    (18, Meaning::Hit),
                    (24, Meaning::Instance),
                ],
                loads: &[
                    (0xfcc, Field::Contribution),
                    (0xff8, Field::Base),
                    (0x102c, Field::Geometry),
                    (0x10d0, Field::InstanceId),
                    (0x1154, Field::Base),
                    (0x11b0, Field::Primitive),
                    (0x122c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // The structure at table +0xc0 (s[20:23], loaded at 0x1714) from the probe's position,
        // on the lanes site 0 did not hit; the root pointer loaded at 0x1790. Entered at
        // 0x1818 (from 0x180c); 0x1810 only by the back edge from 0x202c; leaves to 0x2030,
        // which puts EXEC back (s23, 0x17f8). Node test at 0x1ab8. Instance mask: any bit of
        // +48's top byte (0x1c1c): 0xff. The cull multiplier at 0x1d98 is 0: no culling. The
        // opacity bits are the constant 2 (0x1d9c): force non-opaque. A triangle is taken at
        // 0 <= t < t max (0x1e34, 0x1e44). The non-opaque path is code inside one block: it
        // keeps the nearest front face's t in v27 (10000 before the walk) and commits a back
        // face. The body runs from 0x1eac to the select at 0x1ec8, which takes the
        // candidate's triangle pointer where the hit kind v49 is not 0xfe. Before the body
        // the walk has the kind from the denominator's sign in v49 and the instance's
        // counter-clockwise bit in v51, which the body XORs together. Committed: triangle
        // pointer v30 (0 before the walk), t max v26 (10000), cap flag v48. The candidate:
        // t v45, the kind v49, the bit v51 (0: the query's front face holds the instance's
        // winding), triangle pointer v28. Nothing reads structure memory outside the walk but
        // the root.
        Site {
            entry: 0x1818,
            exit: 0x2030,
            test: 0x1ab8,
            bottom: None,
            ray: [26, 33, 35, 42, 32, 34, 37],
            view: 0x1714,
            roots: &[0x1790],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(30, Meaning::Hit), (26, Meaning::CommittedTOrEntry), (48, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x1eac,
                j: 0x1ec8,
                decision: 49,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (45, Meaning::T),
                    (49, Meaning::HitKind),
                    (51, Meaning::Zero),
                    (28, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
        // The structure of site 1 again, on the lanes site 0 hit (not capped): the view load of
        // site 1 (its base read again at 0x214c); the root pointer loaded at 0x2178. Entered at
        // 0x2200 (from 0x21f4); 0x21f8 only by the back edge from 0x297c; leaves to 0x2980,
        // which puts EXEC back (s21, 0x21e0). Node test at 0x246c. Mask 0xff (0x25ac); no
        // culling (0x2714); force non-opaque (0x2718); t min 0 (0x27ac, 0x27bc). As site 1:
        // the body, from 0x281c to the select at 0x2830, keeps the nearest front face's t in
        // v29 (10000) and commits where the hit kind v51 is not 0xfe, a back face; it XORs
        // the instance's counter-clockwise bit v53 into the kind from the denominator's sign
        // v51 itself. Committed: triangle pointer v32 (0), t max v28 (10000), cap flag v50.
        // The candidate: t v47, the kind v51, the bit v53 (0), triangle pointer v30.
        Site {
            entry: 0x2200,
            exit: 0x2980,
            test: 0x246c,
            bottom: None,
            ray: [28, 35, 37, 44, 34, 36, 39],
            view: 0x1714,
            roots: &[0x2178],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(32, Meaning::Hit), (28, Meaning::CommittedTOrEntry), (50, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x281c,
                j: 0x2830,
                decision: 51,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (47, Meaning::T),
                    (51, Meaning::HitKind),
                    (53, Meaning::Zero),
                    (30, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
