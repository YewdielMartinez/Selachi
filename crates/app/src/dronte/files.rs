//! Pure helpers of the Dronte bridge: the attachment Markdown file under
//! `<data>/dronte/attachments/<fecha>-<n>.md` (and the `.sql` note of `focus`), the notification
//! texts and small parsers. No GPUI and no shell state here.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use dronte_link::{Attachment, Environment, LinkError, ProjectLink, QueryNotice};

/// `<data>/dronte/attachments` (created when writing).
pub(crate) fn attachments_dir() -> std::io::Result<PathBuf> {
    let data = store::paths::app_data_dir().map_err(std::io::Error::other)?;
    Ok(data.join("dronte").join("attachments"))
}

/// Folder shown in the Markdown header for `environment`.
pub(crate) fn environment_label(environment: Environment) -> &'static str {
    match environment {
        Environment::Local => "local",
        Environment::Production => "producción",
    }
}

/// One Markdown table cell: `NULL` for SQL NULL, pipes escaped and newlines as `<br>`.
fn markdown_cell(cell: Option<&str>) -> String {
    match cell {
        None => "NULL".to_string(),
        Some(text) => text
            .replace('|', "\\|")
            .replace("\r\n", "<br>")
            .replace(['\n', '\r'], "<br>"),
    }
}

/// Markdown table of the result rows: header, separator and every row (`NULL` for `None`).
fn markdown_table(out: &mut String, attachment: &Attachment) {
    let width = attachment
        .columns
        .len()
        .max(attachment.rows.iter().map(Vec::len).max().unwrap_or(0));
    if width == 0 {
        out.push_str("_Sin columnas._\n");
        return;
    }
    let header = (0..width)
        .map(|i| {
            markdown_cell(Some(
                attachment.columns.get(i).map(String::as_str).unwrap_or(""),
            ))
        })
        .collect::<Vec<_>>();
    out.push_str("| ");
    out.push_str(&header.join(" | "));
    out.push_str(" |\n| ");
    out.push_str(&vec!["---"; width].join(" | "));
    out.push_str(" |\n");
    for row in &attachment.rows {
        let cells = (0..width)
            .map(|i| markdown_cell(row.get(i).and_then(|c| c.as_deref())))
            .collect::<Vec<_>>();
        out.push_str("| ");
        out.push_str(&cells.join(" | "));
        out.push_str(" |\n");
    }
}

/// Content of the attachment file: query in a ```sql block, Markdown table of the rows with
/// `NULL`, the note, engine and environment.
#[allow(dead_code)]
pub(crate) fn attachment_markdown(attachment: &Attachment) -> String {
    attachment_markdown_with_alias(attachment, None)
}

/// Like [`attachment_markdown`], with the Dronte connection alias (only its name, never
/// credentials) when the chat's project is linked.
pub(crate) fn attachment_markdown_with_alias(
    attachment: &Attachment,
    alias: Option<&str>,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("# Resultado de Dronte\n\n");
    let _ = writeln!(out, "- **Motor:** {}", attachment.engine);
    let _ = writeln!(
        out,
        "- **Entorno:** {}",
        environment_label(attachment.environment)
    );
    if let Some(alias) = alias.map(str::trim).filter(|a| !a.is_empty()) {
        let _ = writeln!(out, "- **Conexión:** {alias}");
    }
    let _ = writeln!(out, "- **Filas:** {}\n", attachment.rows.len());
    out.push_str("## Consulta\n\n```sql\n");
    out.push_str(attachment.query.trim_end_matches('\n'));
    out.push_str("\n```\n\n");
    if let Some(note) = attachment
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        out.push_str("## Nota\n\n");
        out.push_str(note);
        out.push_str("\n\n");
    }
    out.push_str("## Resultado\n\n");
    markdown_table(&mut out, attachment);
    out
}

static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

