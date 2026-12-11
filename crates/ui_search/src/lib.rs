//! `ui_search`: project-wide text search (Ctrl+Shift+F) as a `PanelProvider` with id `search`.
//!
//! * [`engine`]: the pure search — a parallel `ignore` walk, `grep-searcher` per file with a
//!   `grep-regex` matcher, include / exclude globs, `.gitignore` (or not), a 10 000 match cap,
//!   binary and > 2 MB files skipped, cancellation, and streaming batches (every ~50 ms or 200
//!   matches). No GPUI: unit-tested.
//! * [`model`]: the row model (one header per file, its hits under it), glob field parsing and the
//!   F4 cursor. Pure and unit-tested.
//! * [`SearchProvider`] / [`SearchPanel`]: the `PanelProvider` (`Right | Sidebar | Bottom`) and its
//!   view. The query is debounced 200 ms, the previous walk is cancelled, and a click or Enter on a
//!   hit opens the file at that line through [`ui_viewer::ViewerEvent::OpenFileAt`] (the app's
//!   existing "open in the viewer" path).
//!
//! Integration:
//!
//! ```ignore
//! ui_search::bind_keys(cx);                     // once: F4 / Shift+F4 in the results
//! let search = ui_search::SearchProvider::new().on_event(|ev, cx| shell.on_viewer_event(ev, cx));
//! registry.register(search.clone());            // PanelProvider "search"
//! search.set_query("needle", cx);               // seed the query (e.g. a viewer selection)
//! shell.show_panel(PanelId::new(ui_search::PANEL_ID), window, cx);
//! ```
//!
//! Zero idle cost: no watcher and no timer while the query is empty; a finished search leaves
//! nothing running.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod engine;
mod model;
pub mod replace;
mod view;

pub use engine::{
    Batch, FileHits, MAX_FILE_BYTES, MAX_MATCHES, SearchError, SearchHit, SearchOptions,
    SearchOutcome,
};
pub use model::{Row, build_rows, first_line, parse_globs, step_hit, total_matches};
pub use replace::{FileOutcome, ReplaceError, ReplacePattern, Skip};
pub use view::{
    PANEL_ID, ROW_H, SEARCH_CONTEXT, SearchFlags, SearchPanel, SearchProvider, bind_keys,
};
