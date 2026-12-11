//! Problem reports from delegated agents in unattended runs.
//!
//! A delegated agent (codex / gemini / opencode / claude / agy) runs as a separate process and cannot
//! call Selachi's MCP tools, so the only way it can tell us that something in the task or the
//! environment blocked or misled it is its own final message. The harness asks for an optional
//! `## Problemas del entorno` section in the prompt it builds (see [`instruction_block`]) and
//! [`extract_problems`] reads it back, the same way [`crate::profiles::memory::extract_lessons`]
//! reads `## Lecciones`.
//!
//! Reports are kept as JSONL in `<data dir>\agent-runs\problems.jsonl`, next to the run records, so
//! any process can read them. Each entry is redacted (`store::redact`) and capped before it is
//! stored, and the file keeps only the last [`MAX_ENTRIES`] entries. An entry is identified by a
//! stable id, so parsing the same run twice never duplicates it.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Most entries kept in the store.
pub const MAX_ENTRIES: usize = 500;
/// Most reports read from one agent reply.
pub const MAX_PER_REPORT: usize = 10;
/// Longest report kept, in characters.
pub const MAX_TEXT_CHARS: usize = 2_000;
/// Default number of entries `list_problems` returns.
pub const DEFAULT_LIST: usize = 20;

/// One report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProblemReport {
    /// Stable identity (`run:<run_id>:<i>`, `plan:<plan>:<task>:<i>`, `team:<team>:<role>:<i>`,
    /// `caller:<ms>:<n>`). Re-parsing the same output never adds a second copy.
    pub id: String,
    /// When it was recorded (RFC 3339, local time).
    pub at: String,
    /// Run it came from, if any.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Plan it came from, if it was a plan task.
    #[serde(default)]
    pub plan_id: Option<String>,
    /// Team run it came from, if it was a team role.
    #[serde(default)]
    pub team_id: Option<String>,
    /// Agent that reported it (`None` when the calling agent reported it itself).
    #[serde(default)]
    pub agent: Option<String>,
    /// Redacted, capped text.
    pub text: String,
}

impl ProblemReport {
    fn new(id: String, now_ms: i64, text: &str) -> ProblemReport {
        ProblemReport {
            id,
            at: rfc3339(now_ms),
            run_id: None,
            plan_id: None,
            team_id: None,
            agent: None,
            text: clean(text),
        }
    }
}

fn rfc3339(now_ms: i64) -> String {
    chrono::DateTime::<chrono::Local>::from(
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms)
            .unwrap_or_else(chrono::Utc::now),
    )
    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Cuts `text` to [`MAX_TEXT_CHARS`] characters, without the diff banner `cap_chars` adds.
fn cap(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT_CHARS {
        text.to_string()
    } else {
        text.chars().take(MAX_TEXT_CHARS).collect()
    }
}

/// Redacts and caps the text, collapses it to one line.
fn clean(text: &str) -> String {
    let one_line = text.trim().replace(['\r', '\n'], " ");
    let one_line = one_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let redacted = store::redact(&one_line).text;
    cap(redacted.trim())
}

fn fold_char(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' | 'Á' | 'À' | 'Ä' | 'Â' | 'Ã' | 'Å' => 'a',
        'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'Ó' | 'Ò' | 'Ö' | 'Ô' | 'Õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
        'ñ' | 'Ñ' => 'n',
        other => other,
    }
}

