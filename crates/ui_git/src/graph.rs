//! Lane layout of the commit graph (the column of dots and lines left of the history).
//!
//! Pure: it takes the commits in the order `git log` printed them and says, row by row, which
//! column the commit sits in and which lines enter and leave it. It is the classic "one lane per
//! pending parent" algorithm: a lane waits for the commit it expects; a commit takes the first
//! lane waiting for it (lanes of the same commit merge into it) and hands its lane to its first
//! parent; every other parent gets its own lane (a fork line) or joins one that already waits for
//! it. `git log` is not topologically sorted here (that would need the whole history first), so a
//! parent that was already printed simply starts a new lane: the graph stays valid, only less
//! tidy.
//!
//! Cost: O(commits x lanes). It is recomputed from the loaded list whenever a page arrives.

use git_svc::LogEntry;

/// Columns drawn; commits further right are clamped to the last column.
pub const MAX_COLS: usize = 8;
/// Lane colors cycle through this many slots.
pub const COLORS: usize = 6;

/// One lane of a row: its color slot.
pub type Lane = Option<usize>;

/// What the graph column of one commit row draws.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphRow {
    /// Column of the commit's dot.
    pub col: usize,
    /// Color slot of the dot.
    pub color: usize,
    /// The commit has two or more parents (a merge): the dot is drawn as a ring.
    pub merge: bool,
    /// Lanes entering the row from above (`Some(color)` = a line comes in).
    pub up: Vec<Lane>,
    /// Lanes leaving the row downwards.
    pub down: Vec<Lane>,
    /// Lanes (other than the dot's) that end at this commit: a line from their column above to the dot.
    pub merges_in: Vec<(usize, usize)>,
    /// Lanes that start at this commit: a line from the dot to their column below (`(column, color)`).
    pub forks_out: Vec<(usize, usize)>,
}

impl GraphRow {
    /// Columns the row needs (before clamping to [`MAX_COLS`]).
    pub fn width(&self) -> usize {
        self.up
            .len()
            .max(self.down.len())
            .max(self.col + 1)
            .max(self.forks_out.iter().map(|(c, _)| c + 1).max().unwrap_or(0))
    }
}

/// The widest row of `rows`, clamped to [`MAX_COLS`] and at least one column.
pub fn columns(rows: &[GraphRow]) -> usize {
    rows.iter()
        .map(GraphRow::width)
        .max()
        .unwrap_or(1)
        .clamp(1, MAX_COLS)
}

/// Lays out `entries` (newest first, as `git log` prints them).
pub fn layout(entries: &[LogEntry]) -> Vec<GraphRow> {
    // Lane i waits for the commit `hash` and draws with color slot `color`.
    let mut lanes: Vec<Option<(String, usize)>> = Vec::new();
    let mut next_color = 0usize;
    let fresh = |next: &mut usize| {
        let c = *next % COLORS;
        *next += 1;
        c
    };
    let mut rows = Vec::with_capacity(entries.len());
    for e in entries {
        let up: Vec<Lane> = lanes.iter().map(|l| l.as_ref().map(|x| x.1)).collect();
        let matching: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter(|(_, l)| l.as_ref().is_some_and(|x| x.0 == e.hash))
            .map(|(i, _)| i)
            .collect();
        let (col, color) = match matching.first() {
            Some(&c) => (c, lanes[c].as_ref().map_or(0, |x| x.1)),
            None => {
                let color = fresh(&mut next_color);
                let c = free_lane(&mut lanes);
                (c, color)
            }
        };
        let merges_in: Vec<(usize, usize)> = matching
            .iter()
            .skip(1)
            .map(|&c| (c, lanes[c].as_ref().map_or(0, |x| x.1)))
            .collect();
        for &c in &matching {
            lanes[c] = None;
        }
        let mut forks_out = Vec::new();
        let mut parents = e.parents.iter();
        if let Some(p) = parents.next() {
            lanes[col] = Some((p.clone(), color));
        }
        for p in parents {
            if let Some(c) = lanes
                .iter()
                .position(|l| l.as_ref().is_some_and(|x| &x.0 == p))
            {
                let color = lanes[c].as_ref().map_or(0, |x| x.1);
                forks_out.push((c, color));
            } else {
                let color = fresh(&mut next_color);
                let c = free_lane(&mut lanes);
                lanes[c] = Some((p.clone(), color));
                forks_out.push((c, color));
            }
        }
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        let down: Vec<Lane> = lanes.iter().map(|l| l.as_ref().map(|x| x.1)).collect();
        rows.push(GraphRow {
            col,
            color,
            merge: e.parents.len() > 1,
            up,
            down,
            merges_in,
            forks_out,
        });
    }
    rows
}

