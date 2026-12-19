//! The «Base de datos» panel: header with «Refrescar» and instant local search, virtualized tree
//! of Dronte's `schema_tree` (connected project first and expanded), mention card of the clicked
//! table, double click «Abrir en Dronte» and drag to the composer (`@tabla`). Without Dronte:
//! empty state «Abre Dronte para ver tus bases» with «Abrir Dronte».
//!
//! No timers and no polling: the schema is requested when the panel opens and on «Refrescar»;
//! the filter is local and immediate.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use dronte_link::{LinkError, MentionCard, SchemaConnection};
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, SharedString, Subscription, Task, Window,
};
use panel_api::{Icon, PanelCtx, PanelId, PanelProvider, PanelZone};
use ui_kit::{TextField, TextFieldEvent};

use crate::client::DronteBackend;
use crate::model::{
    TableRef, TreeRow, connection_key, database_key, first_card, initial_expanded, rows,
    table_mention,
};

/// Registry id of the panel.
pub const PANEL_ID: &str = "dronte";

/// Fixed row height of the virtualized tree.
pub(crate) const ROW_H: f32 = 28.0;

/// Registers the panel as `dronte` («Base de datos»).
pub struct DrontePanelProvider {
    backend: Arc<dyn DronteBackend>,
}

impl DrontePanelProvider {
    pub fn new(backend: Arc<dyn DronteBackend>) -> Self {
        Self { backend }
    }
}

impl PanelProvider for DrontePanelProvider {
    fn id(&self) -> PanelId {
        PanelId::new(PANEL_ID)
    }

    fn title(&self) -> SharedString {
        "Base de datos".into()
    }

    fn icon(&self) -> Icon {
        Icon::Grid
    }

    fn allowed_zones(&self) -> &'static [PanelZone] {
        &[
            PanelZone::Right,
            PanelZone::Sidebar,
            PanelZone::Main,
            PanelZone::Bottom,
        ]
    }

    fn build(&self, ctx: PanelCtx, _window: &mut Window, cx: &mut App) -> AnyView {
        let backend = self.backend.clone();
        cx.new(|cx| DrontePanel::new(ctx, backend, cx)).into()
    }

    fn context_changed(
        &self,
        view: &AnyView,
        ctx: &PanelCtx,
        _window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Ok(panel) = view.clone().downcast::<DrontePanel>() else {
            return false;
        };
        panel.update(cx, |p, cx| p.retarget(ctx.clone(), cx));
        true
    }
}

/// What the panel is showing in the tree area.
pub(crate) enum LoadState {
    Loading,
    Ready(Vec<SchemaConnection>),
    /// Dronte is not open (or the link is off).
    Absent,
    Error(SharedString),
}

/// The card of the table clicked once (`mention_query`).
pub(crate) enum CardState {
    None,
    Loading(TableRef),
    Ready(TableRef, MentionCard),
    Failed(TableRef, SharedString),
}

