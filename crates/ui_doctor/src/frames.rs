//! Frame timing. gpui exposes no frame statistics, so the shell measures itself with two zero-size
//! probe elements: [`frame_begin`] as the **first** child of the window root and [`frame_end`] as
//! the **last**. Everything between them (prepaint and paint of the whole tree) is timed and
//! recorded in a shared [`FrameStats`]. Recording is atomics only: no entity update, no notify, so
//! measuring never causes a repaint.
//!
//! The number is CPU time spent preparing and painting the frame (layout is excluded, GPU time is
//! not visible to gpui). Apps that can time frames some other way call
//! [`DoctorModel::record_frame`](crate::DoctorModel::record_frame) instead.
//!
//! [`FrameStats::record`] also keeps a fixed ring of the last [`RING`] frames (duration + wall
//! clock, no allocation) so [`FrameStats::window`] can answer the live numbers the perf HUD shows:
//! real fps (frames painted in the last second), p50 / p95 / max CPU time and how many frames
//! crossed the 16.7 ms ("jank") line. Only the snapshot allocates, and only when someone asks.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::{IntoElement, Styled, canvas, px};

/// Frames kept in the sliding window ring. At 60 fps it holds four seconds.
pub const RING: usize = 240;

/// The period fps and jank count are measured over.
pub const WINDOW: Duration = Duration::from_secs(1);

/// A frame slower than this (a 60 Hz budget) counts as jank.
pub const JANK: Duration = Duration::from_micros(16_700);

/// Shared, lock-free frame counters.
pub struct FrameStats {
    epoch: Instant,
    frames: AtomicU64,
    last_ns: AtomicU64,
    slowest_ns: AtomicU64,
    /// Number of recorded frames (monotonic); its modulus is the next ring slot.
    head: AtomicU64,
    durs: [AtomicU64; RING],
    times: [AtomicU64; RING],
}

impl Default for FrameStats {
    fn default() -> Self {
        Self {
            epoch: Instant::now(),
            frames: AtomicU64::new(0),
            last_ns: AtomicU64::new(0),
            slowest_ns: AtomicU64::new(0),
            head: AtomicU64::new(0),
            durs: std::array::from_fn(|_| AtomicU64::new(0)),
            times: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }
}

impl std::fmt::Debug for FrameStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameStats")
            .field("frames", &self.frames())
            .field("window", &self.window())
            .finish()
    }
}

/// What the last [`WINDOW`] of frames measured. All percentages and times come from that window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameWindow {
    /// Frames painted in the last second.
    pub fps: u32,
    pub p50: Option<Duration>,
    pub p95: Option<Duration>,
    pub max: Option<Duration>,
    /// Frames in the last second slower than [`JANK`].
    pub jank: u32,
    /// Frames still in the ring (at most [`RING`]).
    pub samples: usize,
    /// No frame in the last second: the app is asleep (or just started).
    pub idle: bool,
}

impl FrameStats {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Records one painted frame that took `d`.
    pub fn record(&self, d: Duration) {
        self.record_at(d, self.epoch.elapsed());
    }

    /// [`record`](Self::record) at an explicit point (for tests).
    pub fn record_at(&self, d: Duration, at: Duration) {
        let ns = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        let now = u64::try_from(at.as_nanos()).unwrap_or(u64::MAX);
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.last_ns.store(ns, Ordering::Relaxed);
        self.slowest_ns.fetch_max(ns, Ordering::Relaxed);
        let slot = (self.head.fetch_add(1, Ordering::Relaxed) as usize) % RING;
        // The timestamp goes first: a reader that sees a new time with the old duration at worst
        // sees one frame with a slightly off duration, never a torn value.
        self.times[slot].store(now, Ordering::Relaxed);
        self.durs[slot].store(ns, Ordering::Relaxed);
    }

    /// Frames recorded since the process started.
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// The last frame, if any was recorded.
    pub fn last(&self) -> Option<Duration> {
        (self.frames() > 0).then(|| Duration::from_nanos(self.last_ns.load(Ordering::Relaxed)))
    }

    /// Slowest frame since the previous call (and resets it).
    pub fn take_slowest(&self) -> Option<Duration> {
        let ns = self.slowest_ns.swap(0, Ordering::Relaxed);
        (ns > 0).then(|| Duration::from_nanos(ns))
    }

    /// Percentiles / fps / jank of the last [`WINDOW`], from the ring. Never allocates per frame;
    /// this allocates one small `Vec` per call (only the HUD's 2 Hz tick or the report do it).
    pub fn window(&self) -> FrameWindow {
        self.window_at(self.epoch.elapsed())
    }

