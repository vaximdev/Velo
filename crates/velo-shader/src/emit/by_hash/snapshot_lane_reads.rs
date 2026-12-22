// The entries of `by_hash::SNAPSHOT_LANE_READS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // 64 x 1 x 1 shadow-mask denoiser (one 8 x 8-pixel tile per console wave). Eight taps of
    // the tile's value behind a per-lane skip, each a waterfall loop reading the tap's lane
    // index in the tile (`8 * y + x`). A tap of the upper four rows is a lane of the other
    // host wave; snapshotting the value in LDS once serves all eight taps without per-read
    // cross-wave meetings.
    0xb1eb_5db3_61c1_0621,
    // Companion variant with the same eight waterfall lane reads.
    0xc078_2359_1d4c_66c0,
]