pub struct DrontePanel {
    pub(crate) ctx: PanelCtx,
    pub(crate) backend: Arc<dyn DronteBackend>,
    pub(crate) search: Entity<TextField>,
    pub(crate) query: String,
    pub(crate) state: LoadState,
    pub(crate) linked: Option<String>,
    pub(crate) expanded: HashSet<String>,
    /// Flattened visible rows (recomputed only when the schema, expansion, filter or link change).
    pub(crate) visible: Rc<Vec<TreeRow>>,
    pub(crate) card: CardState,
    pub(crate) notice: Option<SharedString>,
    load_task: Option<Task<()>>,
    card_task: Option<Task<()>>,
    open_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl DrontePanel {
    pub(crate) fn new(
        ctx: PanelCtx,
        backend: Arc<dyn DronteBackend>,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = ctx.theme;
        let search = cx.new(|cx| TextField::new(theme, cx).placeholder("Buscar tablas…"));
        let mut subs = Vec::new();
        subs.push(
            cx.subscribe(&search, |this, field, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    this.query = field.read(cx).text().to_string();
                    this.recompute_rows();
                    cx.notify();
                }
            }),
        );
        let linked = backend.linked_connection();
        let mut panel = Self {
            ctx,
            backend,
            search,
            query: String::new(),
            state: LoadState::Loading,
            linked,
            expanded: HashSet::new(),
            visible: Rc::new(Vec::new()),
            card: CardState::None,
            notice: None,
            load_task: None,
            card_task: None,
            open_task: None,
            _subs: subs,
        };
        panel.load(cx);
        panel
    }

    /// New panel context (project, width class or theme). A changed linked connection reorders
    /// and expands the tree; the schema is not re-requested unless it was never loaded.
    pub(crate) fn retarget(&mut self, ctx: PanelCtx, cx: &mut Context<Self>) {
        let theme_changed = ctx.theme != self.ctx.theme;
        let linked = self.backend.linked_connection();
        let linked_changed = linked != self.linked;
        self.ctx = ctx;
        if theme_changed {
            let theme = self.ctx.theme;
            self.search.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        if linked_changed {
            if let Some(alias) = &linked {
                // Fold nothing: add the new linked connection and its databases to what is open.
                if let LoadState::Ready(connections) = &self.state {
                    self.expanded
                        .extend(initial_expanded(connections, Some(alias)));
                }
            }
            self.linked = linked;
            self.recompute_rows();
            cx.notify();
        } else if theme_changed {
            cx.notify();
        }
    }

    /// Requests `schema_tree` once (panel open / «Refrescar»).
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        self.state = LoadState::Loading;
        self.notice = None;
        self.recompute_rows();
        let backend = self.backend.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { backend.schema_tree(None) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                match result {
                    Ok(connections) => {
                        panel.linked = panel.backend.linked_connection();
                        panel.expanded = initial_expanded(&connections, panel.linked.as_deref());
                        panel.state = LoadState::Ready(connections);
                    }
                    Err(LinkError::DronteAbsent) => {
                        panel.expanded.clear();
                        panel.state = LoadState::Absent;
                    }
                    Err(error) => {
                        panel.expanded.clear();
                        panel.state = LoadState::Error(SharedString::from(format!(
                            "No se pudo leer el esquema: {error}"
                        )));
                    }
                }
                panel.card = CardState::None;
                panel.recompute_rows();
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn recompute_rows(&mut self) {
        let connections = match &self.state {
            LoadState::Ready(c) => c.as_slice(),
            _ => &[],
        };
        self.visible = Rc::new(rows(
            connections,
            self.linked.as_deref(),
            &self.expanded,
            &self.query,
        ));
    }

    /// Instant local filter (same as typing in the search field).
    pub fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.query = query.to_string();
        self.search.update(cx, |f, cx| f.set_text(query, cx));
        self.recompute_rows();
        cx.notify();
    }

    /// Rows currently listed (tests, host).
    pub fn tree_rows(&self) -> &[TreeRow] {
        self.visible.as_slice()
    }

    pub fn selected_table(&self) -> Option<&TableRef> {
        match &self.card {
            CardState::Loading(t) | CardState::Ready(t, _) | CardState::Failed(t, _) => Some(t),
            CardState::None => None,
        }
    }

    pub(crate) fn toggle_connection(&mut self, label: &str, cx: &mut Context<Self>) {
        let key = connection_key(label);
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.recompute_rows();
        cx.notify();
    }

    pub(crate) fn toggle_database(
        &mut self,
        connection: &str,
        database: &str,
        cx: &mut Context<Self>,
    ) {
        let key = database_key(connection, database);
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.recompute_rows();
        cx.notify();
    }

    /// One click on a table: asks Dronte for its card (`mention_query`).
    pub(crate) fn select_table(&mut self, table: TableRef, cx: &mut Context<Self>) {
        self.notice = None;
        self.card = CardState::Loading(table.clone());
        let backend = self.backend.clone();
        let mention = table_mention(&table.table);
        let wanted = table;
        self.card_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    backend
                        .mention_cards(mention.clone())
                        .map(|cards| first_card(cards, &mention))
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel.selected_table() != Some(&wanted) {
                    return;
                }
                panel.card = match result {
                    Ok(Some(card)) => CardState::Ready(wanted, card),
                    Ok(None) => CardState::Failed(
                        wanted,
                        SharedString::from("Sin tarjeta en la caché local de Dronte."),
                    ),
                    Err(LinkError::DronteAbsent) => CardState::Failed(
                        wanted,
                        SharedString::from("Abre Dronte para ver tus bases"),
                    ),
                    Err(error) => CardState::Failed(
                        wanted,
                        SharedString::from(format!("Dronte no respondió: {error}")),
                    ),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// SQL opened by «Abrir en Dronte» for a table: read-only `SELECT * FROM <tabla>`; Dronte
    /// never executes it by itself.
    pub fn table_sql(table: &str) -> String {
        format!("SELECT * FROM {table}")
    }

    /// Double click on a table (or «Abrir en Dronte» on its card): opens the table in a new Dronte
    /// tab without executing it.
    pub(crate) fn open_table(&mut self, table: &TableRef, cx: &mut Context<Self>) {
        let wanted = table.clone();
        let sql = Self::table_sql(&wanted.table);
        let connection = Some(wanted.connection.clone());
        let backend = self.backend.clone();
        self.open_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { backend.open_in_dronte(&sql, connection) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.notice = Some(match result {
                    Ok(()) => SharedString::from(format!(
                        "Abierto en Dronte (sin ejecutar): {}",
                        wanted.label()
                    )),
                    Err(LinkError::DronteAbsent) => {
                        SharedString::from("Abre Dronte para usar esto")
                    }
                    Err(error) => {
                        SharedString::from(format!("No se pudo abrir en Dronte: {error}"))
                    }
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn open_app(&mut self, cx: &mut Context<Self>) {
        self.notice = Some(match self.backend.launch() {
            Ok(()) => SharedString::from("Abriendo Dronte…"),
            Err(message) => SharedString::from(message),
        });
        cx.notify();
    }

    /// Payload of the drag of a table row: the composer accepts it and inserts `@tabla`.
    pub fn drag_payload(&self, table: &str) -> ui_chat::DraggedTable {
        ui_chat::DraggedTable {
            name: table.to_string(),
        }
    }

    pub(crate) fn on_row_click(&mut self, ix: usize, clicks: usize, cx: &mut Context<Self>) {
        let Some(row) = self.visible.get(ix).cloned() else {
            return;
        };
        match row {
            TreeRow::Connection { label, .. } => {
                if clicks >= 2 {
                    return;
                }
                self.toggle_connection(&label, cx);
            }
            TreeRow::Database {
                connection, name, ..
            } => {
                if clicks >= 2 {
                    return;
                }
                self.toggle_database(&connection, &name, cx);
            }
            TreeRow::Table { table } => {
                if clicks >= 2 {
                    self.card = CardState::Loading(table.clone());
                    self.open_table(&table, cx);
                } else {
                    self.select_table(table, cx);
                }
            }
        }
    }
}
