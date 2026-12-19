//! Pure tree model of Dronte's `schema_tree` response: flattening to list rows, linked connection
//! first and expanded, and the instant local filter (no Dronte round trip while typing).

use std::collections::HashSet;

use dronte_link::{
    ContextEnvironment, Mention, MentionCard, SchemaConnection, SchemaDatabase, SchemaTable,
};

/// One table or view with its full path in the tree.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TableRef {
    pub connection: String,
    pub database: String,
    pub table: String,
    /// `table` or `view` as Dronte reports it.
    pub kind: String,
}

impl TableRef {
    /// `base.tabla` (or just `tabla` when the database name is empty).
    pub fn label(&self) -> String {
        if self.database.is_empty() {
            self.table.clone()
        } else {
            format!("{}.{}", self.database, self.table)
        }
    }

    pub fn is_view(&self) -> bool {
        self.kind.eq_ignore_ascii_case("view")
    }
}

/// One row of the virtualized list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
    Connection {
        label: String,
        engine: String,
        environment: ContextEnvironment,
        expanded: bool,
        linked: bool,
        /// Tables under this connection (after the filter).
        tables: usize,
    },
    Database {
        connection: String,
        name: String,
        expanded: bool,
        tables: usize,
    },
    Table {
        table: TableRef,
    },
}

/// Expansion key of a connection.
pub fn connection_key(label: &str) -> String {
    format!("c:{label}")
}

/// Expansion key of a database of a connection.
pub fn database_key(label: &str, database: &str) -> String {
    format!("d:{label}\u{1f}{database}")
}

/// The `@tabla` mention the panel inserts in the composer when the table is dragged there (or
/// the mention queried for its card).
pub fn table_mention(table: &str) -> Mention {
    Mention::Table {
        name: table.to_string(),
    }
}

/// Connections with the linked one first (when present) and the rest in Dronte's order.
fn ordered<'a>(
    connections: &'a [SchemaConnection],
    linked: Option<&str>,
) -> Vec<&'a SchemaConnection> {
    let mut out: Vec<&SchemaConnection> = Vec::with_capacity(connections.len());
    if let Some(alias) = linked {
        out.extend(
            connections
                .iter()
                .filter(|c| c.label.eq_ignore_ascii_case(alias)),
        );
    }
    out.extend(
        connections
            .iter()
            .filter(|c| linked.is_none_or(|l| !c.label.eq_ignore_ascii_case(l))),
    );
    out
}

/// Initial expansion: the linked connection and its databases start expanded, everything else
/// starts folded.
pub fn initial_expanded(connections: &[SchemaConnection], linked: Option<&str>) -> HashSet<String> {
    let mut set = HashSet::new();
    let Some(alias) = linked.map(str::trim).filter(|a| !a.is_empty()) else {
        return set;
    };
    for conn in connections
        .iter()
        .filter(|c| c.label.eq_ignore_ascii_case(alias))
    {
        set.insert(connection_key(&conn.label));
        for db in &conn.databases {
            set.insert(database_key(&conn.label, &db.name));
        }
    }
    set
}

/// Tables of `db` that pass the filter (all when not filtering).
fn matching_tables<'a>(db: &'a SchemaDatabase, filtering: bool, q: &str) -> Vec<&'a SchemaTable> {
    db.tables
        .iter()
        .filter(|t| !filtering || t.name.to_lowercase().contains(q))
        .collect()
}

/// Rows the panel paints for `connections`, the current `expanded` keys and the `query` filter.
/// With a non-empty query only matching tables (name contains it, case-insensitive) are listed
/// with their connection and database headers, regardless of the folded state.
pub fn rows(
    connections: &[SchemaConnection],
    linked: Option<&str>,
    expanded: &HashSet<String>,
    query: &str,
) -> Vec<TreeRow> {
    let q = query.trim().to_lowercase();
    let filtering = !q.is_empty();
    let mut out = Vec::new();
    for conn in ordered(connections, linked) {
        let is_linked = linked.is_some_and(|l| conn.label.eq_ignore_ascii_case(l));
        let conn_open = filtering || expanded.contains(&connection_key(&conn.label));
        let total: usize = conn
            .databases
            .iter()
            .map(|db| matching_tables(db, filtering, &q).len())
            .sum();
        if filtering && total == 0 {
            continue;
        }
        out.push(TreeRow::Connection {
            label: conn.label.clone(),
            engine: conn.engine.clone(),
            environment: conn.environment,
            expanded: conn_open,
            linked: is_linked,
            tables: total,
        });
        if !conn_open {
            continue;
        }
        for db in &conn.databases {
            let tables = matching_tables(db, filtering, &q);
            if filtering && tables.is_empty() {
                continue;
            }
            let db_open = filtering || expanded.contains(&database_key(&conn.label, &db.name));
            out.push(TreeRow::Database {
                connection: conn.label.clone(),
                name: db.name.clone(),
                expanded: db_open,
                tables: tables.len(),
            });
            if !db_open {
                continue;
            }
            for table in tables {
                out.push(TreeRow::Table {
                    table: TableRef {
                        connection: conn.label.clone(),
                        database: db.name.clone(),
                        table: table.name.clone(),
                        kind: table.kind.clone(),
                    },
                });
            }
        }
    }
    out
}

/// First card of `cards` matching `mention` (Dronte may return one card per mention).
pub fn first_card(cards: Vec<MentionCard>, mention: &Mention) -> Option<MentionCard> {
    cards.into_iter().find(|c| &c.mention == mention)
}
