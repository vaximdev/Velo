// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 96ccb14ef981fd85 (wave32, 32-bit node tests), 002e93a6cc2aa355's
// (002e93a6cc2aa355) program at another rate, as 0e64f14fae060d04
// (0e64f14fae060d04): the two copies of the walk (view heap slot, or the view at table
// +0x60), accept-first, cull back faces, mask 0xd5, a pass cap of 0xffff (v38), and Half's
// alpha-test candidate body run once per candidate instance.
//
// Own lanes: as in Quarter's body, the texture coordinates' stride (bits 5 to 8 of the
// material record's dword +16, times 4: v76) is taken from the first lane (s11, read at
// 0x34b8 and 0x4270 in site 0's body, 0x5f58 and 0x6d10 in site 1's) for the corner fetches
// (`v_mad_u32_u24` at 0x34c4 and on), while the offset (v79) stays each lane's own. The
// console's walk grouped the candidates by instance, so the first lane spoke for the lanes
// at one instance; a host ray query does not, and each lane reads its own
// (`own_lane_check`). Where the lanes at one instance have candidates in geometries whose
// records give other strides, that differs from the console, which fetched with the first
// lane's: on the host each lane takes its own geometry's, as the same code already does for
// the index fetch (its stride v70 per lane at 0x3444).
//
// Unrolled: after X, the loop at 0xc2f0 runs four passes (s4 0, 2, 4, 6; s4 against 8 at
// 0xc94c), each giving two of eight cascades' values to two arrays of eight held in
// registers, each element written by selects on whether the cascade's number is its own
// (`s_cmp_eq_u32` of s4 or s3, `s_cselect_b32` of EXEC or 0). Walk registers among them, the
// committed instance pointer v36 and v40, v41, v43 to v47, hold the walks' values when the
// loop starts. Taken pass by pass, each is written in every lane by the pass of its element
// before the minima and maxima after the loop read it (0xc958 on, `ds_min_u32` at 0xca00):
// the walks' values reach none of them.
Entry {
    hash: 0x96cc_b14e_f981_fd85,
    unread: &[],
    own_lanes: &[0x34b8, 0x4270, 0x5f58, 0x6d10],
    unrolled: &[0xc2f0],
    sites: &[
        // Site 0: the heap copy. View: the descriptor at the view-heap slot the light record names
        // (s[36:39], loaded at 0x1de8 from s[6:7] at the byte offset s36; `Site::heap_view`); the root
        // pointer loaded at 0x1e4c (a root not above 0 skips the walk as a miss, to 0x7320). Entered at 0x1ea8, the
        // loop head; leaves to 0x7330. Top-level node test at 0x1f08, bottom-level at 0x2658. Instance
        // mask: +48 against 0xd5000000 (0x20e8): 0xd5. The cull multiplier is 1 (0x25bc): cull back
        // faces. A triangle is taken at v31 <= t (0x28c0) and t < t max (0x28c8). The opaque test
        // (0x293c) is live: no opacity flag. The body runs from 0x2948 to J 0x4650 (v63 all ones commits).
        // The candidate: t v57, I v58, J v59, triangle pointer v41; in scalars the instance's
        // node pointer s94 and, read only into the addresses of the body's listed loads, s0, s56, s57.
        // v38 counts the lane's passes from 0; X takes a count past 0xfffe as a hit.
        Site {
            entry: 0x1ea8,
            exit: 0x7330,
            test: 0x1f08,
            bottom: Some(0x2658),
            ray: [30, 23, 24, 25, 26, 27, 28],
            view: heap(0x1de8),
            roots: &[0x1e4c],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 31, test: 0x28c0 },
            outputs: &[(30, Meaning::CommittedTOrEntry), (33, Meaning::BaryJ), (34, Meaning::BaryI), (35, Meaning::Hit), (36, Meaning::Instance), (38, Meaning::Zero), (42, Meaning::HitKind)],
            loads: &[(0x73b8, Field::Contribution), (0x73e4, Field::Base), (0x7414, Field::Geometry), (0x7568, Field::Base), (0x75b4, Field::Primitive)],
            body: Some(Body {
                c: 0x2948,
                j: 0x4650,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (58, Meaning::BaryI), (59, Meaning::BaryJ), (41, Meaning::Hit)],
                loads: &[
                    (0x2978, Field::Contribution), (0x29b4, Field::Base), (0x29e4, Field::Geometry), (0x2a1c, Field::InstanceId),
                    (0x2afc, Field::Base), (0x2b2c, Field::Geometry), (0x2b98, Field::Base), (0x2be0, Field::Primitive),
                    (0x38b4, Field::Base), (0x38e4, Field::Geometry), (0x3950, Field::Base), (0x3998, Field::Primitive),
                ],
                scalars: &[(0, Meaning::Offset), (56, Meaning::Offset), (57, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1: the fixed copy, on the lanes whose light names no slot. View at table +0x60
        // (s[36:39], loaded at 0x4888); the root
        // pointer loaded at 0x48e8 (a root not above 0 skips the walk as a miss, to 0x76d0). Entered at 0x4948, the
        // loop head; leaves to 0x76e0. Top-level node test at 0x49a8, bottom-level at 0x50f8. Instance
        // mask: +48 against 0xd5000000 (0x4b88): 0xd5. The cull multiplier is 1 (0x505c): cull back
        // faces. A triangle is taken at v31 <= t (0x5360) and t < t max (0x5368). The opaque test
        // (0x53dc) is live: no opacity flag. The body runs from 0x53e8 to J 0x70f0 (v63 all ones commits).
        // The candidate: t v57, I v58, J v59, triangle pointer v41; in scalars the instance's
        // node pointer s94 and, read only into the addresses of the body's listed loads, s0, s56, s57.
        // v38 counts the lane's passes from 0; X takes a count past 0xfffe as a hit.
        Site {
            entry: 0x4948,
            exit: 0x76e0,
            test: 0x49a8,
            bottom: Some(0x50f8),
            ray: [30, 23, 24, 25, 26, 27, 28],
            view: 0x4888,
            roots: &[0x48e8],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 31, test: 0x5360 },
            outputs: &[(30, Meaning::CommittedTOrEntry), (33, Meaning::BaryJ), (34, Meaning::BaryI), (35, Meaning::Hit), (36, Meaning::Instance), (38, Meaning::Zero), (42, Meaning::HitKind)],
            loads: &[(0x7768, Field::Contribution), (0x7794, Field::Base), (0x77c4, Field::Geometry), (0x7918, Field::Base), (0x7964, Field::Primitive)],
            body: Some(Body {
                c: 0x53e8,
                j: 0x70f0,
                decision: 63,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(57, Meaning::T), (58, Meaning::BaryI), (59, Meaning::BaryJ), (41, Meaning::Hit)],
                loads: &[
                    (0x5418, Field::Contribution), (0x5454, Field::Base), (0x5484, Field::Geometry), (0x54bc, Field::InstanceId),
                    (0x559c, Field::Base), (0x55cc, Field::Geometry), (0x5638, Field::Base), (0x5680, Field::Primitive),
                    (0x6354, Field::Base), (0x6384, Field::Geometry), (0x63f0, Field::Base), (0x6438, Field::Primitive),
                ],
                scalars: &[(0, Meaning::Offset), (56, Meaning::Offset), (57, Meaning::Offset), (94, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
