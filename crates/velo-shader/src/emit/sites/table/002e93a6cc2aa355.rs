// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 002e93a6cc2aa355 (wave32, 32-bit node tests). Per thread one shadow ray towards
// a light, in one of two copies of the walk: where the light names a slot of the view heap
// (s29 not 0, the descriptor at the byte offset s24 of the heap s[6:7]), a walk of the
// structure the heap holds there; else a walk of the view at table +0x60. Both are
// accept-first, cull back faces, mask 0xd5, cap a lane's passes at 0xffff (v31, which X
// takes past 0xfffe as a hit), and run the same alpha-test candidate body for a
// non-opaque candidate: it reads the instance's +52, +60, +48 and the triangle's +48 and
// +52 or +56, the geometry's material record (the title buffer at table +0x100), picks the
// material's views from the view heap in loops over the lanes' values (`lane_loop`: one
// pass per distinct descriptor, as for a texture's size at 0x3148) and samples its alpha
// texture at the hit; v60 all ones commits. Its scalar loads make it run once per
// candidate instance (`Range::waterfall`). The body reads the committed hit kind v39
// (against 0xfe at 0x29a0), which a commit, ending the walk, has not set yet: its value at
// E (`Site::entry_in_body`). After each X the code reads the committed instance's +52,
// +60, +48 and, where the lane hit, again +60 and the triangle's +52 or +56.
//
// Unread: v51 (the walk's LDS stack offset) and v54 (a candidate's t), which the walks
// leave changed, are read after X only by quad permutes that fetch inactive lanes too
// (0x8550 to 0x857c), under EXEC s41 as restored at 0x8394: the lanes active before
// 0x12c4, where every lane that reaches a walk is. A lane the walk ran in writes v54
// right after X (1.0 at 0x7240 and 0x75f0, under the walk's EXEC) and, being active
// there, v51 at 0x8544 before the permutes; a lane inactive at the permutes never ran a
// walk.
Entry {
    hash: 0x002e_93a6_cc2a_a355,
    unread: &[51, 54],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0: the heap copy. View: the descriptor at the view-heap slot the light names
        // (s[24:27], loaded at 0x1ce8 from s[6:7] at the byte offset s24; `Site::heap_view`);
        // the root pointer loaded at 0x1d4c (a root not above 0 skips the walk as a miss, to
        // 0x7220). Entered at 0x1db0, the loop head; leaves to 0x7230. Top-level node test at
        // 0x1e08, bottom-level at 0x2568. Instance mask: +48 against 0xd5000000 (0x1fec): 0xd5.
        // The cull multiplier is 1 (0x24cc): cull back faces. A triangle is taken at v25 <= t
        // (0x27d0) and t < t max (0x27d8). The opaque test (0x284c) is live: no opacity flag.
        // The body runs from 0x2858 to J 0x4550 (v60 all ones commits). The candidate: t v54,
        // I v55, J v56, triangle pointer v38; in scalars the instance's node pointer s94 and,
        // read only into the addresses of the body's listed loads, s0, s28, s29. v31 counts
        // the lane's passes from 0; X takes a count past 0xfffe as a hit.
        Site {
            entry: 0x1db0,
            exit: 0x7230,
            test: 0x1e08,
            bottom: Some(0x2568),
            ray: [20, 17, 18, 19, 21, 22, 23],
            view: heap(0x1ce8),
            roots: &[0x1d4c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 25, test: 0x27d0 },
            outputs: &[(20, Meaning::CommittedTOrEntry), (27, Meaning::BaryJ), (28, Meaning::BaryI), (29, Meaning::Hit), (31, Meaning::Zero), (32, Meaning::Instance), (39, Meaning::HitKind)],
            loads: &[(0x72b8, Field::Contribution), (0x72e4, Field::Base), (0x7314, Field::Geometry), (0x7468, Field::Base), (0x74b4, Field::Primitive)],
            body: Some(Body {
                c: 0x2858,
                j: 0x4550,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (55, Meaning::BaryI), (56, Meaning::BaryJ), (38, Meaning::Hit)],
                loads: &[
                    (0x2888, Field::Contribution), (0x28c4, Field::Base), (0x28f4, Field::Geometry), (0x292c, Field::InstanceId),
                    (0x2a0c, Field::Base), (0x2a3c, Field::Geometry), (0x2aa8, Field::Base), (0x2af0, Field::Primitive),
                    (0x37bc, Field::Base), (0x37ec, Field::Geometry), (0x3858, Field::Base), (0x38a0, Field::Primitive),
                ],
                scalars: &[(0, Meaning::Offset), (28, Meaning::Offset), (29, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1: the fixed copy, for a light that names no slot (0x1ce4). View at table +0x60
        // (s[24:27], loaded at 0x4780); the root pointer loaded at 0x47e0 (a root not above 0
        // skips the walk as a miss, to 0x75d0). Entered at 0x4848, the loop head; leaves to
        // 0x75e0. Top-level node test at 0x48a0, bottom-level at 0x5000. Instance mask: +48
        // against 0xd5000000 (0x4a84): 0xd5. The cull multiplier is 1 (0x4f64): cull back
        // faces. A triangle is taken at v25 <= t (0x5268) and t < t max (0x5270). The opaque
        // test (0x52e4) is live: no opacity flag. The body runs from 0x52f0 to J 0x6fe8 (v60
        // all ones commits). The candidate as at site 0; the committed instance pointer is
        // in v34 here. v31 counts the lane's passes from 0; X takes a count past 0xfffe as a
        // hit.
        Site {
            entry: 0x4848,
            exit: 0x75e0,
            test: 0x48a0,
            bottom: Some(0x5000),
            ray: [20, 17, 18, 19, 21, 22, 23],
            view: 0x4780,
            roots: &[0x47e0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 25, test: 0x5268 },
            outputs: &[(20, Meaning::CommittedTOrEntry), (27, Meaning::BaryJ), (28, Meaning::BaryI), (29, Meaning::Hit), (31, Meaning::Zero), (34, Meaning::Instance), (39, Meaning::HitKind)],
            loads: &[(0x7668, Field::Contribution), (0x7694, Field::Base), (0x76c4, Field::Geometry), (0x7818, Field::Base), (0x7864, Field::Primitive)],
            body: Some(Body {
                c: 0x52f0,
                j: 0x6fe8,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (55, Meaning::BaryI), (56, Meaning::BaryJ), (38, Meaning::Hit)],
                loads: &[
                    (0x5320, Field::Contribution), (0x535c, Field::Base), (0x538c, Field::Geometry), (0x53c4, Field::InstanceId),
                    (0x54a4, Field::Base), (0x54d4, Field::Geometry), (0x5540, Field::Base), (0x5588, Field::Primitive),
                    (0x6254, Field::Base), (0x6284, Field::Geometry), (0x62f0, Field::Base), (0x6338, Field::Primitive),
                ],
                scalars: &[(0, Meaning::Offset), (28, Meaning::Offset), (29, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