/// Writes `content` as `<dir>/<fecha>-<n>.<ext>` without ever overwriting an existing file.
fn write_numbered(dir: &Path, extension: &str, content: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    std::fs::create_dir_all(dir)?;
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    loop {
        let n = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{date}-{n}.{extension}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(content.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// `<data>/dronte/diagrams` (created when writing).
pub(crate) fn diagrams_dir() -> std::io::Result<PathBuf> {
    let data = store::paths::app_data_dir().map_err(std::io::Error::other)?;
    Ok(data.join("dronte").join("diagrams"))
}

/// Writes the SVG of a mention diagram to `<data>/dronte/diagrams/<fecha>-<n>.svg`.
pub(crate) fn write_diagram_file(svg: &str) -> std::io::Result<PathBuf> {
    write_numbered(&diagrams_dir()?, "svg", svg)
}

/// Executable of Dronte: the explicit «Ruta de Dronte» when it points to an existing file, else
/// `%LOCALAPPDATA%\Programs\Dronte\dronte.exe` when it exists. Never invents a path.
pub(crate) fn dronte_exe_path(configured: &str) -> Option<PathBuf> {
    if let Some(path) = Some(configured.trim())
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(path);
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    let fallback = PathBuf::from(local)
        .join("Programs")
        .join("Dronte")
        .join("dronte.exe");
    fallback.is_file().then_some(fallback)
}

/// Writes a Dronte result as `<data>/dronte/attachments/<fecha>-<n>.md`.
pub(crate) fn write_attachment_file(
    attachment: &Attachment,
    alias: Option<&str>,
) -> std::io::Result<PathBuf> {
    write_numbered(
        &attachments_dir()?,
        "md",
        &attachment_markdown_with_alias(attachment, alias),
    )
}

/// A task query recovered from a Dronte attachment file: the SQL of its ```sql block (or the
/// whole file for a `.sql` note) and the connection alias line, when present.
pub(crate) fn parse_attachment_query(path: &Path) -> Option<(String, Option<String>)> {
    let raw = std::fs::read_to_string(path).ok()?;
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
    {
        let sql = raw.trim();
        return (!sql.is_empty()).then(|| (sql.to_string(), None));
    }
    let mut alias: Option<String> = None;
    let mut sql = String::new();
    let mut in_sql = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- **Conexión:**") {
            let a = rest.trim();
            if !a.is_empty() {
                alias = Some(a.to_string());
            }
            continue;
        }
        if !in_sql {
            if let Some(lang) = trimmed.strip_prefix("```")
                && lang
                    .split_whitespace()
                    .next()
                    .is_some_and(|l| l.eq_ignore_ascii_case("sql"))
            {
                in_sql = true;
                sql.clear();
            }
        } else if trimmed == "```" {
            break;
        } else if !sql.is_empty() || !trimmed.is_empty() {
            sql.push_str(line);
            sql.push('\n');
        }
    }
    let sql = sql.trim().to_string();
    (!sql.is_empty()).then_some((sql, alias))
}

/// Writes the SQL that Dronte offered on `focus` as `<fecha>-<n>.sql`.
pub(crate) fn write_sql_note(sql: &str) -> std::io::Result<PathBuf> {
    let mut content = sql.trim_end_matches('\n').to_string();
    content.push('\n');
    write_numbered(&attachments_dir()?, "sql", &content)
}

/// `12,3 s`: one decimal, Spanish comma.
pub(crate) fn format_seconds(duration_ms: u64) -> String {
    let seconds = duration_ms as f64 / 1000.0;
    format!("{seconds:.1}").replace('.', ",") + " s"
}

/// `42 filas` / `1 fila`.
pub(crate) fn rows_text(rows: u64) -> String {
    if rows == 1 {
        "1 fila".to_string()
    } else {
        format!("{rows} filas")
    }
}

/// Title, first and second line of the Windows notification for `query_finished`.
/// `title · line1` reads «Consulta terminada en Producción · 12,3 s · 42 filas»; a failure shows
/// the error Dronte already masked in `line2`.
pub(crate) fn query_finished_notification(notice: &QueryNotice) -> (String, String, String) {
    let took = format_seconds(notice.duration_ms);
    if notice.ok {
        let title = format!("Consulta terminada en {}", notice.label);
        let line1 = match notice.rows {
            Some(rows) => format!("{took} · {}", rows_text(rows)),
            None => took,
        };
        (title, line1, String::new())
    } else {
        let title = format!("Consulta fallida en {}", notice.label);
        let line2 = notice.error_masked.clone().unwrap_or_default();
        (title, took, line2)
    }
}

/// Line shown under a linked project in the sidebar: the linked connection alias, or Dronte's
/// hint that the project has connection data to review.
pub(crate) fn project_note(link: &ProjectLink) -> Option<String> {
    if let Some(alias) = link
        .connection_label
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        Some(format!("Base de datos: {alias} (Dronte)"))
    } else if link.env_file_detected {
        Some("Dronte encontró datos de conexión en este proyecto — revisa Dronte".to_string())
    } else {
        None
    }
}

/// Agent named by Dronte (`claude`, `codex`, `opencode`) or `None` when unknown (the chat then
/// uses the default agent).
pub(crate) fn parse_agent(name: &str) -> Option<agents_driver::AgentKind> {
    match name.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude code" | "claudecode" => Some(agents_driver::AgentKind::ClaudeCode),
        "codex" => Some(agents_driver::AgentKind::Codex),
        "opencode" | "open-code" => Some(agents_driver::AgentKind::OpenCode),
        _ => None,
    }
}

