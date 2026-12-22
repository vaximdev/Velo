/// Append already-admitted DIRECT lists to the last prelude batch inside one
/// submission. Group ends are fence marks, including repeated marks for empty
/// groups, and stay at precisely the same command-list boundaries.
pub(super) fn prepend<T>(preludes: &mut Vec<T>, lists: &mut Vec<T>, ends: &mut [usize]) -> usize {
    let prefix = preludes.len();
    preludes.append(lists);
    for finish in ends {
        *finish += prefix;
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::prepend;

    #[test]
    fn independent_preludes_join_the_first_group_without_reordering() {
        let mut preludes = vec!["object", "mip", "texture"];
        let mut lists = vec!["title 0", "title 1", "readback"];
        let mut ends = [];
        assert_eq!(prepend(&mut preludes, &mut lists, &mut ends), 3);
        assert!(lists.is_empty());
        assert_eq!(
            preludes,
            ["object", "mip", "texture", "title 0", "title 1", "readback"]
        );
    }

    #[test]
    fn every_bottom_of_pipe_fence_still_follows_the_same_list() {
        let mut preludes = vec![1, 2];
        let mut lists = vec![3, 4, 5, 6];
        let mut ends = [0, 2, 2, 3];
        prepend(&mut preludes, &mut lists, &mut ends);
        assert_eq!(ends, [2, 4, 4, 5]);
        let mut begin = 0;
        let groups = ends
            .into_iter()
            .chain([preludes.len()])
            .map(|finish| {
                let batch = &preludes[begin..finish];
                begin = finish;
                batch
            })
            .collect::<Vec<_>>();
        assert_eq!(groups, [&[1, 2][..], &[3, 4], &[], &[5], &[6]]);
    }
}
