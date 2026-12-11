use super::validate::context_path_error;
use super::Profile;
use std::path::Path;

/// A context file as the dry run sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextFile {
    pub path: String,
    pub bytes: Option<u64>,
    /// Start of the content (the preview cuts long files; the harness attaches up to 200 KiB in total).
    pub preview: Option<String>,
}

/// Characters of each file the preview shows.
const PREVIEW_CHARS: usize = 1_200;

/// Reads the context files inside `project_root` (`None` bytes: missing or outside the project).
pub fn context_files(p: &Profile, project_root: Option<&Path>) -> Vec<ContextFile> {
    p.context_files
        .iter()
        .map(|f| {
            let path = project_root
                .filter(|_| context_path_error(f).is_none())
                .map(|r| r.join(f));
            let meta = path
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .filter(|m| m.is_file());
            let preview = meta.as_ref().and_then(|_| {
                let text = std::fs::read_to_string(path.as_ref()?).ok()?;
                let cut: String = text.chars().take(PREVIEW_CHARS).collect();
                Some(if text.chars().count() > PREVIEW_CHARS {
                    format!("{cut}\n[… recortado en la vista previa]")
                } else {
                    cut
                })
            });
            ContextFile {
                path: f.clone(),
                bytes: meta.map(|m| m.len()),
                preview,
            }
        })
        .collect()
}

/// Copy of `agent_harness::problems::instruction_block` (the optional problem-report request every
/// delegated prompt carries); the parity tests keep the two equal.
pub const PROBLEMS_BLOCK: &str = "=== PROBLEMAS DEL ENTORNO (opcional) ===\n\
     Si algo del entorno o de estas instrucciones te bloqueó o te confundió (falta un archivo, una \
     credencial que falla, una herramienta que falla sin dar error, instrucciones equivocadas), \
     añade al final de tu respuesta una sección `## Problemas del entorno` con viñetas cortas. \
     Es opcional: si no hubo nada, omítela.\n\
     === FIN PROBLEMAS DEL ENTORNO ===";

/// The prompt a run would send. **Same layout as `agent_harness::profiles::prepare::build_final_prompt`**
/// (delimited blocks: profile with the optional problem-report request, context files, output format,
/// advisory tool policy, task). Claude enforces the tool lists with command-line flags, so only the
/// other agents get the advisory block. Secrets are redacted. This crate does not depend on the
/// harness (it would pull the delegation engine into the settings UI), so the app crate keeps the two
/// equal with a parity test (`app_shell::profile_parity`): when the harness changes the layout, that test
/// fails until this follows.
pub fn final_prompt(p: &Profile, task: &str, files: &[ContextFile]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let instructions = match p.instructions.trim() {
        "" => PROBLEMS_BLOCK.to_string(),
        i => format!("{i}\n\n{PROBLEMS_BLOCK}"),
    };
    parts.push(format!(
        "=== SELACHI PROFILE: {} ===\n{}\n=== END SELACHI PROFILE ===",
        p.name.trim(),
        instructions
    ));
    for f in files {
        let body = match (&f.preview, f.bytes) {
            (Some(t), _) => t.trim_end().to_string(),
            (None, Some(b)) => format!("[{}]", human_bytes(b)),
            (None, None) => "[no existe o está fuera del proyecto]".to_string(),
        };
        parts.push(format!(
            "=== CONTEXT FILE: {} ===\n{body}\n=== END CONTEXT FILE ===",
            f.path
        ));
    }
    let output = match p.output_format.as_str() {
        "json" => Some(match p.output_schema.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(s) => format!(
                "Reply with ONLY one JSON document: no prose before or after it and no code fences. \
                 It must be valid against this JSON Schema:\n[contenido de {s}]"
            ),
            None => "Reply with ONLY one valid JSON document: no prose before or after it and no code fences."
                .to_string(),
        }),
        "diff" => Some(
            "Reply with ONLY a unified diff (git format, with `diff --git` headers) of every change you \
             propose, and nothing else."
                .to_string(),
        ),
        _ => None,
    };
    if let Some(o) = output {
        parts.push(format!(
            "=== OUTPUT FORMAT ===\n{o}\n=== END OUTPUT FORMAT ==="
        ));
    }
    if p.agent != "claude" && (!p.allowed_tools.is_empty() || !p.denied_tools.is_empty()) {
        let mut s = String::from("Advisory only: the runtime does not enforce this list.");
        if !p.allowed_tools.is_empty() {
            s.push_str(&format!(
                " Prefer these tools: {}.",
                p.allowed_tools.join(", ")
            ));
        }
        if !p.denied_tools.is_empty() {
            s.push_str(&format!(" Avoid: {}.", p.denied_tools.join(", ")));
        }
        parts.push(format!(
            "=== TOOL POLICY (advisory) ===\n{s}\n=== END TOOL POLICY ==="
        ));
    }
    // The task goes through exactly as given, like the harness (which does not trim it either).
    parts.push(format!("=== TASK ===\n{task}"));
    store::redact(&parts.join("\n\n")).text
}

