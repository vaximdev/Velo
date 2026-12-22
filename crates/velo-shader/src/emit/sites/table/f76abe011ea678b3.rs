// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// f76abe011ea678b3 (wave64, 64-bit node tests), the screen
// probes' rays as 9ac4 traces them (its sites in other registers, the views at other places of
// the table). A lane is one ray of a screen probe: its origin the probe's position moved 1e-4
// along the direction, its direction decoded from the ray's word, t max from a cascade search
// (10000 when negative); lanes whose origin or direction is NaN or infinite trace nothing.
// Site 0 traces the structure at table +0x20: a closest-hit search that culls back faces, the
// instance's flags and the triangle's opaque bit deciding opacity as D3D12 does, a non-opaque
// candidate going to a body that reads a record of a title buffer at the candidate instance's
// contribution plus its geometry index and decides by its flag bits whether to commit, keeping
// the nearest t of some rejected classes in registers of its own. After it the code reads the
// committed instance's contribution and index and the triangle's geometry and primitive. Then,
// by the uniform s[26:27] (0x278), on the lanes with no hit (or capped) the structure at table
// +0x80 is traced (site 1) and on the others the same structure again (site 2), both with
// every triangle non-opaque and no culling, a body inside one block that keeps the nearest
// front face's t and commits a back face. Each walk counts its passes in a scalar from 0 and
// leaves at the cap s68 (a constant-buffer word, loaded at 0x5a4), setting a flag all ones
// that the code after X reads: the query has no cap, and the flag is 0, as 9ac4's.
//
// A wave64 program: on the host each console wave is two host waves of 32. The queries and
// the bodies are per lane (no first lane's read, no LDS access in them); the stack marks the
// code before each E writes to LDS (0x824, 0x1658, 0x1fa8) stay, read by nothing.
Entry {
    hash: 0xf76a_be01_1ea6_78b3,
    unread: &[],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // View at table +0x20 (s[0:3], loaded at 0x744); the root pointer loaded at 0x7ec from
        // header +48. Entered at 0x868 (from 0x858); 0x860, which puts EXEC back, only by the
        // back edge from 0x12ec; leaves to 0x12f0, which puts back the EXEC saved before the
        // walk (s[48:49], 0x808). Node test at 0xad0: t max v25, origin v23 v24 v37, direction
        // v39 v41 v42 (copies of v13 v14 v15 and v6 v7 v8, made again on leaving an instance).
        // Instance mask: +48 against 0xda000000 (0xc14). The cull multiplier at 0xd90 is 1:
        // cull back faces. The opacity bits are the instance's flags (0xd88) and the triangle's
        // opaque bit decides with them (0xe58, 0xe74), as D3D12 does: no opacity flag; an
        // opaque triangle commits without the body. A triangle is taken at 0 <= t < t max
        // (0xe24, 0xe34). A commit does not end the walk. The body runs from 0xea8 to the
        // select at 0x117c, which commits where v62 is all ones. Committed: triangle pointer
        // v28 and instance pointer v32 (0 before the walk, 0x834 and 0x838), t max v25, hit
        // kind v26, the barycentrics v27 and v31 (0 before the walk; the candidate's I and J
        // over the denominator, 0xe7c and 0xe60); v44 is all ones when the iteration cap was
        // reached (0xa4c). The candidate: t v46, triangle pointer v17, instance pointer v18
        // (its hit kind, v56, and barycentrics, v54 and v55, only the select at J reads). The
        // body reads the candidate instance's +52, +60 (twice) and +48 (twice), its triangle's
        // +48 and +52 or +56; after X the code reads the committed instance's +52, +60 (three
        // times) and +112 and the triangle's +48 (twice) and +52 or +56.
        Site {
            entry: 0x868,
            exit: 0x12f0,
            test: 0xad0,
            bottom: None,
            ray: [25, 23, 24, 37, 39, 41, 42],
            view: 0x744,
            roots: &[0x7ec],
            flags: CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xda,
            tmin: Tmin::Const(0.0),
            outputs: &[
                (28, Meaning::Hit),
                (32, Meaning::Instance),
                (25, Meaning::CommittedTOrEntry),
                (26, Meaning::HitKind),
                (27, Meaning::BaryI),
                (31, Meaning::BaryJ),
                (44, Meaning::Zero),
            ],
            loads: &[
                (0x13a0, Field::Contribution),
                (0x13cc, Field::Base),
                (0x13fc, Field::Geometry),
                (0x1448, Field::Base),
                (0x1478, Field::Geometry),
                (0x14cc, Field::InstanceIndex),
                (0x14f8, Field::Base),
                (0x153c, Field::Primitive),
            ],
            body: Some(Body {
                c: 0xea8,
                j: 0x117c,
                decision: 62,
                commit: Commit::Eq(u32::MAX),
                candidates: &[
                    (46, Meaning::T),
                    (17, Meaning::Hit),
                    (18, Meaning::Instance),
                ],
                loads: &[
                    (0xedc, Field::Contribution),
                    (0xf08, Field::Base),
                    (0xf38, Field::Geometry),
                    (0xfd4, Field::InstanceId),
                    (0x1054, Field::Base),
                    (0x10a0, Field::Primitive),
                    (0x111c, Field::InstanceId),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // The structure at table +0x80 (s[32:35], loaded at 0x108) from the probe's position,
        // on the lanes site 0 did not hit; the root pointer loaded at 0x15e4. Entered at 0x1678
        // (from 0x1668); 0x1670 only by the back edge from 0x1dfc; leaves to 0x1e00, which puts
        // EXEC back (s[50:51], 0x1654). Node test at 0x18ec. Instance mask: any bit of +48's top
        // byte (0x1a2c): 0xff. The cull multiplier at 0x1b98 is 0: no culling. The opacity bits
        // are the constant 2 (0x1b9c): force non-opaque. A triangle is taken at 0 <= t < t max
        // (0x1c2c, 0x1c3c). The non-opaque path is code inside one block: it keeps the nearest
        // front face's t in v25 (10000 before the walk) and commits a back face. The body runs
        // from 0x1c9c to the select at 0x1cb0, which takes the candidate's triangle pointer
        // where the hit kind v47 is not 0xfe. Before the body the walk has the kind from the
        // denominator's sign in v47 and the instance's counter-clockwise bit in v49, which the
        // body XORs together. Committed: triangle pointer v28 (0 before the walk), t max v24
        // (10000), cap flag v46. The candidate: t v43, the kind v47, the bit v49 (0: the
        // query's front face holds the instance's winding), triangle pointer v26. Nothing reads
        // structure memory outside the walk but the root.
        Site {
            entry: 0x1678,
            exit: 0x1e00,
            test: 0x18ec,
            bottom: None,
            ray: [24, 31, 33, 40, 30, 32, 35],
            view: 0x108,
            roots: &[0x15e4],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(28, Meaning::Hit), (24, Meaning::CommittedTOrEntry), (46, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x1c9c,
                j: 0x1cb0,
                decision: 47,
                commit: Commit::Ne(0xfe),
                candidates: &[
                    (43, Meaning::T),
                    (47, Meaning::HitKind),
                    (49, Meaning::Zero),
                    (26, Meaning::Hit),
                ],
                loads: &[],
                scalars: &[],
            }),
            group: &[],
        },
        // The structure of site 1 again, on the lanes site 0 hit (not capped): the view load of
        // site 1 (its base read again at 0x1f08); the root pointer loaded at 0x1f34. Entered at
        // 0x1fc8 (from 0x1fb8); 0x1fc0 only by the back edge from 0x274c; leaves to 0x2750,
        // which puts EXEC back (s[36:37], 0x1fa4). Node test at 0x223c. Mask 0xff (0x237c); no
        // culling (0x24e8); force non-opaque (0x24ec); t min 0 (0x257c, 0x258c). As site 1:
        // the body, from 0x25ec to the select at 0x2600, keeps the nearest front face's t in
        // v27 (10000) and commits where the hit kind v49 is not 0xfe, a back face; it XORs the
        // instance's counter-clockwise bit v51 into the kind from the denominator's sign v49
        // itself. Committed: triangle pointer v30 (0), t max v26 (10000), cap flag v48. The
        // candidate: t v45, the kind v49, the bit v51 (0), triangle pointer v28.
        Site {
            entry: 0x1fc8,
            exit: 0x2750,
            test: 0x223c,
            bottom: None,
            ray: [26, 33, 35, 42, 32, 34, 37],
            view: 0x108,
            roots: &[0x1f34],
            flags: FORCE_NON_OPAQUE,
            lane_flags: None,
            mask: 0xff,
            tmin: Tmin::Const(0.0),
            outputs: &[(30, Meaning::Hit), (26, Meaning::CommittedTOrEntry), (48, Meaning::Zero)],
            loads: &[],
            body: Some(Body {
                c: 0x25ec,
                j: 0x2600,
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
    ],
}
