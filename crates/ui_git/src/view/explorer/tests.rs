    use super::graph::graph_segments;
    use super::*;
    use crate::graph::layout;

    fn e(hash: &str, parents: &[&str]) -> LogEntry {
        LogEntry {
            hash: hash.into(),
            short_hash: hash.into(),
            parents: parents.iter().map(|p| (*p).into()).collect(),
            author: String::new(),
            email: String::new(),
            timestamp: 0,
            subject: String::new(),
            refs: Vec::new(),
        }
    }

    #[test]
    fn straight_lane_draws_a_line_through_the_dot() {
        let rows = layout(&[e("b", &["a"]), e("a", &[])]);
        let (segs, dot) = graph_segments(&rows[0], 44.0);
        assert_eq!(dot, (COL_W / 2.0, 22.0));
        // Row 0: nothing above, a line from the dot down.
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].1.last().copied(), Some((COL_W / 2.0, 44.0)));
        // Row 1 (the root): a line from above ending at the dot, none below.
        let (segs, _) = graph_segments(&rows[1], 44.0);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].1[0].1, 0.0);
    }

    #[test]
    fn a_merge_row_draws_diagonals_to_the_other_lane() {
        let rows = layout(&[
            e("m", &["a", "f"]),
            e("f", &["base"]),
            e("a", &["base"]),
            e("base", &[]),
        ]);
        // The merge forks a new lane: a diagonal from the dot to column 1 at the bottom.
        let (segs, _) = graph_segments(&rows[0], 44.0);
        assert!(
            segs.iter()
                .any(|(_, p)| p == &vec![(COL_W / 2.0, 22.0), (COL_W * 1.5, 44.0)])
        );
        // `base` takes lane 0 and the other lane merges into it from above.
        let (segs, _) = graph_segments(&rows[3], 44.0);
        assert!(
            segs.iter()
                .any(|(_, p)| p == &vec![(COL_W * 1.5, 0.0), (COL_W / 2.0, 22.0)])
        );
    }

    #[test]
    fn a_commit_in_a_side_lane_keeps_the_main_lane_passing_through() {
        let rows = layout(&[e("m", &["a", "f"]), e("f", &["base"]), e("a", &["base"])]);
        let (segs, _) = graph_segments(&rows[1], 44.0);
        // Lane 0 (waiting for `a`) passes through the whole row.
        assert!(
            segs.iter()
                .any(|(_, p)| p == &vec![(COL_W / 2.0, 0.0), (COL_W / 2.0, 44.0)])
        );
    }

    #[test]
    fn open_spec_picks_the_side_that_has_the_file() {
        let t = DiffTarget::Commit {
            hash: "abc".into(),
            path: "a.rs".into(),
            old_path: None,
            status: CommitFileStatus::Modified,
        };
        assert_eq!(open_spec(&t), ("a.rs".into(), Some("abc".to_string())));
        let del = DiffTarget::Commit {
            hash: "abc".into(),
            path: "a.rs".into(),
            old_path: None,
            status: CommitFileStatus::Deleted,
        };
        assert_eq!(open_spec(&del).1.as_deref(), Some("abc^"));
        let wt = DiffTarget::Compare {
            base: "main".into(),
            target: None,
            mode: CompareMode::MergeBase,
            path: "a.rs".into(),
            old_path: None,
            status: CommitFileStatus::Modified,
        };
        assert_eq!(open_spec(&wt).1, None, "the working tree file itself");
    }
