// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// dbdbf36298727135 (wave32, 32-bit node tests), 002e93a6cc2aa355's
// (002e93a6cc2aa355) walks and candidate body in a program that traces twice: per thread a
// shadow ray towards a light (trace 1), then, under the lanes the code after it picks from
// their trace-1 results and the light record (s79, 0x88ac), a second ray (trace 2). Each
// trace is Half's pair of copies of the walk: where the light names a slot of the view heap
// (s26 for trace 1, s27 for trace 2, not 0; the descriptor at the byte offset s13 or s17 of
// the heap s[6:7]) a walk of the structure the heap holds there, else a walk of the view at
// table +0x60, which the program loads once (s[24:27] at 0x12e8) for both traces' fixed
// copies (the walks take only its first two dwords; s26 and s27 then hold other values).
// All four are accept-first, cull back faces, mask 0xd5, count a lane's passes from 0 and
// stop at 0xffff (which X takes past 0xfffe as a hit: no cap for the query, `Meaning::Zero`),
// and run the same candidate body for a non-opaque candidate (registers and scheduling
// aside): the light's owner match of the instance (its +52 bits 20-23 and +48 against s37
// and s35 in trace 1, s36 and s35 in trace 2) as one branch for the lanes in the body
// (`s_cbranch_vccnz` of EXEC and the mismatch at 0x2a74, 0x55c4, 0xae80, 0xd9a8: the
// lanes the body runs with at once are those at one candidate instance, `Range::waterfall`,
// its scalar loads making it run once per instance, and the match is the instance's); where
// the owner matches, a candidate past v27 (trace 1) or v29 (trace 2) is rejected when the
// committed hit kind v14 is 0xfe; then the alpha test (the geometry's material record, the
// material's views picked from the view heap in loops over the lanes' values, `lane_loop`,
// a sample of its alpha texture at the hit); v60 all ones commits. The body reads v14
// (against 0xfe at 0x2a94, 0x55e4, 0xaea8, 0xd9d0), which a commit, ending the walk, has not
// set yet: its value at E (`Site::entry_in_body`): 0 in trace 1 (0x1e6c, 0x49c0); in trace 2
// trace 1's committed hit kind, which trace 2's entry leaves as it is (0xa280 to 0xa2b0,
// 0xcda4 to 0xcdd8). After each X the code reads the committed instance's +52, +60 and the
// triangle's +48 and, after trace 1 where the lane hit, again +60 and the triangle's +52 or
// +56. Trace 2 gives no barycentrics (its X reads none); its X writes v14 before any read.
//
// Unread: v55 (a candidate's I, and the walks' scratch), which the walks leave changed, is
// read after X only by the quad permutes at 0xfd40 to 0xfd50 that fetch inactive lanes too,
// under EXEC s41 as put back at 0xfce0: EXEC at 0x88ac, which is s34 as put back at 0x86b8,
// the lanes active at 0x1350, inside which every lane that reaches a walk of either trace
// is. Each of those lanes writes v55 at 0xfcf0 before the permutes; a lane outside them
// never ran a walk.
Entry {
    hash: 0xdbdb_f362_9872_7135,
    unread: &[55],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Trace 1, the heap copy. View: the descriptor at the view-heap slot the light names
        // (s[16:19], loaded at 0x1dc0 from s[6:7] at the byte offset s13; `Site::heap_view`);
        // the root pointer loaded at 0x1e0c (a root not above 0 skips the walk as a miss, to
        // 0x7468). Entered at 0x1e88, the loop head; leaves to 0x7480. Top-level node test at
        // 0x1ee0, bottom-level at 0x2650. Instance mask: +48 against 0xd5000000 (0x20c4): 0xd5.
        // The cull multiplier is 1 (0x25ac): cull back faces. A triangle is taken at v26 <= t
        // (0x28b8) and t < t max (0x28c0). The opaque test (0x2930) is live: no opacity flag.
        // The body runs from 0x2938 to J 0x46e8 (v60 all ones commits). The candidate: t v54,
        // I v55, J v56, triangle pointer v39; in scalars the instance's node pointer s79 and,
        // read only into the addresses of the body's listed loads, its node offset s20, s21.
        // v34 counts the lane's passes from 0 (0x1e98); X takes a count past 0xfffe as a hit
        // (0x74a4).
        Site {
            entry: 0x1e88,
            exit: 0x7480,
            test: 0x1ee0,
            bottom: Some(0x2650),
            ray: [21, 15, 18, 20, 22, 23, 24],
            view: heap(0x1dc0),
            roots: &[0x1e0c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 26, test: 0x28b8 },
            outputs: &[(21, Meaning::CommittedTOrEntry), (28, Meaning::BaryJ), (29, Meaning::BaryI), (30, Meaning::Hit), (31, Meaning::Instance), (34, Meaning::Zero), (14, Meaning::HitKind)],
            loads: &[(0x750c, Field::Contribution), (0x7538, Field::Base), (0x7568, Field::Geometry), (0x76dc, Field::Base), (0x7728, Field::Primitive)],
            body: Some(Body {
                c: 0x2938,
                j: 0x46e8,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (55, Meaning::BaryI), (56, Meaning::BaryJ), (39, Meaning::Hit)],
                loads: &[
                    (0x2968, Field::Contribution), (0x29ac, Field::Base), (0x29dc, Field::Geometry), (0x2a2c, Field::InstanceId),
                    (0x2b0c, Field::Base), (0x2b3c, Field::Geometry), (0x2bb0, Field::Base), (0x2bf8, Field::Primitive),
                    (0x3904, Field::Base), (0x3934, Field::Geometry), (0x39a8, Field::Base), (0x39f0, Field::Primitive),
                ],
                scalars: &[(20, Meaning::Offset), (21, Meaning::Offset), (79, Meaning::Instance)],
            }),
            group: &[],
        },
        // Trace 1, the fixed copy, on the lanes whose light names no slot (0x1dbc). View at
        // table +0x60 (s[24:27], loaded at 0x12e8; its first dwords copied to s[16:17] at
        // 0x4918); the root pointer loaded at 0x4958 (a root not above 0 skips the walk as a
        // miss, to 0x7850). Entered at 0x49d8, the loop head; leaves to 0x7868. Top-level
        // node test at 0x4a30, bottom-level at 0x51a0. Mask 0xd5 (0x4c14), cull multiplier 1
        // (0x50fc), t min v26 (0x5408, t max 0x5410), the opaque test at 0x5480. The body runs
        // from 0x5488 to J 0x7238. The candidate as in the heap copy; the committed instance
        // pointer is v32 here, and v35 counts the passes (0x49e8; X 0x788c).
        Site {
            entry: 0x49d8,
            exit: 0x7868,
            test: 0x4a30,
            bottom: Some(0x51a0),
            ray: [21, 15, 18, 20, 22, 23, 24],
            view: 0x12e8,
            roots: &[0x4958],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 26, test: 0x5408 },
            outputs: &[(21, Meaning::CommittedTOrEntry), (28, Meaning::BaryJ), (29, Meaning::BaryI), (30, Meaning::Hit), (32, Meaning::Instance), (35, Meaning::Zero), (14, Meaning::HitKind)],
            loads: &[(0x78f4, Field::Contribution), (0x7920, Field::Base), (0x7950, Field::Geometry), (0x7ac4, Field::Base), (0x7b10, Field::Primitive)],
            body: Some(Body {
                c: 0x5488,
                j: 0x7238,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (55, Meaning::BaryI), (56, Meaning::BaryJ), (39, Meaning::Hit)],
                loads: &[
                    (0x54b8, Field::Contribution), (0x54fc, Field::Base), (0x552c, Field::Geometry), (0x557c, Field::InstanceId),
                    (0x565c, Field::Base), (0x568c, Field::Geometry), (0x5700, Field::Base), (0x5748, Field::Primitive),
                    (0x6454, Field::Base), (0x6484, Field::Geometry), (0x64f8, Field::Base), (0x6540, Field::Primitive),
                ],
                scalars: &[(20, Meaning::Offset), (21, Meaning::Offset), (79, Meaning::Instance)],
            }),
            group: &[],
        },
        // Trace 2, the heap copy. View: the descriptor at the view-heap slot the light names
        // (s[16:19], loaded at 0xa1f4 from s[6:7] at the byte offset s17); the root pointer
        // loaded at 0xa240 (a root not above 0 skips the walk as a miss, to 0xf848). Entered
        // at 0xa2b0, the loop head; leaves to 0xf850. Top-level node test at 0xa308,
        // bottom-level at 0xaa64. Mask 0xd5 (0xa4e4), cull multiplier 1 (0xa9c4). A triangle
        // is taken at v28 <= t (0xacc8) and t < t max (0xacd0). The opaque test (0xad44) is
        // live. The body runs from 0xad50 to J 0xcb00 (v60 all ones commits). The candidate:
        // t v54, I v57, J v56, triangle pointer v39; in scalars the instance's node pointer
        // s50 and, read only into the addresses of the body's listed loads, its node offset
        // s24, s25 and the mask 0xff of the view's base, s14 (0xad2c). v34 counts the passes
        // (0xa2c0); X takes a count past 0xfffe as a hit (0xf854).
        Site {
            entry: 0xa2b0,
            exit: 0xf850,
            test: 0xa308,
            bottom: Some(0xaa64),
            ray: [23, 20, 21, 22, 24, 25, 26],
            view: heap(0xa1f4),
            roots: &[0xa240],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 28, test: 0xacc8 },
            outputs: &[(23, Meaning::CommittedTOrEntry), (30, Meaning::Hit), (32, Meaning::Instance), (34, Meaning::Zero), (14, Meaning::HitKind)],
            loads: &[(0xf8d4, Field::Contribution), (0xf8f8, Field::Base), (0xf92c, Field::Geometry)],
            body: Some(Body {
                c: 0xad50,
                j: 0xcb00,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (57, Meaning::BaryI), (56, Meaning::BaryJ), (39, Meaning::Hit)],
                loads: &[
                    (0xad80, Field::Contribution), (0xadbc, Field::Base), (0xadec, Field::Geometry), (0xae2c, Field::InstanceId),
                    (0xaf1c, Field::Base), (0xaf4c, Field::Geometry), (0xafc0, Field::Base), (0xb008, Field::Primitive),
                    (0xbd1c, Field::Base), (0xbd4c, Field::Geometry), (0xbdc0, Field::Base), (0xbe08, Field::Primitive),
                ],
                scalars: &[(14, Meaning::Offset), (24, Meaning::Offset), (25, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[],
        },
        // Trace 2, the fixed copy (0xa1f0). View at table +0x60 (s[24:27], loaded at 0x12e8,
        // as trace 1's; s25 masked at 0xcd28); the root pointer loaded at 0xcd64 (a root not
        // above 0 skips the walk as a miss, to 0xfb6c). Entered at 0xcdd8, the loop head;
        // leaves to 0xfb78. Top-level node test at 0xce30, bottom-level at 0xd58c. Mask 0xd5
        // (0xd00c), cull multiplier 1 (0xd4ec), t min v28 (0xd7f0, t max 0xd7f8), the opaque
        // test at 0xd86c. The body runs from 0xd878 to J 0xf628. The candidate as in the heap
        // copy, with the node offset in s22, s23 and the mask 0xff in s1 (0xd854); the
        // committed instance pointer is v31 here, and v35 counts the passes (0xcde8; X
        // 0xfb7c).
        Site {
            entry: 0xcdd8,
            exit: 0xfb78,
            test: 0xce30,
            bottom: Some(0xd58c),
            ray: [23, 20, 21, 22, 24, 25, 26],
            view: 0x12e8,
            roots: &[0xcd64],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 28, test: 0xd7f0 },
            outputs: &[(23, Meaning::CommittedTOrEntry), (30, Meaning::Hit), (31, Meaning::Instance), (35, Meaning::Zero), (14, Meaning::HitKind)],
            loads: &[(0xfbfc, Field::Contribution), (0xfc20, Field::Base), (0xfc54, Field::Geometry)],
            body: Some(Body {
                c: 0xd878,
                j: 0xf628,
                decision: 60,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(54, Meaning::T), (57, Meaning::BaryI), (56, Meaning::BaryJ), (39, Meaning::Hit)],
                loads: &[
                    (0xd8a8, Field::Contribution), (0xd8e4, Field::Base), (0xd914, Field::Geometry), (0xd954, Field::InstanceId),
                    (0xda44, Field::Base), (0xda74, Field::Geometry), (0xdae8, Field::Base), (0xdb30, Field::Primitive),
                    (0xe844, Field::Base), (0xe874, Field::Geometry), (0xe8e8, Field::Base), (0xe930, Field::Primitive),
                ],
                scalars: &[(1, Meaning::Offset), (22, Meaning::Offset), (23, Meaning::Offset), (50, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
