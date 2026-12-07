//! Live performance HUD (backlog A14): a tiny bottom-right overlay with real fps, frame CPU
//! percentiles, jank and private RAM, plus the render counters that find "re-render storms".
//!
//! Two costs, kept apart on purpose:
//! * [`count_render`] is what views call on every paint: one hash + one atomic increment, no
//!   allocation, no lock, no notify.
//! * [`hud`] is only built when the HUD is enabled (Ctrl+Shift+Alt+P, `SELACHI_FPS=1` or
//!   `[debug] perf_hud = true`). It samples the [`FrameStats`] window and the process' private
//!   bytes at most twice per second **when a frame is painted anyway**: it never asks gpui for a
//!   repaint, so an idle app still sleeps (the overlay then says `reposo`).

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Hsla, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, px,
};
use theme::{Radius, Theme};

use crate::frames::{FrameStats, JANK};
use crate::health::{format_bytes, format_count, format_ms};

/// Environment variable that forces the HUD on (`1` / `true`).
pub const ENV_VAR: &str = "SELACHI_FPS";

/// Minimum time between two HUD samples (twice per second).
pub const SAMPLE_EVERY: Duration = Duration::from_millis(500);

/// Number of named render counters kept (linear probing, fixed array).
const SLOTS: usize = 48;

/// How many views the expanded HUD lists.
pub const TOP_N: usize = 5;

gpui::actions!(ui_doctor, [TogglePerfHud]);

// ----- enablement ----------------------------------------------------------------------------

/// `0` = no runtime choice (config + env decide), `1` = forced off, `2` = forced on.
static OVERRIDE: AtomicU8 = AtomicU8::new(0);
/// Last value [`enabled`] returned; [`toggle`] flips it (the action handler has no config).
static EFFECTIVE: AtomicBool = AtomicBool::new(false);
static EXPANDED: AtomicBool = AtomicBool::new(false);

fn env_enabled() -> bool {
    static ENV: OnceLock<bool> = OnceLock::new();
    *ENV.get_or_init(|| {
        matches!(
            std::env::var(ENV_VAR).as_deref(),
            Ok("1") | Ok("true") | Ok("TRUE") | Ok("on")
        )
    })
}

/// Whether the HUD should paint. `config_enabled` is `[debug] perf_hud`. The env var and the
/// runtime toggle win over the config; an unset toggle defers to `config || env`.
pub fn enabled(config_enabled: bool) -> bool {
    let on = match OVERRIDE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => config_enabled || env_enabled(),
    };
    EFFECTIVE.store(on, Ordering::Relaxed);
    on
}

/// Flips the HUD and returns the new state. Called from the keybinding action.
pub fn toggle() -> bool {
    let next = !EFFECTIVE.load(Ordering::Relaxed);
    OVERRIDE.store(if next { 2 } else { 1 }, Ordering::Relaxed);
    EFFECTIVE.store(next, Ordering::Relaxed);
    next
}

/// Clears the runtime override (tests, or "reset"): config + env decide again.
pub fn reset_override() {
    OVERRIDE.store(0, Ordering::Relaxed);
}

pub fn is_expanded() -> bool {
    EXPANDED.load(Ordering::Relaxed)
}

pub fn toggle_expanded() -> bool {
    let now = !EXPANDED.load(Ordering::Relaxed);
    EXPANDED.store(now, Ordering::Relaxed);
    now
}

// ----- render counters -----------------------------------------------------------------------

struct RenderSlot {
    name: AtomicPtr<u8>,
    len: AtomicUsize,
    count: AtomicU64,
    /// Count when the HUD last sampled (for renders/s).
    taken: AtomicU64,
}

impl RenderSlot {
    const fn new() -> Self {
        Self {
            name: AtomicPtr::new(std::ptr::null_mut()),
            len: AtomicUsize::new(0),
            count: AtomicU64::new(0),
            taken: AtomicU64::new(0),
        }
    }

    /// The name stored in this slot, if any. Only `&'static str` byte slices are ever stored, so
    /// rebuilding the slice is sound.
    fn name(&self) -> Option<&'static str> {
        let ptr = self.name.load(Ordering::Acquire);
        if ptr.is_null() {
            return None;
        }
        let len = self.len.load(Ordering::Acquire);
        // SAFETY: `count_render` only stores the pointer/len of a `&'static str`.
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast_const(), len) };
        std::str::from_utf8(bytes).ok()
    }
}

static RENDERS: [RenderSlot; SLOTS] = [const { RenderSlot::new() }; SLOTS];