fn folded(s: &str) -> String {
    s.chars()
        .flat_map(|c| fold_char(c).to_lowercase())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_problems_heading(line: &str) -> bool {
    let t = line.trim();
    if !t.starts_with('#') {
        return false;
    }
    let text = t
        .trim_start_matches('#')
        .trim()
        .trim_end_matches(':')
        .trim();
    let folded = folded(text);
    matches!(
        folded.as_str(),
        "problemas del entorno" | "problemas de entorno" | "environment problems" | "problems"
    )
}

fn bullet_text(line: &str) -> Option<&str> {
    let t = line.trim();
    let rest = t.strip_prefix('-').or_else(|| t.strip_prefix('*'))?;
    if rest.is_empty() {
        return Some("");
    }
    rest.starts_with([' ', '\t']).then(|| rest.trim())
}

/// `true` for a bullet that says "nothing to report".
fn says_nothing(text: &str) -> bool {
    let folded = folded(text);
    matches!(
        folded.trim_end_matches('.'),
        "nada" | "ninguno" | "ninguna" | "sin problemas" | "todo bien" | "nothing" | "none"
    )
}

fn flush_paragraph(paragraph: &mut Vec<String>, out: &mut Vec<String>, saw_bullet: bool) {
    if saw_bullet || paragraph.is_empty() {
        paragraph.clear();
        return;
    }
    let joined = paragraph.join(" ");
    let item = joined.trim();
    if !item.is_empty() && !says_nothing(item) {
        out.push(cap(item));
    }
    paragraph.clear();
}

/// The reports under a `## Problemas del entorno` heading: its bullets, or its paragraph when it
/// has no bullets. Caps the count and the length, drops duplicates and "nothing" answers.
/// No such section means no reports.
pub fn extract_problems(agent_text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut paragraph: Vec<String> = Vec::new();
    let mut saw_bullet = false;

    for line in agent_text.lines() {
        let t = line.trim();
        if t.starts_with('#') {
            if in_section {
                flush_paragraph(&mut paragraph, &mut out, saw_bullet);
                in_section = is_problems_heading(t);
                saw_bullet = false;
                if in_section {
                    continue;
                }
                break;
            }
            in_section = is_problems_heading(t);
            saw_bullet = false;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(raw) = bullet_text(t) {
            saw_bullet = true;
            let item = raw.trim();
            if item.is_empty() || says_nothing(item) {
                continue;
            }
            let item = cap(item);
            if out.iter().any(|q| folded(q) == folded(&item)) {
                continue;
            }
            out.push(item);
            if out.len() >= MAX_PER_REPORT {
                return out;
            }
        } else if !t.is_empty() && !saw_bullet {
            paragraph.push(t.to_string());
        }
    }
    flush_paragraph(&mut paragraph, &mut out, saw_bullet);
    out.truncate(MAX_PER_REPORT);
    out
}

/// The optional-section request appended to every delegated prompt. Empty answers are fine.
pub fn instruction_block() -> &'static str {
    "=== PROBLEMAS DEL ENTORNO (opcional) ===\n\
     Si algo del entorno o de estas instrucciones te bloqueó o te confundió (falta un archivo, una \
     credencial que falla, una herramienta que falla sin dar error, instrucciones equivocadas), \
     añade al final de tu respuesta una sección `## Problemas del entorno` con viñetas cortas. \
     Es opcional: si no hubo nada, omítela.\n\
     === FIN PROBLEMAS DEL ENTORNO ==="
}

/// `<data dir>\agent-runs\problems.jsonl`.
pub fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join("agent-runs").join("problems.jsonl")
}

/// Every stored entry, oldest first. Lines that do not parse are skipped (the file is a log, not a
/// source of truth).
pub fn load(data_dir: &Path) -> Vec<ProblemReport> {
    let text = match std::fs::read_to_string(store_path(data_dir)) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    text.lines()
        .filter_map(|l| serde_json::from_str::<ProblemReport>(l).ok())
        .collect()
}