fn human_bytes(b: u64) -> String {
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{:.1} KB", b as f64 / 1024.0).replace('.', ",")
    } else {
        format!("{:.1} MB", b as f64 / 1_048_576.0).replace('.', ",")
    }
}

// ---------------------------------------------------------------------------------------------
// Starter templates
// ---------------------------------------------------------------------------------------------

/// The starter profiles. Writing them is always an explicit action of the user.
pub fn templates() -> Vec<Profile> {
    vec![
        Profile {
            name: "Revisor de seguridad".into(),
            description: "Busca vulnerabilidades y malas prácticas sin tocar el código.".into(),
            agent: "claude".into(),
            effort: Some("high".into()),
            permission: "read-only".into(),
            timeout: Some(900),
            instructions: "Eres un revisor de seguridad. Revisa el código indicado buscando inyecciones, \
                manejo inseguro de secretos, validación ausente y dependencias vulnerables. \
                Clasifica cada hallazgo por severidad, cita archivo y línea y propone el arreglo. \
                No modifiques nada."
                .into(),
            denied_tools: vec!["Bash".into(), "Edit".into(), "Write".into()],
            ..Profile::default()
        },
        Profile {
            name: "Tests".into(),
            description: "Escribe y ejecuta pruebas para el cambio indicado.".into(),
            agent: "codex".into(),
            permission: "accept-edits".into(),
            worktree: true,
            timeout: Some(1200),
            instructions: "Escribe pruebas para el comportamiento descrito, siguiendo el estilo de las \
                pruebas existentes. Ejecútalas y corrige solo las pruebas, no el código de producción. \
                Resume qué cubren y qué quedó sin cubrir."
                .into(),
            ..Profile::default()
        },
        Profile {
            name: "Docs".into(),
            description: "Redacta o actualiza documentación a partir del código.".into(),
            agent: "gemini".into(),
            permission: "accept-edits".into(),
            worktree: true,
            timeout: Some(900),
            instructions: "Escribe documentación clara y breve a partir del código: qué hace, cómo se usa \
                y un ejemplo. Respeta el idioma y el formato de los documentos existentes. No cambies código."
                .into(),
            output_format: "diff".into(),
            ..Profile::default()
        },
        Profile {
            name: "Investigador".into(),
            description: "Explora el repositorio y responde con evidencia, sin cambios.".into(),
            agent: "claude".into(),
            effort: Some("medium".into()),
            permission: "read-only".into(),
            timeout: Some(600),
            instructions: "Investiga la pregunta explorando el repositorio. Responde con hallazgos \
                concretos: archivo, línea y una frase de por qué importa. Si no encuentras evidencia, dilo."
                .into(),
            ..Profile::default()
        },
    ]
}