/// User-facing message for a failed outgoing request.
pub(crate) fn link_error_message(error: &LinkError) -> String {
    match error {
        LinkError::DronteAbsent => "Abre Dronte para usar esto".to_string(),
        LinkError::Timeout => "Dronte no respondió a tiempo".to_string(),
        other => format!("No se pudo hablar con Dronte: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Attachment {
        Attachment {
            query: "SELECT id, nombre FROM clientes WHERE activo = 1".into(),
            engine: "mysql".into(),
            columns: vec!["id".into(), "nombre".into()],
            rows: vec![
                vec![Some("1".into()), Some("Ana".into())],
                vec![Some("2".into()), None],
                vec![Some("3".into()), Some("a|b\nc".into())],
            ],
            note: Some("Solo clientes activos".into()),
            environment: Environment::Production,
        }
    }

    #[test]
    fn attachment_markdown_has_query_table_nulls_note_engine_and_environment() {
        let md = attachment_markdown(&sample());
        assert!(md.contains("```sql\nSELECT id, nombre FROM clientes WHERE activo = 1\n```"));
        assert!(md.contains("| id | nombre |"));
        assert!(md.contains("| --- | --- |"));
        assert!(md.contains("| 1 | Ana |"));
        assert!(md.contains("| 2 | NULL |"));
        assert!(md.contains("| 3 | a\\|b<br>c |"));
        assert!(md.contains("Solo clientes activos"));
        assert!(md.contains("**Motor:** mysql"));
        assert!(md.contains("**Entorno:** producción"));
        assert!(md.contains("**Filas:** 3"));

        let mut local = sample();
        local.environment = Environment::Local;
        local.note = None;
        local.rows.clear();
        let md = attachment_markdown(&local);
        assert!(md.contains("**Entorno:** local"));
        assert!(!md.contains("## Nota"));
        assert!(md.contains("| id | nombre |"));
    }

    #[test]
    fn attachment_file_gets_date_and_increasing_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let first = write_numbered(dir.path(), "md", "uno").unwrap();
        let second = write_numbered(dir.path(), "md", "dos").unwrap();
        let first_name = first.file_name().unwrap().to_string_lossy().to_string();
        let second_name = second.file_name().unwrap().to_string_lossy().to_string();
        assert!(first_name.ends_with(".md") && second_name.ends_with(".md"));
        assert_ne!(first_name, second_name);
        // <fecha>-<n>.md: the date prefix is today's local date.
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(first_name.starts_with(&format!("{today}-")), "{first_name}");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "uno");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "dos");
    }

    #[test]
    fn query_finished_texts_read_naturally() {
        let ok = QueryNotice {
            label: "Producción".into(),
            duration_ms: 12_340,
            rows: Some(42),
            ok: true,
            error_masked: None,
        };
        let (title, line1, line2) = query_finished_notification(&ok);
        assert_eq!(title, "Consulta terminada en Producción");
        assert_eq!(line1, "12,3 s · 42 filas");
        assert_eq!(
            format!("{title} · {line1}"),
            "Consulta terminada en Producción · 12,3 s · 42 filas"
        );
        assert!(line2.is_empty());

        let failed = QueryNotice {
            label: "Producción".into(),
            duration_ms: 11_000,
            rows: None,
            ok: false,
            error_masked: Some("Duplicate entry '?' for key 'clientes.email'".into()),
        };
        let (title, line1, line2) = query_finished_notification(&failed);
        assert_eq!(title, "Consulta fallida en Producción");
        assert_eq!(line1, "11,0 s");
        assert_eq!(line2, "Duplicate entry '?' for key 'clientes.email'");
        assert_eq!(rows_text(1), "1 fila");
        assert_eq!(format_seconds(600), "0,6 s");
    }

    #[test]
    fn project_note_prefers_the_alias_then_the_env_hint() {
        let linked = ProjectLink {
            connection_label: Some("Local facturación".into()),
            environment: dronte_link::ContextEnvironment::Local,
            env_file_detected: false,
        };
        assert_eq!(
            project_note(&linked).as_deref(),
            Some("Base de datos: Local facturación (Dronte)")
        );
        let env = ProjectLink {
            connection_label: None,
            environment: dronte_link::ContextEnvironment::Unset,
            env_file_detected: true,
        };
        assert_eq!(
            project_note(&env).as_deref(),
            Some("Dronte encontró datos de conexión en este proyecto — revisa Dronte")
        );
        let nothing = ProjectLink {
            connection_label: None,
            environment: dronte_link::ContextEnvironment::Unset,
            env_file_detected: false,
        };
        assert!(project_note(&nothing).is_none());
    }

    #[test]
    fn agents_are_parsed_by_name_and_unknown_is_default() {
        assert_eq!(
            parse_agent("claude"),
            Some(agents_driver::AgentKind::ClaudeCode)
        );
        assert_eq!(
            parse_agent(" Codex "),
            Some(agents_driver::AgentKind::Codex)
        );
        assert_eq!(
            parse_agent("opencode"),
            Some(agents_driver::AgentKind::OpenCode)
        );
        assert_eq!(parse_agent("desconocido"), None);
        assert_eq!(parse_agent(""), None);
    }
}