/// Append `entries` (newest last), skipping ids that are already stored, and keep the last
/// [`MAX_ENTRIES`]. Returns how many were actually added.
pub fn append(data_dir: &Path, entries: &[ProblemReport]) -> std::io::Result<usize> {
    if entries.is_empty() {
        return Ok(0);
    }
    let _guard = lock();
    let path = store_path(data_dir);
    let mut all = load(data_dir);
    let before = all.len();
    for e in entries {
        if all.iter().any(|x| x.id == e.id) {
            continue;
        }
        all.push(e.clone());
    }
    let added = all.len() - before;
    if added == 0 {
        return Ok(0);
    }
    let extra = all.len().saturating_sub(MAX_ENTRIES);
    if extra > 0 {
        all.drain(..extra);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("jsonl.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        for e in &all {
            let line = serde_json::to_string(e).map_err(std::io::Error::other)?;
            writeln!(f, "{line}")?;
        }
        f.flush()?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(added)
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Records the problems found in one finished run's output (idempotent). Returns how many new
/// reports were added.
pub fn capture_run(data_dir: &Path, run_id: &str, agent: Option<&str>, text: &str) -> usize {
    let now = chat_core::now_ms();
    let entries: Vec<ProblemReport> = extract_problems(text)
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let mut e = ProblemReport::new(format!("run:{run_id}:{i}"), now, &t);
            e.run_id = Some(run_id.to_string());
            e.agent = agent.map(str::to_string);
            e
        })
        .collect();
    append(data_dir, &entries).unwrap_or(0)
}

/// Records the problems of one plan task (idempotent).
pub fn capture_plan(
    data_dir: &Path,
    plan_id: &str,
    task_id: &str,
    run_id: Option<&str>,
    agent: Option<&str>,
    text: &str,
) -> usize {
    let now = chat_core::now_ms();
    let entries: Vec<ProblemReport> = extract_problems(text)
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let mut e = ProblemReport::new(format!("plan:{plan_id}:{task_id}:{i}"), now, &t);
            e.plan_id = Some(plan_id.to_string());
            e.run_id = run_id.map(str::to_string);
            e.agent = agent.map(str::to_string);
            e
        })
        .collect();
    append(data_dir, &entries).unwrap_or(0)
}

/// Records the problems of one team role (idempotent).
pub fn capture_team(
    data_dir: &Path,
    team_id: &str,
    role: &str,
    run_id: Option<&str>,
    agent: Option<&str>,
    text: &str,
) -> usize {
    let now = chat_core::now_ms();
    let entries: Vec<ProblemReport> = extract_problems(text)
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let mut e = ProblemReport::new(format!("team:{team_id}:{role}:{i}"), now, &t);
            e.team_id = Some(team_id.to_string());
            e.run_id = run_id.map(str::to_string);
            e.agent = agent.map(str::to_string);
            e
        })
        .collect();
    append(data_dir, &entries).unwrap_or(0)
}

