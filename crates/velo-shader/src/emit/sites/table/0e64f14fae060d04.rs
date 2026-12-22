// One entry of `sites::TABLE` (see `table.rs`): data only, read by the code in `emit/sites.rs`.
// 0e64f14fae060d04 (wave32, 32-bit node tests), 002e93a6cc2aa355's
// (002e93a6cc2aa355) program at another rate: per thread one shadow ray towards a light, in
// one of two copies of the walk, where the light names a slot of the view heap a walk of the
// structure the heap holds there, else of the view at table +0x60. Both are accept-first,
// cull back faces, mask 0xd5, cap a lane's passes at 0xffff (v36, which X takes past 0xfffe
// as a hit), and run Half's alpha-test candidate body (the material's views picked from the
// view heap in `lane_loop`s; once per candidate instance, `Range::waterfall`).
//
// Own lanes: the body fetches the candidate triangle's texture coordinates at each corner's
// vertex index times a stride plus an offset (v68, v66, v65 at 0x347c, 0x3584, 0x366c, in
// the body's other copy of that code at 0x4234, 0x433c, 0x4424, and the same in site 1's
// body), the stride and the offset bits of the geometry's material record (its dword +16,
// v67: bits 5 to 8 and 9 up, times 4), which each lane loads for its own candidate but
// which the code takes from the first lane (s15 and s36, read at 0x346c, 0x3470, 0x4224,
// 0x4228, 0x5f14, 0x5f18, 0x6ccc, 0x6cd0). The console's walk visits candidates grouped by
// instance, so that the first lane spoke for the lanes at one instance; a host ray query does
// not group them so (the lanes the translation runs the body with for an instance are other
// lanes, in another order), and each lane reads its own (`own_lane_check`). Where the lanes
// at one instance have candidates in geometries whose records give other strides or
// offsets, that differs from the console, which fetched every such lane's coordinates with
// the first lane's layout: on the host each lane takes its own geometry's, as the same code
// already does for the index fetch (the stride at 0x33f4) and the coordinates' format (v79).
//
// Unrolled: after X, the loop at 0xa4a8 runs two passes (s4 0, then 2; s4 against 4 at
// 0xaa04), each giving two of four cascades' values to two arrays of four held in registers
// (v18 v34 v63 v11 and v19 v58 v37 v20), each element written by selects on whether the
// cascade's number is its own (`s_cmp_eq_u32` of s4 or s2, `s_cselect_b32` of EXEC or 0).
// Walk registers among them, the committed instance pointer v34 and v37, v58, v63, hold the
// walks' values when the loop starts. Taken pass by pass, each is written in every lane by
// the pass of its element (v34 and v58 in the first, v37 and v63 in the second) before the
// minima and maxima after the loop read it (0xaa14 to 0xaa5c, then `ds_min_u32` and
// `ds_max_u32` at 0xaa78 to 0xaac8): the walks' values reach none of them.
Entry {
    hash: 0x0e64_f14f_ae06_0d04,
    unread: &[],
    own_lanes: &[0x346c, 0x3470, 0x4224, 0x4228, 0x5f14, 0x5f18, 0x6ccc, 0x6cd0],
    unrolled: &[0xa4a8],
    sites: &[
        // Site 0: the heap copy. View: the descriptor at the view-heap slot the light record names
        // (s[32:35], loaded at 0x1d90 from s[6:7] at the byte offset s32; `Site::heap_view`); the root
        // pointer loaded at 0x1df4 (a root not above 0 skips the walk as a miss, to 0x72d8). Entered at 0x1e58, the
        // loop head; leaves to 0x72e8. Top-level node test at 0x1eb0, bottom-level at 0x260c. Instance
        // mask: +48 against 0xd5000000 (0x2090): 0xd5. The cull multiplier is 1 (0x256c): cull back
        // faces. A triangle is taken at v29 <= t (0x2870) and t < t max (0x2878). The opaque test
        // (0x28ec) is live: no opacity flag. The body runs from 0x28f8 to J 0x4600 (v64 all ones commits).
        // The candidate: t v58, I v59, J v60, triangle pointer v42; in scalars the instance's
        // node pointer s92 and, read only into the addresses of the body's listed loads, s14, s40, s41.
        // v36 counts the lane's passes from 0; X takes a count past 0xfffe as a hit.
        Site {
            entry: 0x1e58,
            exit: 0x72e8,
            test: 0x1eb0,
            bottom: Some(0x260c),
            ray: [28, 21, 22, 23, 24, 25, 26],
            view: heap(0x1d90),
            roots: &[0x1df4],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 29, test: 0x2870 },
            outputs: &[(28, Meaning::CommittedTOrEntry), (31, Meaning::BaryJ), (32, Meaning::BaryI), (33, Meaning::Hit), (34, Meaning::Instance), (36, Meaning::Zero), (43, Meaning::HitKind)],
            loads: &[(0x7370, Field::Contribution), (0x739c, Field::Base), (0x73cc, Field::Geometry), (0x7520, Field::Base), (0x756c, Field::Primitive)],
            body: Some(Body {
                c: 0x28f8,
                j: 0x4600,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (42, Meaning::Hit)],
                loads: &[
                    (0x2928, Field::Contribution), (0x2964, Field::Base), (0x2994, Field::Geometry), (0x29cc, Field::InstanceId),
                    (0x2aac, Field::Base), (0x2adc, Field::Geometry), (0x2b48, Field::Base), (0x2b90, Field::Primitive),
                    (0x3864, Field::Base), (0x3894, Field::Geometry), (0x3900, Field::Base), (0x3948, Field::Primitive),
                ],
                scalars: &[(14, Meaning::Offset), (40, Meaning::Offset), (41, Meaning::Offset), (92, Meaning::Instance)],
            }),
            group: &[],
        },
        // Site 1: the fixed copy, on the lanes whose light names no slot. View at table +0x60
        // (s[32:35], loaded at 0x4838); the root
        // pointer loaded at 0x4898 (a root not above 0 skips the walk as a miss, to 0x7688). Entered at 0x4900, the
        // loop head; leaves to 0x7698. Top-level node test at 0x4958, bottom-level at 0x50b4. Instance
        // mask: +48 against 0xd5000000 (0x4b38): 0xd5. The cull multiplier is 1 (0x5014): cull back
        // faces. A triangle is taken at v29 <= t (0x5318) and t < t max (0x5320). The opaque test
        // (0x5394) is live: no opacity flag. The body runs from 0x53a0 to J 0x70a8 (v64 all ones commits).
        // The candidate: t v58, I v59, J v60, triangle pointer v42; in scalars the instance's
        // node pointer s92 and, read only into the addresses of the body's listed loads, s14, s40, s41.
        // v36 counts the lane's passes from 0; X takes a count past 0xfffe as a hit.
        Site {
            entry: 0x4900,
            exit: 0x7698,
            test: 0x4958,
            bottom: Some(0x50b4),
            ray: [28, 21, 22, 23, 24, 25, 26],
            view: 0x4838,
            roots: &[0x4898],
            flags: ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
            lane_flags: None,
            mask: 0xd5,
            tmin: Tmin::Reg { reg: 29, test: 0x5318 },
            outputs: &[(28, Meaning::CommittedTOrEntry), (31, Meaning::BaryJ), (32, Meaning::BaryI), (33, Meaning::Hit), (34, Meaning::Instance), (36, Meaning::Zero), (43, Meaning::HitKind)],
            loads: &[(0x7720, Field::Contribution), (0x774c, Field::Base), (0x777c, Field::Geometry), (0x78d0, Field::Base), (0x791c, Field::Primitive)],
            body: Some(Body {
                c: 0x53a0,
                j: 0x70a8,
                decision: 64,
                commit: Commit::Eq(u32::MAX),
                candidates: &[(58, Meaning::T), (59, Meaning::BaryI), (60, Meaning::BaryJ), (42, Meaning::Hit)],
                loads: &[
                    (0x53d0, Field::Contribution), (0x540c, Field::Base), (0x543c, Field::Geometry), (0x5474, Field::InstanceId),
                    (0x5554, Field::Base), (0x5584, Field::Geometry), (0x55f0, Field::Base), (0x5638, Field::Primitive),
                    (0x630c, Field::Base), (0x633c, Field::Geometry), (0x63a8, Field::Base), (0x63f0, Field::Primitive),
                ],
                scalars: &[(14, Meaning::Offset), (40, Meaning::Offset), (41, Meaning::Offset), (92, Meaning::Instance)],
            }),
            group: &[],
        },
    ],
}
