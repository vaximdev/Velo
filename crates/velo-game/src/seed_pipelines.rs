//! Keys of the graphics pipelines draws asked for in earlier runs of a
//! build, shipped so a first run keeps and warms them before its own cache
//! lists them. Only `make::key_of` digests: no shader or state bytes.

/// The drawn and quad mask variant pipeline keys of one build, one
/// 32-digit lowercase hex key per line.
#[derive(Debug, Clone, Copy)]
pub struct SeedPipelines {
    pub drawn: &'static str,
    pub quads: &'static str,
}

pub(crate) const XBOX_SERIES_MASTER: SeedPipelines = SeedPipelines {
    drawn: include_str!("seed_pipelines/drawn-b99f876b74d4a77f.txt"),
    quads: include_str!("seed_pipelines/quad-b99f876b74d4a77f.txt"),
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KNOWN_BUILDS;

    fn keys(contents: &str) -> Vec<&str> {
        assert!(
            contents.ends_with('\n'),
            "a seed list ends with a line feed"
        );
        contents.lines().collect()
    }

    fn is_key(text_line: &str) -> bool {
        text_line.len() == 32
            && text_line
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    #[test]
    fn every_seed_line_is_one_sorted_unique_32_digit_lowercase_hex_key() {
        for build in KNOWN_BUILDS {
            for list in [build.seed_pipelines.drawn, build.seed_pipelines.quads] {
                let keys = keys(list);
                assert!(!keys.is_empty(), "{}", build.label);
                assert!(
                    keys.iter().all(|lookup_key| is_key(lookup_key)),
                    "{}",
                    build.label
                );
                assert!(
                    keys.windows(2).all(|pair| pair[0] < pair[1]),
                    "{}",
                    build.label
                );
            }
        }
    }

    #[test]
    fn the_master_build_seeds_its_frontier_draws_and_every_quad_was_drawn() {
        let drawn = keys(XBOX_SERIES_MASTER.drawn);
        let quads = keys(XBOX_SERIES_MASTER.quads);
        assert_eq!((drawn.len(), quads.len()), (2403, 283));
        assert!(
            drawn
                .binary_search(&"fe82fb68eae0270d80818df967132d79")
                .is_ok()
        );
        assert!(quads.iter().all(|quad| drawn.binary_search(quad).is_ok()));
        let master = KNOWN_BUILDS
            .iter()
            .find(|known_build| known_build.blake3.starts_with("b99f876b74d4a77f"));
        assert_eq!(
            master.map(|this_master| this_master.seed_pipelines.drawn),
            Some(XBOX_SERIES_MASTER.drawn)
        );
    }
}