/// A report sent by the calling agent itself (not from a delegated run's output).
pub fn capture_caller(data_dir: &Path, text: &str, run_id: Option<&str>) -> Option<ProblemReport> {
    let text = clean(text);
    if text.is_empty() {
        return None;
    }
    let now = chat_core::now_ms();
    let id = format!(
        "caller:{now}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    );
    let mut entry = ProblemReport::new(id, now, &text);
    entry.run_id = run_id.map(str::to_string);
    append(data_dir, std::slice::from_ref(&entry)).ok()?;
    Some(entry)
}

/// Reports tied to one run id.
pub fn for_run(data_dir: &Path, run_id: &str) -> Vec<ProblemReport> {
    load(data_dir)
        .into_iter()
        .filter(|e| e.run_id.as_deref() == Some(run_id))
        .collect()
}

/// Reports tied to one plan id.
pub fn for_plan(data_dir: &Path, plan_id: &str) -> Vec<ProblemReport> {
    load(data_dir)
        .into_iter()
        .filter(|e| e.plan_id.as_deref() == Some(plan_id))
        .collect()
}

/// Reports tied to one team run id.
pub fn for_team(data_dir: &Path, team_id: &str) -> Vec<ProblemReport> {
    load(data_dir)
        .into_iter()
        .filter(|e| e.team_id.as_deref() == Some(team_id))
        .collect()
}

/// Reports tied to any of `run_ids` (a plan's attempts or a team's roles, whose runs were captured
/// without knowing the plan/team id).
pub fn for_runs(data_dir: &Path, run_ids: &[String]) -> Vec<ProblemReport> {
    if run_ids.is_empty() {
        return Vec::new();
    }
    load(data_dir)
        .into_iter()
        .filter(|e| {
            e.run_id
                .as_ref()
                .is_some_and(|r| run_ids.iter().any(|id| id == r))
        })
        .collect()
}

/// `a` plus the entries of `b` whose id is not already in `a`.
pub fn merge(mut a: Vec<ProblemReport>, b: Vec<ProblemReport>) -> Vec<ProblemReport> {
    for e in b {
        if !a.iter().any(|x| x.id == e.id) {
            a.push(e);
        }
    }
    a
}

/// The newest `limit` entries, newest first.
pub fn recent(data_dir: &Path, limit: usize) -> Vec<ProblemReport> {
    let mut all = load(data_dir);
    all.reverse();
    all.truncate(limit);
    all
}

/// `{"problems": [...]}` for a tool/CLI response, or `None` when there is nothing to show.
pub fn as_json(entries: &[ProblemReport]) -> Option<serde_json::Value> {
    if entries.is_empty() {
        return None;
    }
    serde_json::to_value(entries).ok()
}

/// One line per report, for a text answer.
pub fn to_text(entries: &[ProblemReport]) -> String {
    let mut s = String::new();
    for e in entries {
        let who = e.agent.as_deref().unwrap_or("llamador");
        let id = e
            .run_id
            .as_deref()
            .or(e.plan_id.as_deref())
            .or(e.team_id.as_deref())
            .unwrap_or("-");
        s.push_str(&format!("- {} · {} · {}: {}\n", e.at, who, id, e.text));
    }
    s
}

/// `selachi-agent problems [--limit N] [--run ID] [--json]`: prints the stored reports. Returns the
/// process exit code. Mirrors `stats` (its own flags, read-only).
pub fn problems_cli(args: &[String]) -> i32 {
    let mut limit = DEFAULT_LIST;
    let mut run: Option<String> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--limit" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("falta el valor de --limit (número de informes)");
                    return 2;
                };
                match v.parse::<usize>() {
                    Ok(0) | Err(_) => {
                        eprintln!("--limit necesita un número mayor que 0, no `{v}`");
                        return 2;
                    }
                    Ok(n) => limit = n.min(MAX_ENTRIES),
                }
            }
            "--run" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    eprintln!("falta el valor de --run (id de la ejecución)");
                    return 2;
                };
                run = Some(v.clone());
            }
            "-h" | "--help" => {
                println!("uso: selachi-agent problems [--limit N] [--run ID] [--json]");
                println!("  --limit N   cuántos informes mostrar (por defecto {DEFAULT_LIST})");
                println!("  --run ID    solo los de esa ejecución");
                println!("  --json      salida JSON");
                return 0;
            }
            other => {
                eprintln!("argumento no reconocido: `{other}`");
                eprintln!("uso: selachi-agent problems [--limit N] [--run ID] [--json]");
                return 2;
            }
        }
        i += 1;
    }
    let data_dir = match store::paths::app_data_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("no se encuentra la carpeta de datos de Selachi: {e}");
            return 1;
        }
    };
    let mut entries = match &run {
        Some(id) => for_run(&data_dir, id),
        None => recent(&data_dir, limit),
    };
    if run.is_some() {
        entries.truncate(limit);
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".into())
        );
        return 0;
    }
    if entries.is_empty() {
        println!("Sin problemas del entorno registrados.");
        return 0;
    }
    print!("{}", to_text(&entries));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_is_read_when_present_and_only_then() {
        let text = "Informe\n\n## Problemas del entorno\n- Falta el archivo src/lib.rs.\n* La credencial de CI falla.\n- Falta el archivo src/lib.rs.\n\n## Otra cosa\n- nada\n";
        assert_eq!(
            extract_problems(text),
            ["Falta el archivo src/lib.rs.", "La credencial de CI falla."]
        );
        assert_eq!(
            extract_problems("## Problemas de entorno\n- uno\n").len(),
            1
        );
        assert_eq!(
            extract_problems("## Environment problems\n* in English\n").len(),
            1
        );
        assert!(extract_problems("Informe sin sección\n- no cuenta\n").is_empty());
    }

    #[test]
    fn an_empty_section_yields_nothing() {
        assert!(extract_problems("## Problemas del entorno\n").is_empty());
        assert!(extract_problems("## Problemas del entorno\n- nada\n").is_empty());
        assert!(extract_problems("## Problemas del entorno\nninguno.\n").is_empty());
    }

    #[test]
    fn a_paragraph_section_is_kept_as_one_report() {
        let text = "Reporte\n\n## Problemas del entorno\nEl archivo config.toml no existe y la herramienta falló sin decir por qué.\n";
        assert_eq!(
            extract_problems(text),
            ["El archivo config.toml no existe y la herramienta falló sin decir por qué."]
        );
    }

    #[test]
    fn reports_are_capped() {
        let mut text = String::from("## Problemas del entorno\n");
        for i in 0..20 {
            text.push_str(&format!("- problema {i}\n"));
        }
        text.push_str(&format!("- {}\n", "x".repeat(MAX_TEXT_CHARS * 2)));
        assert_eq!(extract_problems(&text).len(), MAX_PER_REPORT);
        assert_eq!(
            extract_problems(&format!(
                "## Problemas del entorno\n- {}\n",
                "y".repeat(MAX_TEXT_CHARS * 2)
            ))[0]
                .chars()
                .count(),
            MAX_TEXT_CHARS
        );
    }

    #[test]
    fn the_store_keeps_the_last_entries_and_does_not_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let text = "hola\n\n## Problemas del entorno\n- uno\n- dos\n";
        assert_eq!(capture_run(dir.path(), "7", Some("codex"), text), 2);
        // capturing the same output again adds nothing
        assert_eq!(capture_run(dir.path(), "7", Some("codex"), text), 0);
        let got = for_run(dir.path(), "7");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].text, "uno");
        assert_eq!(got[0].agent.as_deref(), Some("codex"));
        let path = store_path(dir.path());
        assert_eq!(
            path.to_string_lossy().replace('\\', "/"),
            format!(
                "{}/agent-runs/problems.jsonl",
                dir.path().to_string_lossy().replace('\\', "/")
            )
        );
        // the cap drops the oldest
        for i in 0..MAX_ENTRIES + 10 {
            capture_caller(dir.path(), &format!("aviso {i}"), None).unwrap();
        }
        assert_eq!(load(dir.path()).len(), MAX_ENTRIES);
    }

    #[test]
    fn reports_are_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "ghp_0123456789abcdef0123456789abcdef0123";
        let text = format!("## Problemas del entorno\n- falla con el token {secret}\n");
        capture_run(dir.path(), "9", Some("gemini"), &text);
        let got = for_run(dir.path(), "9");
        assert_eq!(got.len(), 1);
        assert!(!got[0].text.contains(secret), "{:?}", got[0].text);
    }

    #[test]
    fn plans_and_teams_are_filtered_by_their_ids() {
        let dir = tempfile::tempdir().unwrap();
        capture_plan(
            dir.path(),
            "p1",
            "api",
            Some("11"),
            Some("claude"),
            "## Problemas del entorno\n- falta docker\n",
        );
        capture_team(
            dir.path(),
            "team-1",
            "tester",
            Some("12"),
            Some("codex"),
            "## Problemas del entorno\n- sin red\n",
        );
        assert_eq!(for_plan(dir.path(), "p1").len(), 1);
        assert_eq!(for_plan(dir.path(), "p2").len(), 0);
        assert_eq!(for_team(dir.path(), "team-1").len(), 1);
        // a run captured on its own is found by run id, for a plan/team that only knows the run ids
        assert_eq!(for_runs(dir.path(), &["11".to_string()]).len(), 1);
        assert_eq!(for_runs(dir.path(), &[]).len(), 0);
        let merged = merge(
            for_plan(dir.path(), "p1"),
            for_runs(dir.path(), &["11".to_string()]),
        );
        assert_eq!(merged.len(), 1, "the same entry is not repeated");
        let all = recent(dir.path(), 10);
        assert_eq!(all.len(), 2);
        // newest first
        assert_eq!(all[0].team_id.as_deref(), Some("team-1"));
    }
}