    fn window_at(&self, now: Duration) -> FrameWindow {
        let now_ns = u64::try_from(now.as_nanos()).unwrap_or(u64::MAX);
        let head = self.head.load(Ordering::Relaxed);
        let first = head.saturating_sub(RING as u64);
        let window_ns = u64::try_from(WINDOW.as_nanos()).unwrap_or(u64::MAX);
        let jank_ns = u64::try_from(JANK.as_nanos()).unwrap_or(u64::MAX);

        let mut recent: Vec<u64> = Vec::with_capacity(RING);
        for seq in first..head {
            let slot = (seq as usize) % RING;
            let at = self.times[slot].load(Ordering::Relaxed);
            if at > now_ns {
                continue;
            }
            if now_ns - at > window_ns {
                continue;
            }
            recent.push(self.durs[slot].load(Ordering::Relaxed));
        }
        let samples = (head as usize).min(RING);
        if recent.is_empty() {
            return FrameWindow {
                samples,
                idle: true,
                ..FrameWindow::default()
            };
        }
        recent.sort_unstable();
        let n = recent.len();
        let jank = recent.iter().filter(|ns| **ns > jank_ns).count() as u32;
        FrameWindow {
            fps: n as u32,
            p50: Some(Duration::from_nanos(percentile(&recent, 50))),
            p95: Some(Duration::from_nanos(percentile(&recent, 95))),
            max: Some(Duration::from_nanos(*recent.last().unwrap_or(&0))),
            jank,
            samples,
            idle: false,
        }
    }
}

/// Nearest-rank percentile of an already sorted, non-empty slice (`p` in 0..=100).
fn percentile(sorted: &[u64], p: u32) -> u64 {
    let n = sorted.len();
    if n == 0 {
        return 0;
    }
    let rank = ((n as u64 * p as u64).div_ceil(100)).clamp(1, n as u64) - 1;
    sorted[rank as usize]
}

thread_local! {
    static START: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Zero-size probe: put it first in the root element.
pub fn frame_begin() -> impl IntoElement {
    canvas(
        |_, _, _| START.with(|s| s.set(Some(Instant::now()))),
        |_, (), _, _| {},
    )
    .size(px(0.0))
}

/// Zero-size probe: put it last in the root element.
pub fn frame_end(stats: Arc<FrameStats>) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, (), _, _| {
            if let Some(t) = START.with(Cell::take) {
                stats.record(t.elapsed());
            }
        },
    )
    .size(px(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn records_count_last_and_slowest() {
        let s = FrameStats::new();
        assert_eq!((s.frames(), s.last(), s.take_slowest()), (0, None, None));
        s.record(Duration::from_millis(2));
        s.record(Duration::from_millis(9));
        s.record(Duration::from_millis(3));
        assert_eq!(s.frames(), 3);
        assert_eq!(s.last(), Some(Duration::from_millis(3)));
        assert_eq!(s.take_slowest(), Some(Duration::from_millis(9)));
        assert_eq!(s.take_slowest(), None, "reset after take");
    }

    #[test]
    fn window_reports_fps_of_the_last_second_only() {
        let s = FrameStats::new();
        // 60 old frames (0.4..0.99 s old), then 20 inside the last second (0.1..0.5 s old).
        for i in 0..60 {
            s.record_at(ms(2), Duration::from_millis(i * 10));
        }
        for i in 0..20 {
            s.record_at(ms(2), Duration::from_millis(1_500 + i * 20));
        }
        let w = s.window_at(Duration::from_millis(2_000));
        assert_eq!(w.fps, 20, "only the 20 frames inside the 1 s window");
        assert_eq!(w.samples, 80, "the ring still keeps everything");
        assert!(!w.idle);
        assert!(w.jank == 0);
    }

    #[test]
    fn percentiles_and_max_of_the_window() {
        let s = FrameStats::new();
        // 1 ms .. 100 ms, one frame per 5 ms (all inside a 500 ms window).
        for i in 1..=100u64 {
            s.record_at(ms(i), ms((i - 1) * 5));
        }
        let w = s.window_at(ms(600));
        assert_eq!(w.fps, 100);
        assert_eq!(w.p50, Some(ms(50)), "50 -> index 49 of 1..=100");
        assert_eq!(w.p95, Some(ms(95)));
        assert_eq!(w.max, Some(ms(100)));
        // 16.7 ms is the budget: 17..=100 are jank.
        assert_eq!(w.jank, 84);
    }

    #[test]
    fn idle_when_no_frame_in_the_last_second() {
        let s = FrameStats::new();
        assert!(s.window_at(Duration::ZERO).idle, "nothing recorded yet");
        s.record_at(ms(3), Duration::ZERO);
        assert!(!s.window_at(ms(500)).idle);
        let w = s.window_at(ms(1_500));
        assert!(w.idle);
        assert_eq!((w.fps, w.p50, w.p95, w.max, w.jank), (0, None, None, None, 0));
    }

    #[test]
    fn the_ring_wraps_without_losing_the_last_frames() {
        let s = FrameStats::new();
        for i in 0..(RING as u64 + 40) {
            s.record_at(ms(1 + i % 8), ms(i * 5));
        }
        let w = s.window_at(ms((RING as u64 + 40) * 5));
        assert_eq!(w.samples, RING);
        assert_eq!(w.fps, 200, "240 slots at 5 ms = exactly 1200 ms; the 1 s window has 200");
    }

    #[test]
    fn nearest_rank_percentile() {
        assert_eq!(percentile(&[7], 50), 7);
        assert_eq!(percentile(&[1, 2, 3, 4], 50), 2);
        assert_eq!(percentile(&[1, 2, 3, 4], 95), 4);
        assert_eq!(percentile(&[], 50), 0);
    }
}
