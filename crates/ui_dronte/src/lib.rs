//! `ui_dronte`: the «Base de datos» panel (K3) and the shared client the app wires to its Dronte
//! bridge.
//!
//! * [`model`]: pure tree of `schema_tree` (connection -> database -> table/view), the linked
//!   connection first and expanded, and the instant local filter. No GPUI.
//! * [`client`]: [`DronteShared`] (the live link state the app updates: service, presence, linked
//!   connection, Dronte exe) and [`DronteClient`] implementing [`DronteBackend`]. All requests go
//!   through `dronte_link` on demand; nothing polls.
//! * [`view`]: [`DrontePanel`] + [`DrontePanelProvider`] (id `"dronte"`, title «Base de datos»),
//!   virtualized with `VirtualList`, with the empty state «Abre Dronte para ver tus bases».
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod client;
pub mod model;
mod panel_view;
mod view;

pub use client::{DronteBackend, DronteClient, DronteShared};
pub use model::{
    TableRef, TreeRow, connection_key, database_key, initial_expanded, rows, table_mention,
};
pub use view::{DrontePanel, DrontePanelProvider, PANEL_ID};

#[cfg(test)]
mod tests;
