use super::Forest;

// ---------------------------------------------------------------------------------------------
// Timeline
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub node: usize,
    pub start_ms: i64,
    pub end_ms: i64,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    pub t0: i64,
    pub t1: i64,
    pub bars: Vec<Bar>,
    /// Most delegations running at the same moment.
    pub peak_parallel: usize,
}

impl Timeline {
    pub fn span_ms(&self) -> i64 {
        (self.t1 - self.t0).max(1)
    }

    /// Position of `t` in `0.0..=1.0`.
    pub fn frac(&self, t: i64) -> f32 {
        ((t - self.t0) as f64 / self.span_ms() as f64).clamp(0.0, 1.0) as f32
    }
}

/// One bar per delegation under `root` (the root itself is the whole session and has none).
pub fn timeline(forest: &Forest, root: usize, now_ms: i64) -> Timeline {
    let nodes: Vec<usize> = forest
        .subtree(root)
        .into_iter()
        .filter(|n| *n != root)
        .collect();
    timeline_of(forest, &nodes, now_ms)
}

/// One bar per node of `nodes` that has a start time.
pub fn timeline_of(forest: &Forest, nodes: &[usize], now_ms: i64) -> Timeline {
    let mut bars: Vec<Bar> = nodes
        .iter()
        .copied()
        .filter_map(|n| {
            let node = &forest.nodes[n];
            let start = node.started_ms?;
            let end = node.finished_ms.unwrap_or(if node.status.is_active() {
                now_ms
            } else {
                start
            });
            Some(Bar {
                node: n,
                start_ms: start,
                end_ms: end.max(start),
                active: node.status.is_active(),
            })
        })
        .collect();
    bars.sort_by_key(|b| (b.start_ms, b.node));
    if bars.is_empty() {
        return Timeline {
            t0: now_ms,
            t1: now_ms + 1,
            ..Timeline::default()
        };
    }
    let t0 = bars.iter().map(|b| b.start_ms).min().unwrap_or(now_ms);
    let t1 = bars
        .iter()
        .map(|b| b.end_ms)
        .max()
        .unwrap_or(now_ms)
        .max(t0 + 1);
    // sweep line for the peak parallelism
    let mut events: Vec<(i64, i32)> = bars
        .iter()
        .flat_map(|b| [(b.start_ms, 1), (b.end_ms.max(b.start_ms + 1), -1)])
        .collect();
    events.sort_by_key(|(t, d)| (*t, *d));
    let (mut cur, mut peak) = (0i32, 0i32);
    for (_, d) in events {
        cur += d;
        peak = peak.max(cur);
    }
    Timeline {
        t0,
        t1,
        bars,
        peak_parallel: peak.max(0) as usize,
    }
}