fn fnv(name: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in name {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Counts one paint of the view called `name`. Cheap: hash + atomic add, no allocation, no lock.
/// The name must be `'static` (a literal), which is what a render function passes.
pub fn count_render(name: &'static str) {
    let start = (fnv(name.as_bytes()) as usize) % SLOTS;
    for i in 0..SLOTS {
        let slot = &RENDERS[(start + i) % SLOTS];
        let ptr = slot.name.load(Ordering::Acquire);
        if ptr.is_null()
            && slot
                .name
                .compare_exchange(
                    std::ptr::null_mut(),
                    name.as_ptr().cast_mut(),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
        {
            slot.len.store(name.len(), Ordering::Release);
            slot.count.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // Another thread claimed the slot (or it already held a name): compare as usual.
        if slot.name() == Some(name) {
            slot.count.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    // All slots taken: drop the sample rather than panic in a paint.
}

/// Renders counted for `name` since the process started.
pub fn renders_of(name: &str) -> u64 {
    RENDERS
        .iter()
        .find(|s| s.name() == Some(name))
        .map_or(0, |s| s.count.load(Ordering::Relaxed))
}

/// Every counted view with its lifetime render count, most rendered first.
pub fn total_views() -> Vec<(&'static str, u64)> {
    top_n(
        RENDERS
            .iter()
            .filter_map(|s| s.name().map(|n| (n, s.count.load(Ordering::Relaxed))))
            .collect(),
        TOP_N,
    )
}

/// Renders per second of every view since the previous HUD sample. With `baseline` (the first
/// sample after enabling) only records the starting counts.
fn view_rates(elapsed: Duration, baseline: bool) -> Vec<ViewRate> {
    let secs = elapsed.as_secs_f64().max(0.001);
    let mut rates = Vec::new();
    for slot in RENDERS.iter() {
        let Some(name) = slot.name() else { continue };
        let total = slot.count.load(Ordering::Relaxed);
        let prev = slot.taken.swap(total, Ordering::Relaxed);
        if baseline {
            continue;
        }
        let delta = total.saturating_sub(prev);
        let per_sec = (delta as f64 / secs).round() as u64;
        rates.push(ViewRate {
            name,
            per_sec: per_sec.min(u64::from(u32::MAX)) as u32,
        });
    }
    rates.sort_by(|a, b| b.per_sec.cmp(&a.per_sec).then_with(|| a.name.cmp(b.name)));
    rates.truncate(TOP_N);
    rates
}

/// Top-N by count, ties broken by name (pure, so it is testable without the global registry).
pub fn top_n(mut items: Vec<(&'static str, u64)>, n: usize) -> Vec<(&'static str, u64)> {
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    items.truncate(n);
    items
}

// ----- RAM -----------------------------------------------------------------------------------

/// Private (committed) bytes of this process, `GetProcessMemoryInfo`. `None` if Windows refuses.
#[cfg(windows)]
pub fn private_bytes() -> Option<u64> {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut m = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is properly sized for the `_EX` layout and the current-process pseudo-handle is
    // always valid and needs no closing.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            std::ptr::from_mut(&mut m).cast::<PROCESS_MEMORY_COUNTERS>(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    };
    ok.is_ok().then_some(m.PrivateUsage as u64)
}

#[cfg(not(windows))]
pub fn private_bytes() -> Option<u64> {
    None
}

// ----- snapshot + text -----------------------------------------------------------------------

/// One view in the expanded HUD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewRate {
    pub name: &'static str,
    pub per_sec: u32,
}

/// What the HUD last sampled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HudSnapshot {
    pub fps: u32,
    pub p50: Option<Duration>,
    pub p95: Option<Duration>,
    pub max: Option<Duration>,
    pub jank: u32,
    pub private_bytes: Option<u64>,
    pub idle: bool,
    pub top: Vec<ViewRate>,
}

struct HudState {
    snapshot: HudSnapshot,
    sampled_at: Option<Instant>,
}

static STATE: Mutex<HudState> = Mutex::new(HudState {
    snapshot: HudSnapshot {
        fps: 0,
        p50: None,
        p95: None,
        max: None,
        jank: 0,
        private_bytes: None,
        idle: true,
        top: Vec::new(),
    },
    sampled_at: None,
});

fn state() -> std::sync::MutexGuard<'static, HudState> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Samples (at most [`SAMPLE_EVERY`]) and returns the current HUD snapshot. Never notifies.
pub fn sample(stats: &FrameStats) -> HudSnapshot {
    let now = Instant::now();
    let mut st = state();
    if let Some(at) = st.sampled_at
        && now.duration_since(at) < SAMPLE_EVERY
    {
        return st.snapshot.clone();
    }
    let first = st.sampled_at.is_none();
    let elapsed = st
        .sampled_at
        .map_or(SAMPLE_EVERY, |at| now.duration_since(at));
    let win = stats.window();
    let top = view_rates(elapsed, first);
    st.snapshot = HudSnapshot {
        fps: win.fps,
        p50: win.p50,
        p95: win.p95,
        max: win.max,
        jank: win.jank,
        private_bytes: private_bytes(),
        idle: win.idle,
        top,
    };
    st.sampled_at = Some(now);
    st.snapshot.clone()
}

/// The one-line HUD: `60 fps · 2,1 ms p95 · 0 jank · RAM 112 MB`, or `reposo · RAM 112 MB`.
pub fn hud_text(s: &HudSnapshot) -> String {
    let ram = s
        .private_bytes
        .map(|b| format!(" · RAM {}", format_bytes(b)))
        .unwrap_or_default();
    if s.idle {
        return format!("reposo{ram}");
    }
    let p95 = s.p95.map_or_else(|| "—".to_string(), format_ms);
    format!("{} fps · {p95} p95 · {} jank{ram}", s.fps, s.jank)
}

/// Markdown report for "Copiar informe": the current window plus the most rendered views.
pub fn report_text(stats: &FrameStats) -> String {
    let s = sample(stats);
    let na = "—".to_string();
    let mut out = String::new();
    out.push_str("## Selachi rendimiento\n\n");
    out.push_str(&format!(
        "- **FPS (último segundo):** {}{}\n",
        s.fps,
        if s.idle { " (reposo)" } else { "" }
    ));
    out.push_str(&format!(
        "- **CPU de frame:** p50 {} · p95 {} · máx {}\n",
        s.p50.map_or_else(|| na.clone(), format_ms),
        s.p95.map_or_else(|| na.clone(), format_ms),
        s.max.map_or_else(|| na.clone(), format_ms),
    ));
    out.push_str(&format!(
        "- **Jank (>{}):** {} en el último segundo\n",
        format_ms(JANK),
        s.jank
    ));
    out.push_str(&format!(
        "- **RAM privada:** {}\n",
        s.private_bytes.map_or(na, format_bytes)
    ));
    out.push_str("- **Vistas por renders (total):**\n");
    let views = total_views();
    if views.is_empty() {
        out.push_str("  - ninguna instrumentada\n");
    }
    for (name, total) in views {
        out.push_str(&format!("  - {name}: {}\n", format_count(total)));
    }
    out
}

// ----- painting ------------------------------------------------------------------------------

/// The overlay, or `None` when it is off (nothing is painted or sampled). Put it in the window
/// root, which must be `relative`. A click expands the render counter list.
pub fn hud(theme: &Theme, stats: &FrameStats, config_enabled: bool) -> Option<AnyElement> {
    if !enabled(config_enabled) {
        return None;
    }
    let snap = sample(stats);
    let c = theme.colors;
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(div().child(hud_text(&snap)));
    if is_expanded() {
        if snap.top.is_empty() {
            col = col.child(div().child("sin renders"));
        }
        for v in &snap.top {
            col = col.child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .gap(px(12.0))
                    .child(v.name)
                    .child(format!("{}/s", v.per_sec)),
            );
        }
    }
    Some(
        div()
            .id("perf-hud")
            .absolute()
            .right(px(12.0))
            .bottom(px(12.0))
            .flex()
            .flex_col()
            .p(px(6.0))
            .rounded(px(Radius::SM))
            .bg(Hsla::from(c.surface_2).alpha(0.82))
            .text_size(px(theme.typography.ui_size_xs))
            .font_family(theme.typography.mono_family)
            .text_color(c.muted)
            .on_click(|_, _, cx| {
                toggle_expanded();
                cx.refresh_windows();
            })
            .child(col)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_line_matches_the_documented_format() {
        let s = HudSnapshot {
            fps: 60,
            p50: Some(Duration::from_micros(900)),
            p95: Some(Duration::from_micros(2_100)),
            max: Some(Duration::from_millis(9)),
            jank: 0,
            private_bytes: Some(112 * 1024 * 1024),
            idle: false,
            top: Vec::new(),
        };
        assert_eq!(hud_text(&s), "60 fps · 2,1 ms p95 · 0 jank · RAM 112 MB");
    }

    #[test]
    fn idle_hud_says_reposo() {
        let s = HudSnapshot {
            private_bytes: Some(96 * 1024 * 1024),
            idle: true,
            ..HudSnapshot::default()
        };
        assert_eq!(hud_text(&s), "reposo · RAM 96 MB");
        let no_ram = HudSnapshot {
            idle: true,
            ..HudSnapshot::default()
        };
        assert_eq!(hud_text(&no_ram), "reposo");
    }

    #[test]
    fn top_n_sorts_by_count_then_name_and_truncates() {
        let items = vec![("B", 3), ("A", 3), ("C", 9), ("D", 1)];
        assert_eq!(top_n(items, 2), vec![("C", 9), ("A", 3)]);
        assert_eq!(top_n(Vec::new(), 5), vec![]);
    }

    #[test]
    fn count_render_is_additive_and_per_name() {
        count_render("perf-test-alpha");
        count_render("perf-test-alpha");
        count_render("perf-test-beta");
        assert_eq!(renders_of("perf-test-alpha"), 2);
        assert_eq!(renders_of("perf-test-beta"), 1);
        assert_eq!(renders_of("perf-test-none"), 0);
    }

    #[test]
    fn enablement_follows_config_env_and_toggle() {
        reset_override();
        assert!(enabled(true));
        assert!(!enabled(false));
        assert!(toggle(), "the toggle turns it on");
        assert!(enabled(false), "the runtime toggle beats the config");
        assert!(!toggle());
        assert!(!enabled(true), "forced off beats the config");
        reset_override();
        assert!(enabled(true));
    }

    #[test]
    fn expands_and_collapses() {
        let before = is_expanded();
        assert_eq!(toggle_expanded(), !before);
        assert_eq!(toggle_expanded(), before);
    }
}
