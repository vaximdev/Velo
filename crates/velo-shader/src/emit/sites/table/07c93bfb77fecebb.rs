// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 07c93bfb77fecebb (wave64, 64-bit node tests), the full-rate sibling of 002e93a6cc2aa355: per
// thread one shadow ray towards a light, in one of two copies of the walk, where the light
// names a slot of the view heap (s33 not 0, the descriptor at the byte offset s21 of the heap
// s[6:7]) a walk of the structure the heap holds there, else a walk of the view at table
// +0x60. Both are accept-first (a commit sets v62 to 0, which leaves the loop at its end),
// cull back faces (the cull multiplier is the literal 1), mask 0xd5, and count the wave's
// passes in s19 from 0 (0x1dbc), setting v53 all ones past 0xfffe, which X takes as a hit:
// no cap for the query (`Meaning::Zero`). A non-opaque candidate runs the alpha-test body: it
// reads the candidate instance's +52, +60, +48 and the triangle's +48 and +52 or +56, the
// geometry's material record, picks the material's views from the view heap in loops over
// the lanes' values (`lane_loop`, in the wave64 form) and samples its alpha texture at the
// hit; v65 all ones commits. The body compares the committed hit kind v37 with 0xfe, which
// no commit has set yet in the walk (its value at E, 0). After each X the code reads the
// committed instance's +52, +60, the triangle's +48 and, where the lane hit, again +60 and
// the triangle's +52 or +56.
//
// A wave64 program: on the host each console wave is two host waves of 32. The queries and
// the candidate bodies are per lane, the body's first lanes' reads all open loops over the
// lanes' values, and the thread group is whole console waves (`whole_waves`); the stack
// marks the code before E writes to LDS (0x1de8, 0x47ec) stay, read by nothing.
//
// Unread: v51 (the node offset the walk keeps for an instance) and v58 (a node's type),
// which the walks leave changed. Every lane a walk ran in writes both right after X
// without reading them (v58 1.0 and v51 0 at 0x43a8 and 0x43ac, 0x6da8 and 0x6dac, under
// EXEC as at E, restored there). The reads after X that may see them in another lane are
// of lanes that never ran a walk: the quad permutes of v58 that fetch inactive lanes too
// (0x7d6c to 0x7d88), and v51 at 0x7c50 under EXEC s[24:25] as restored at 0x7b7c, wider
// than the walks' (a lane outside them keeps its v51 of before 0x12ec).
Entry {
    hash: 0x07c9_3bfb_77fe_cebb,
    unread: &[51, 58],
    own_lanes: &[],
    unrolled: &[],
    sites: &[
        // Site 0: the heap copy. View: the descriptor at the view-heap slot the light names
        // (s[0:3], loaded at 0x1d44 from s[6:7] at the byte offset s21; `Site::heap_view`); the
        // root pointer loaded at 0x1dc0 from header +48. Entered at 0x1e08, the loop head
        // (0x1e00, which puts EXEC back, only by the back edge from 0x4394); leaves to 0x4398,
        // which puts back the EXEC saved at 0x1d8c. Node test at 0x2070: t max v22, origin v39
        // v41 v47, direction v38 v40 v42 (copies of v19 to v21 and v23 to v25, which the walk
        // makes again on leaving an instance). Instance mask: +48 against 0xd5000000
        // (0x21b4): 0xd5. A triangle is taken at v27 <= t (0x23d0) and t < t max (0x23e0). The
        // opaque test (0x2448) is live: no opacity flag. The body runs from 0x2450 to J 0x4224
        // (v65 all ones commits). The candidate: t v50, I v59, J v60, hit kind v61, triangle
        // pointer v34, instance pointer v36. Committed: triangle pointer v32, instance
        // pointer v33, t max v22, hit kind v37, the barycentrics v31 and v30.
        Site {
            entry: 0x1e08,
            exit: 0x4398,
            test: 0x2070,
            bottom: None,
            ray: [22, 39, 41, 47, 38, 40, 42],
            view: heap(0x1d44),
            roots: &[0x1dc0],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 27, test: 0x23d0 },
            outputs: &[
                (32, Meaning::Hit),
                (33, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (37, Meaning::HitKind),
                (31, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (53, Meaning::Zero),
            ],
            loads: &[(0x4410, Field::Contribution), (0x443c, Field::Base), (0x446c, Field::Geometry), (0x45d8, Field::Base), (0x4624, Field::Primitive)],
            body: Some(Body {
                c: 0x2450,
                j: 0x4224,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(50, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (61, Meaning::HitKind), (34, Meaning::Hit), (36, Meaning::Instance)],
                loads: &[
                    (0x2484, Field::Contribution), (0x24b8, Field::Base), (0x24e8, Field::Geometry), (0x2518, Field::InstanceId),
                    (0x2610, Field::Base), (0x2640, Field::Geometry), (0x26a4, Field::Base), (0x26f0, Field::Primitive),
                    (0x3458, Field::Base), (0x3488, Field::Geometry), (0x34ec, Field::Base), (0x3538, Field::Primitive),
                ],
                scalars: &[],
            }),
            group: &[],
        },
        // Site 1: the fixed copy, for a light that names no slot (0x1d40). View at table +0x60
        // (s[0:3], loaded at 0x4748); the root pointer loaded at 0x47c4. Entered at 0x4808, the
        // loop head (0x4800 only by the back edge from 0x6d94); leaves to 0x6d98. The walk is
        // site 0's 0x2a00 bytes on, with v35 and v36 trading roles (the stack offset is v36
        // here, the candidate instance pointer v35): node test at 0x4a70, mask 0xd5 (0x4bb4),
        // t min test 0x4dd0, opaque test 0x4e48, the body from 0x4e50 to J 0x6c24.
        Site {
            entry: 0x4808,
            exit: 0x6d98,
            test: 0x4a70,
            bottom: None,
            ray: [22, 39, 41, 47, 38, 40, 42],
            view: 0x4748,
            roots: &[0x47c4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 27, test: 0x4dd0 },
            outputs: &[
                (32, Meaning::Hit),
                (33, Meaning::Instance),
                (22, Meaning::CommittedTOrEntry),
                (37, Meaning::HitKind),
                (31, Meaning::BaryI),
                (30, Meaning::BaryJ),
                (53, Meaning::Zero),
            ],
            loads: &[(0x6e10, Field::Contribution), (0x6e3c, Field::Base), (0x6e6c, Field::Geometry), (0x6fd8, Field::Base), (0x7024, Field::Primitive)],
            body: Some(Body {
                c: 0x4e50,
                j: 0x6c24,
                decision: 65,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(50, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (61, Meaning::HitKind), (34, Meaning::Hit), (35, Meaning::Instance)],
                loads: &[
                    (0x4e84, Field::Contribution), (0x4eb8, Field::Base), (0x4ee8, Field::Geometry), (0x4f18, Field::InstanceId),
                    (0x5010, Field::Base), (0x5040, Field::Geometry), (0x50a4, Field::Base), (0x50f0, Field::Primitive),
                    (0x5e58, Field::Base), (0x5e88, Field::Geometry), (0x5eec, Field::Base), (0x5f38, Field::Primitive),
                ],
                scalars: &[],
            }),
            group: &[],
        },
    ],
}
