//! Pure row model and field parsing of the search panel. No GPUI: unit-tested here.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::engine::FileHits;

/// One row of the (virtualized) results list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// The header of a file group (its index in the panel's `files`).
    File(usize),
    /// A match line of a file group.
    Hit { file: usize, hit: usize },
}

/// The file groups as rows: one header per file, then its hits unless the group is collapsed.
/// The caller keeps `files` sorted by relative path (the engine does it).
pub fn build_rows(files: &[FileHits], collapsed: &HashSet<PathBuf>) -> Vec<Row> {
    let mut rows = Vec::new();
    for (file, group) in files.iter().enumerate() {
        rows.push(Row::File(file));
        if !collapsed.contains(&group.path) {
            for hit in 0..group.hits.len() {
                rows.push(Row::Hit { file, hit });
            }
        }
    }
    rows
}

/// The next (`dir > 0`) or previous (`dir < 0`) hit row from `from`, skipping file headers.
/// Starts at the first/last hit when there is no cursor yet.
pub fn step_hit(rows: &[Row], from: Option<usize>, dir: isize) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    let is_hit = |row: usize| matches!(rows.get(row), Some(Row::Hit { .. }));
    if dir >= 0 {
        let start = from.map_or(0, |i| i + 1);
        (start..rows.len()).find(|&i| is_hit(i))
    } else {
        let start = from.unwrap_or(rows.len());
        (0..start).rev().find(|&i| is_hit(i))
    }
}

/// Splits a glob field (`src/**, *.rs`, `target; dist`) into patterns. Commas and semicolons
/// separate; spaces are kept so folder names with spaces still work.
pub fn parse_globs(text: &str) -> Vec<String> {
    text.split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// First non-empty line of `text` (a selection can be several lines; the query is one).
pub fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// Total matches of a file group (a line with several matches counts several).
pub fn total_matches(file: &FileHits) -> usize {
    file.matches()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::SearchHit;
    use std::path::PathBuf;

    fn hit(line: u32) -> SearchHit {
        SearchHit {
            line,
            col: 1,
            text: format!("line {line}"),
            ranges: std::iter::once(0..4).collect(),
        }
    }

    fn file(rel: &str, lines: &[u32]) -> FileHits {
        FileHits {
            path: PathBuf::from(rel),
            rel: rel.to_owned(),
            hits: lines.iter().map(|&l| hit(l)).collect(),
        }
    }

    #[test]
    fn rows_group_hits_under_each_file_and_honour_collapsed_groups() {
        let files = vec![file("a.rs", &[1, 4]), file("b.rs", &[9])];
        let rows = build_rows(&files, &HashSet::new());
        assert_eq!(
            rows,
            vec![
                Row::File(0),
                Row::Hit { file: 0, hit: 0 },
                Row::Hit { file: 0, hit: 1 },
                Row::File(1),
                Row::Hit { file: 1, hit: 0 },
            ]
        );

        let collapsed = HashSet::from([PathBuf::from("a.rs")]);
        let rows = build_rows(&files, &collapsed);
        assert_eq!(
            rows,
            vec![
                Row::File(0),
                Row::File(1),
                Row::Hit { file: 1, hit: 0 }
            ]
        );
    }

    #[test]
    fn stepping_skips_file_headers_and_clamps_at_the_ends() {
        let rows = vec![
            Row::File(0),
            Row::Hit { file: 0, hit: 0 },
            Row::File(1),
            Row::Hit { file: 1, hit: 0 },
            Row::Hit { file: 1, hit: 1 },
        ];
        assert_eq!(step_hit(&rows, None, 1), Some(1));
        assert_eq!(step_hit(&rows, Some(1), 1), Some(3));
        assert_eq!(step_hit(&rows, Some(3), 1), Some(4));
        assert_eq!(step_hit(&rows, Some(4), 1), None);
        assert_eq!(step_hit(&rows, Some(3), -1), Some(1));
        assert_eq!(step_hit(&rows, None, -1), Some(4));
        assert_eq!(step_hit(&rows, Some(1), -1), None);
    }

    #[test]
    fn glob_fields_split_on_commas_and_semicolons() {
        assert_eq!(
            parse_globs("src/**, *.rs ,target; dist"),
            vec!["src/**", "*.rs", "target", "dist"]
        );
        assert!(parse_globs(" , ; ").is_empty());
    }

    #[test]
    fn first_line_takes_the_first_non_empty_trimmed_line() {
        assert_eq!(first_line("\n  hello \nworld"), "hello");
        assert_eq!(first_line(""), "");
    }

    #[test]
    fn total_matches_counts_every_range() {
        let mut f = file("a", &[1]);
        f.hits[0].ranges = vec![0..1, 5..8, 9..10];
        assert_eq!(total_matches(&f), 3);
    }
}