/// The first empty lane, or a new one at the end.
fn free_lane(lanes: &mut Vec<Option<(String, usize)>>) -> usize {
    match lanes.iter().position(Option::is_none) {
        Some(i) => i,
        None => {
            lanes.push(None);
            lanes.len() - 1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_straight_history_is_one_lane() {
        let rows = layout(&[e("c", &["b"]), e("b", &["a"]), e("a", &[])]);
        assert!(rows.iter().all(|r| r.col == 0));
        assert_eq!(rows[0].up, Vec::<Lane>::new());
        assert_eq!(rows[0].down, vec![Some(0)]);
        assert_eq!(rows[1].up, vec![Some(0)]);
        assert_eq!(rows[2].down, Vec::<Lane>::new(), "the root closes the lane");
        assert_eq!(columns(&rows), 1);
    }

    #[test]
    fn a_merge_forks_and_the_branch_point_merges_back() {
        // m merges f into main; both come from base.
        //   m (parents: main1, f1)
        //   f1 (parent: base)
        //   main1 (parent: base)
        //   base
        let rows = layout(&[
            e("m", &["main1", "f1"]),
            e("f1", &["base"]),
            e("main1", &["base"]),
            e("base", &[]),
        ]);
        assert_eq!(rows[0].col, 0);
        assert!(rows[0].merge, "two parents: a merge node");
        assert!(!rows[1].merge && !rows[3].merge);
        assert_eq!(rows[0].forks_out.len(), 1, "the second parent gets a lane");
        let f_lane = rows[0].forks_out[0].0;
        assert_eq!(f_lane, 1);
        assert_eq!(rows[1].col, f_lane, "f1 sits in the forked lane");
        assert_eq!(rows[2].col, 0, "main1 stays in the first lane");
        // Both lanes wait for `base`: it takes the first and the other merges into it.
        assert_eq!(rows[3].col, 0);
        assert_eq!(rows[3].merges_in.len(), 1);
        assert_eq!(rows[3].merges_in[0].0, 1);
        assert_eq!(rows[3].down, Vec::<Lane>::new());
    }

    #[test]
    fn a_second_parent_that_already_has_a_lane_joins_it() {
        // x merges (p, q); y (earlier in the list) already waits for q.
        let rows = layout(&[
            e("y", &["q"]),
            e("x", &["p", "q"]),
            e("p", &[]),
            e("q", &[]),
        ]);
        assert_eq!(rows[0].down, vec![Some(rows[0].color)]);
        // x is a new head in lane 1; q is already waited for in lane 0: x forks into lane 0.
        assert_eq!(rows[1].col, 1);
        assert_eq!(rows[1].forks_out.len(), 1);
        assert_eq!(rows[1].forks_out[0].0, 0);
    }

    #[test]
    fn parents_not_in_the_list_leave_open_lanes() {
        // A page that ends before the parents: the lanes just stay open below.
        let rows = layout(&[e("c", &["b"]), e("d", &["b"])]);
        assert_eq!(rows[1].down.len(), 2, "two lanes wait for b");
        assert_eq!(columns(&rows), 2);
    }

    #[test]
    fn colors_cycle_and_width_is_clamped() {
        // Twelve independent heads: twelve lanes.
        let entries: Vec<LogEntry> = (0..12).map(|i| e(&format!("h{i}"), &["root"])).collect();
        let rows = layout(&entries);
        assert_eq!(rows.last().unwrap().down.len(), 12);
        assert!(rows.iter().all(|r| r.color < COLORS));
        assert_eq!(columns(&rows), MAX_COLS);
    }

    #[test]
    fn empty_input() {
        assert!(layout(&[]).is_empty());
        assert_eq!(columns(&[]), 1);
    }
}
