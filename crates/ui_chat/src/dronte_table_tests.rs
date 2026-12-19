//! Unit tests of the Dronte attachment parser, TSV, sort and the chat-view table state.

use super::*;
use crate::chat_view::ChatView;

#[cfg(test)]
impl ChatView {
    /// State of a mini table by its file tag (tests).
    pub(crate) fn test_table_state(&self, tag: &str) -> Option<TableState> {
        self.table_states
            .iter()
            .find(|((_, path), _)| {
                path.file_stem()
                    .is_some_and(|stem| stem.to_string_lossy() == tag)
            })
            .map(|(_, state)| state.clone())
    }
}

#[cfg(test)]
mod parser_tests {
    use super::*;

    const SAMPLE: &str = "# Resultado de Dronte

- **Motor:** mysql
- **Entorno:** local
- **Filas:** 3

## Consulta

```sql
SELECT id, nombre FROM clientes WHERE activo = 1
```

## Nota

Solo clientes activos

## Resultado

| id | nombre |
| --- | --- |
| 2 | NULL |
| 10 | Ana |
| 1 | a\\|b |
";

    #[test]
    fn parses_attachment_markdown_with_query_columns_nulls_and_note() {
        let table = parse_dronte_markdown(SAMPLE).unwrap();
        assert_eq!(
            table.query,
            "SELECT id, nombre FROM clientes WHERE activo = 1"
        );
        assert_eq!(table.engine.as_deref(), Some("mysql"));
        assert_eq!(table.environment.as_deref(), Some("local"));
        assert_eq!(table.note.as_deref(), Some("Solo clientes activos"));
        assert_eq!(table.columns, vec!["id", "nombre"]);
        assert_eq!(table.rows.len(), 3);
        assert_eq!(table.rows[0], vec![Some("2".into()), None]);
        assert!(table.is_null(0, 1));
        assert_eq!(table.rows[2][1].as_deref(), Some("a|b"));
        assert!(parse_dronte_markdown("# nada").is_none());
    }

    #[test]
    fn sorts_numerically_and_textually_with_nulls_last_and_flips_direction() {
        let table = parse_dronte_markdown(SAMPLE).unwrap();
        assert_eq!(table.sorted_indices(0, true), vec![2, 0, 1]);
        assert_eq!(table.sorted_indices(0, false), vec![1, 0, 2]);
        // NULL stays last in both directions.
        assert_eq!(table.sorted_indices(1, true), vec![1, 2, 0]);
        assert_eq!(table.sorted_indices(1, false), vec![2, 1, 0]);
        let mut state = TableState::default();
        state.toggle(&table, 0);
        assert_eq!(state.order, vec![2, 0, 1]);
        state.toggle(&table, 0);
        assert_eq!(state.order, vec![1, 0, 2]);
        assert_eq!(state.sort, Some((0, false)));
    }

    #[test]
    fn tsv_quotes_special_fields_and_writes_null() {
        let table = DronteTable {
            path: None,
            query: String::new(),
            engine: None,
            environment: None,
            note: None,
            columns: vec!["id".into(), "texto".into()],
            rows: vec![
                vec![Some("1".into()), None],
                vec![Some("2".into()), Some("a\tb".into())],
            ],
        };
        assert_eq!(table.tsv(), "id\ttexto\n1\tNULL\n2\t\"a\tb\"");
    }

    #[test]
    fn only_markdown_files_under_dronte_attachments_are_recognized() {
        assert!(is_dronte_attachment_path(Path::new(
            r"C:\Users\ana\AppData\Roaming\Selachi\dronte\attachments\2026-12-19-0.md"
        )));
        assert!(!is_dronte_attachment_path(Path::new(
            r"C:\Users\ana\AppData\Roaming\Selachi\dronte\attachments\2026-12-19-0.sql"
        )));
        assert!(!is_dronte_attachment_path(Path::new(
            r"C:\proyecto\notas.md"
        )));
    }
}
