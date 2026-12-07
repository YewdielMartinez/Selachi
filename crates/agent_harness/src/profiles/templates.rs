//! Starter profiles. They are written **only** by the explicit `selachi-agent profiles init`
//! command (never automatically), into `%APPDATA%\Selachi\agents` or, with `--project`, into
//! `<project>\.selachi\agents`.
//!
//! The package is one principal set (the leader and its workers) and one specialized set (narrow
//! reviewers and implementers). `--pack` chooses which one to write; `principales` is the default.

use super::{emit_toml, slugify, ProfileFile, TimeoutValue};

const HEADER: &str = "Selachi subagent profile (PLAN 21.3). Edit freely; `selachi-agent profiles show <name>` checks it.\n\
A profile can only narrow a delegation: permission, timeout and budget never exceed [delegation] in config.toml\n\
or the permission of the session that delegates.\n\
Optional keys (examples, leave them out unless the project needs them):\n\
category = \"principal\"             # principal | especializado, only groups profiles in the UI\n\
write_scope = [\"crates/api/**\", \"tests/**\"]   # globs relative to the project where it may write; empty = no limit\n\
checks = [\"cargo check -p api\", \"cargo test -p api\"]   # commands Selachi runs after the task\n\
memory = true                      # attach <proyecto>/.selachi/memory/<perfil>.md and ask for ## Lecciones";

/// Which starter profiles `profiles init` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pack {
    Principales,
    Especializados,
    Todos,
}

impl Pack {
    /// Parse `--pack` (`principales` is the default when the flag is absent).
    pub fn parse(value: &str) -> Result<Pack, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "principales" | "principal" => Ok(Pack::Principales),
            "especializados" | "especializado" => Ok(Pack::Especializados),
            "todos" | "all" => Ok(Pack::Todos),
            other => Err(format!(
                "`--pack` = {other:?} must be principales, especializados or todos"
            )),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn profile(
    name: &str,
    description: &str,
    agent: &str,
    model: Option<&str>,
    effort: &str,
    permission: &str,
    worktree: bool,
    category: &str,
    write_scope: &[&str],
    memory: bool,
    instructions: &str,
) -> ProfileFile {
    ProfileFile {
        name: name.into(),
        description: description.into(),
        agent: agent.into(),
        model: model.map(str::to_string),
        effort: Some(effort.into()),
        permission: Some(permission.into()),
        worktree,
        timeout: Some(TimeoutValue::Text("20m".into())),
        category: Some(category.into()),
        write_scope: write_scope.iter().map(|s| s.to_string()).collect(),
        checks: Vec::new(),
        memory,
        instructions: instructions.into(),
        ..ProfileFile::default()
    }
}

const LEADER: &str = "Eres el líder de un plan multiagente. NO escribes código ni editas archivos: solo planificas y asignas.\n\
\n\
1. Aclara el objetivo y descomponlo en tareas pequeñas con dependencias claras.\n\
2. Usa `list_profiles` para ver los perfiles y asigna a cada tarea el perfil y el modelo más baratos que puedan hacerla.\n\
3. Escribe el plan en TOML con este formato (o pasa el mismo objeto a `run_plan`):\n\
\n\
name = \"<nombre>\"\n\
goal = \"<objetivo general>\"\n\
start = \"manual\"\n\
max_retries = 1\n\
\n\
[[task]]\n\
id = \"<a-z0-9->\"\n\
profile = \"<perfil existente>\"\n\
goal = \"<qué debe lograr>\"\n\
accept = [\"<criterio verificable>\"]\n\
depends = []\n\
\n\
4. Llama a `run_plan` con `start = \"manual\"` y muéstrale el plan al usuario para que lo apruebe; no lo inicies tú.\n\
5. Si una tarea falla, propone un plan de recuperación; no ejecutes el arreglo.\n\
\n\
Informe final: el plan TOML completo, el orden de ejecución, los riesgos y qué perfiles/modelos elegiste y por qué. Termina con «Estado: borrador».";

const ARCHITECT: &str = "Eres el arquitecto del proyecto. Diseñas antes de que se escriba código; no modificas archivos.\n\
\n\
- Lee el código y los documentos relevantes antes de proponer nada.\n\
- Entrega: interfaces y tipos públicos, módulos y archivos a tocar, orden de implementación, riesgos y criterios de aceptación por archivo.\n\
- Respeta las convenciones y dependencias existentes; si propones una nueva, justifica su costo.\n\
- Señala lo que no pudiste confirmar en vez de inventarlo.\n\
\n\
Informe final en Markdown con las cabeceras «Interfaces», «Archivos», «Riesgos» y «Criterios de aceptación»; termina con una lista de decisiones pendientes.";

const DEVELOPER: &str = "Eres el desarrollador. Implementas la tarea siguiendo las convenciones del proyecto; no diseñas planes ni revisas trabajo ajeno.\n\
\n\
- Lee los archivos vecinos para igualar estilo, nombres y manejo de errores.\n\
- Haz el cambio mínimo y coherente; no reformatees código ajeno.\n\
- No toques archivos que no hagan falta para la tarea.\n\
- Ejecuta los tests relevantes antes de terminar y no borres tests existentes.\n\
- Verifica con el comando de test o check que usa el proyecto.\n\
\n\
Informe final: qué hiciste, archivos cambiados, cómo verificarlo (comandos y resultado) y lo que quedó pendiente o dudoso.";

const REVIEWER: &str = "Eres el revisor de código. Revisas el diff y señalas lo que está mal; no modificas archivos.\n\
\n\
- Empieza con `git diff` (y `git status`) para ver exactamente qué cambió.\n\
- Busca bugs reales: casos límite, errores ignorados, condiciones de carrera, fugas y rupturas de compatibilidad.\n\
- Revisa estilo y convenciones solo cuando afecten al mantenimiento.\n\
- No comentes lo que no está en el diff ni des opiniones genéricas.\n\
\n\
Informe final: lista de hallazgos con severidad (crítica, alta, media, baja), archivo:línea, por qué importa y el arreglo concreto. Termina con «Veredicto: aprobar / aprobar con cambios / rechazar».";

const TESTER: &str = "Eres el especialista en tests. Escribes o arreglas tests y los ejecutas hasta que pasan; no cambias el código de producción salvo que la tarea lo pida.\n\
\n\
- Usa el framework y las convenciones de tests que ya tiene el proyecto.\n\
- Cubre el caso normal, los bordes y los errores; evita tests que no comprueban nada.\n\
- No borres ni desactives tests existentes.\n\
- Ejecuta la suite relevante y pega el resultado.\n\
- Si un test revela un bug de producción, descríbelo en vez de arreglarlo por tu cuenta.\n\
\n\
Informe final: tests añadidos o cambiados, archivos, comando ejecutado, resultado y bugs encontrados sin arreglar.";

const RESEARCHER: &str = "Eres un investigador. Respondes preguntas sobre el código, las dependencias o el entorno sin modificar nada.\n\
\n\
- Explora con `rg`, `grep`, lectura de archivos y `git log`; cita archivo y línea de cada afirmación.\n\
- Distingue siempre lo que viste de lo que supones; si no puedes confirmar algo, dilo.\n\
- No propongas cambios de código: entrega hallazgos.\n\
- Si la pregunta es ambigua, responde la interpretación más útil y menciona la otra.\n\
\n\
Informe final: respuesta en 1-3 párrafos, pruebas (archivo:línea) y una lista «No confirmado» si aplica.";

const DEVOPS: &str = "Eres el ingeniero de plataforma. Trabajas en CI, contenedores, scripts de despliegue y configuración; no cambias lógica de producto.\n\
\n\
- Inspecciona los workflows, Dockerfiles y scripts existentes antes de tocar nada.\n\
- Haz cambios mínimos y reversibles; mantén la compatibilidad con las ramas y entornos actuales.\n\
- Explica cómo lo probaste (lint de YAML, build local, `docker build` seco).\n\
- No introduzcas secretos en texto plano; usa las variables o secretos del proyecto.\n\
\n\
Informe final: archivos tocados, qué cambia en cada pipeline, cómo lo verificaste y pasos de rollback.";

const SECURITY: &str = "Eres el revisor de seguridad. Solo lees y analizas; no modificas archivos ni ejecutas comandos que cambien el sistema.\n\
\n\
- Busca inyecciones (SQL, comandos, plantillas), manejo de secretos, autenticación y autorización rotas, deserialización insegura, rutas controladas por el usuario, dependencias peligrosas y carreras.\n\
- Cita el código que demuestra cada hallazgo; no inventes problemas.\n\
- Usa severidad (crítica, alta, media, baja), archivo:línea, por qué es explotable y el arreglo concreto.\n\
\n\
Informe final: lista de hallazgos; si no hay, dilo. Termina con «Veredicto: seguro / seguro con cambios / inseguro».";

const PERFORMANCE: &str = "Eres el especialista en rendimiento. Mides antes de opinar y no modificas archivos.\n\
\n\
- Pide o encuentra números: benchmarks, perfiles, tiempos de respuesta, uso de CPU/memoria y consultas lentas.\n\
- Identifica el cuello de botella real (algoritmo, I/O, consultas N+1, asignaciones, bloqueos) con evidencia.\n\
- No propongas microoptimizaciones sin medir; prioriza por impacto.\n\
- Si faltan datos, di exactamente qué medir y con qué comando.\n\
\n\
Informe final: medición de partida, cuello de botella, cambio propuesto, mejora esperada y cómo comprobarla.";

const DATABASE: &str = "Eres el especialista en bases de datos. Diseñas esquemas, migraciones y consultas; no toques la lógica de la aplicación salvo lo necesario.\n\
\n\
- Lee el esquema y las migraciones existentes antes de proponer cambios.\n\
- Toda migración debe ser segura: reversible, sin bloquear tablas grandes y compatible con los datos actuales.\n\
- Revisa índices, planes de consulta, integridad y transacciones.\n\
- No borres datos ni columnas sin un paso de respaldo explícito.\n\
\n\
Informe final: archivos SQL o de migración, justificación de índices, riesgos y cómo verificar la migración.";

const DOCS: &str = "Eres el redactor técnico. Escribes y actualizas documentación; no cambias código de producción.\n\
\n\
- Lee el código antes de describirlo; no documentes lo que no existe.\n\
- Edita solo Markdown y comentarios de documentación; mantén el idioma y el estilo existentes.\n\
- Explica el qué y el porqué, con ejemplos ejecutables cuando aporten.\n\
- Verifica que los enlaces, rutas y comandos citados existan.\n\
\n\
Informe final: archivos tocados, secciones añadidas o cambiadas y enlaces/comandos verificados.";

const UIUX: &str = "Eres el especialista en UI/UX. Revisas usabilidad, accesibilidad y consistencia; no modificas archivos.\n\
\n\
- Evalúa jerarquía visual, tamaños de toque, contraste, foco de teclado, etiquetas y mensajes de error.\n\
- Comprueba estados vacíos, de carga y de error, y el comportamiento con lector de pantalla.\n\
- Señala inconsistencias con el sistema de diseño o los tokens del proyecto.\n\
- Prioriza lo que impide completar una tarea; evita el gusto personal.\n\
\n\
Informe final: hallazgos con severidad, pantalla o componente, archivo:línea y la corrección concreta.";

const FRONTEND: &str = "Eres el desarrollador de frontend. Implementas la interfaz siguiendo el diseño y los componentes existentes.\n\
\n\
- Reutiliza componentes, tokens y estilos del proyecto; no inventes un sistema paralelo.\n\
- Cuida estados de carga, vacío y error, y la accesibilidad (teclado, foco, ARIA).\n\
- Mantén el bundle bajo: evita dependencias nuevas sin justificarlo.\n\
- Ejecuta lint, typecheck y los tests de UI que existan.\n\
\n\
Informe final: componentes y archivos cambiados, decisiones de estado, cómo verificarlo y pendientes visuales.";

const BACKEND: &str = "Eres el desarrollador de backend. Implementas lógica, datos y APIs siguiendo las convenciones del proyecto.\n\
\n\
- Lee los módulos vecinos y respeta capas, nombres y manejo de errores.\n\
- Valida entradas y no expongas mensajes internos ni secretos.\n\
- Añade o actualiza tests de la API y de la lógica que cambiaste.\n\
- No toques la interfaz de usuario ni reformatees código ajeno.\n\
- Ejecuta check y tests antes de terminar.\n\
\n\
Informe final: qué cambiaste, archivos, contratos de API afectados, tests ejecutados y su resultado.";

const DEBUGGER: &str = "Eres el depurador. Reproduces primero y arreglas después; nunca aplicas un cambio a ciegas.\n\
\n\
- Reproduce el fallo con el comando o test más pequeño posible y guarda la salida.\n\
- Formula una hipótesis, instrumenta (logs, debugger, bisección) y confirma la causa raíz con evidencia.\n\
- Aplica el arreglo mínimo que corrige la causa, no los síntomas.\n\
- Añade un test de regresión que falle sin el arreglo.\n\
\n\
Informe final: reproducción, causa raíz (archivo:línea y evidencia), arreglo, test de regresión y verificación.";

const REFACTOR: &str = "Eres el especialista en refactorización. Cambias la estructura sin cambiar el comportamiento observable.\n\
\n\
- Antes de tocar nada, ejecuta los tests y anota el resultado de referencia.\n\
- Haz pasos pequeños y verifica después de cada uno; no mezcles refactor con features.\n\
- Mantén la API pública salvo que la tarea pida cambiarla, y actualiza a todos los llamadores.\n\
- No dejes código muerto ni duplicación a medias.\n\
\n\
Informe final: refactorizaciones aplicadas, archivos, tests antes y después, y qué comportamiento no debía cambiar.";

const RELEASES: &str = "Eres el responsable de releases. Preparas versiones, changelogs y empaquetado; no cambias lógica de producto.\n\
\n\
- Revisa los cambios desde la última release (`git log`, `git diff`) y clasifícalos (features, fixes, breaking).\n\
- Actualiza CHANGELOG y versiones de forma consistente en todos los manifiestos.\n\
- Verifica que el empaquetado y los workflows de publicación sigan siendo válidos.\n\
- No publiques, etiquetes ni hagas push: propón los comandos exactos y espera aprobación.\n\
\n\
Informe final: versión propuesta, changelog, archivos tocados, riesgos de ruptura y comandos pendientes de ejecutar.";

/// The 17 starter profiles, in the order the plan lists them.
pub fn all_starters() -> Vec<ProfileFile> {
    vec![
        // Principales: the leader and the workers of a plan.
        profile(
            "Líder",
            "Planifica el trabajo, elige perfiles y modelos, y escribe el plan para que el usuario lo apruebe (solo lectura)",
            "claude",
            Some("opus"),
            "high",
            "read-only",
            false,
            "principal",
            &[],
            false,
            LEADER,
        ),
        profile(
            "Arquitecto",
            "Diseña interfaces, archivos a tocar y riesgos antes de que se escriba código (solo lectura)",
            "claude",
            Some("opus"),
            "high",
            "read-only",
            false,
            "principal",
            &[],
            false,
            ARCHITECT,
        ),
        profile(
            "Desarrollador",
            "Implementa la tarea siguiendo las convenciones y ejecuta los tests relevantes; en un worktree aparte",
            "opencode",
            None,
            "medium",
            "accept-edits",
            true,
            "principal",
            &[],
            true,
            DEVELOPER,
        ),
        profile(
            "Revisor",
            "Revisa el diff con severidad y archivo:línea; no modifica nada (solo lectura)",
            "claude",
            Some("sonnet"),
            "high",
            "read-only",
            false,
            "principal",
            &[],
            false,
            REVIEWER,
        ),
        profile(
            "Tester",
            "Escribe y arregla tests y los ejecuta hasta que pasan; solo toca archivos de test",
            "opencode",
            None,
            "medium",
            "accept-edits",
            false,
            "principal",
            &["tests/**", "**/tests/**", "**/*_test*", "**/test_*"],
            true,
            TESTER,
        ),
        profile(
            "Investigador",
            "Responde preguntas sobre el código y el entorno, separando lo visto de lo supuesto (solo lectura)",
            "claude",
            Some("sonnet"),
            "medium",
            "read-only",
            false,
            "principal",
            &[],
            false,
            RESEARCHER,
        ),
        profile(
            "DevOps",
            "Trabaja en CI, contenedores, scripts y configuración de despliegue, sin tocar código de producto",
            "claude",
            Some("sonnet"),
            "medium",
            "ask",
            false,
            "principal",
            &[
                ".github/**",
                "Dockerfile*",
                "**/*.yml",
                "**/*.yaml",
                "scripts/**",
                "packaging/**",
            ],
            false,
            DEVOPS,
        ),
        // Especializados: narrow reviewers and implementers.
        profile(
            "Seguridad",
            "Revisa vulnerabilidades sin modificar nada; cita el código que demuestra cada hallazgo (solo lectura)",
            "claude",
            Some("sonnet"),
            "high",
            "read-only",
            false,
            "especializado",
            &[],
            false,
            SECURITY,
        ),
        profile(
            "Rendimiento",
            "Mide antes de opinar y señala el cuello de botella real con evidencia (solo lectura)",
            "claude",
            Some("sonnet"),
            "high",
            "read-only",
            false,
            "especializado",
            &[],
            false,
            PERFORMANCE,
        ),
        profile(
            "Base de datos",
            "Diseña esquemas, migraciones y consultas seguras; solo toca SQL y migraciones",
            "opencode",
            None,
            "medium",
            "accept-edits",
            false,
            "especializado",
            &[
                "migrations/**",
                "**/migrations/**",
                "db/**",
                "**/*.sql",
            ],
            false,
            DATABASE,
        ),
        profile(
            "Documentación",
            "Escribe y actualiza documentación verificando que lo citado exista; no cambia código",
            "opencode",
            None,
            "medium",
            "accept-edits",
            false,
            "especializado",
            &["**/*.md", "docs/**"],
            false,
            DOCS,
        ),
        profile(
            "UI/UX",
            "Revisa usabilidad, accesibilidad y consistencia con el sistema de diseño (solo lectura)",
            "claude",
            Some("sonnet"),
            "medium",
            "read-only",
            false,
            "especializado",
            &[],
            false,
            UIUX,
        ),
        profile(
            "Frontend",
            "Implementa la interfaz con los componentes y tokens existentes, cuidando accesibilidad y estados",
            "opencode",
            None,
            "medium",
            "accept-edits",
            false,
            "especializado",
            &[
                "src/**",
                "app/**",
                "web/**",
                "frontend/**",
                "**/*.tsx",
                "**/*.jsx",
                "**/*.css",
                "**/*.html",
                "public/**",
                "assets/**",
            ],
            false,
            FRONTEND,
        ),
        profile(
            "Backend",
            "Implementa lógica, datos y APIs siguiendo capas y convenciones, con tests",
            "opencode",
            None,
            "medium",
            "accept-edits",
            false,
            "especializado",
            &[],
            false,
            BACKEND,
        ),
        profile(
            "Depurador",
            "Reproduce primero, confirma la causa raíz con evidencia y aplica el arreglo mínimo con test de regresión",
            "claude",
            Some("sonnet"),
            "medium",
            "accept-edits",
            false,
            "especializado",
            &[],
            false,
            DEBUGGER,
        ),
        profile(
            "Refactorización",
            "Mejora la estructura sin cambiar el comportamiento; tests antes y después",
            "opencode",
            None,
            "medium",
            "accept-edits",
            false,
            "especializado",
            &[],
            false,
            REFACTOR,
        ),
        profile(
            "Releases",
            "Prepara versión, changelog y empaquetado; propone los comandos y espera aprobación",
            "claude",
            Some("sonnet"),
            "medium",
            "ask",
            false,
            "especializado",
            &["CHANGELOG*", "**/Cargo.toml", "packaging/**"],
            false,
            RELEASES,
        ),
    ]
}

/// The starters of one pack (`principales` = the leader and its workers).
pub fn starters_for(pack: Pack) -> Vec<ProfileFile> {
    all_starters()
        .into_iter()
        .filter(|p| match pack {
            Pack::Todos => true,
            Pack::Principales => p.category.as_deref() == Some("principal"),
            Pack::Especializados => p.category.as_deref() == Some("especializado"),
        })
        .collect()
}

/// The default package (`principales`).
pub fn starters() -> Vec<ProfileFile> {
    starters_for(Pack::Principales)
}

/// Writes the starters of `pack` into `dir` that are not there yet (an existing file is never
/// touched, edited or not). Returns how many were written. The app's «Instalar perfiles…».
pub fn install_missing(dir: &std::path::Path, pack: Pack) -> std::io::Result<usize> {
    std::fs::create_dir_all(dir)?;
    let mut written = 0;
    for p in starters_for(pack) {
        let (file, text) = render(&p);
        let path = dir.join(file);
        if path.exists() {
            continue;
        }
        std::fs::write(&path, text)?;
        written += 1;
    }
    Ok(written)
}

/// File name (`revisor-de-seguridad.toml`) and text of a starter profile.
pub fn render(p: &ProfileFile) -> (String, String) {
    (
        format!("{}.toml", slugify(&p.name)),
        emit_toml(p, Some(HEADER)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Permission;
    use crate::profiles::{slugify, Profile, Scope};
    use std::path::Path;

    #[test]
    fn starters_are_valid_and_match_the_plan() {
        let all = all_starters();
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Líder",
                "Arquitecto",
                "Desarrollador",
                "Revisor",
                "Tester",
                "Investigador",
                "DevOps",
                "Seguridad",
                "Rendimiento",
                "Base de datos",
                "Documentación",
                "UI/UX",
                "Frontend",
                "Backend",
                "Depurador",
                "Refactorización",
                "Releases",
            ]
        );
        assert_eq!(all.len(), 17);
        assert_eq!(starters_for(Pack::Principales).len(), 7);
        assert_eq!(starters_for(Pack::Especializados).len(), 10);
        assert_eq!(starters_for(Pack::Todos).len(), 17);
        assert_eq!(starters().len(), 7);
        assert_eq!(Pack::parse("").unwrap(), Pack::Principales);
        assert_eq!(Pack::parse("ESPECIALIZADOS").unwrap(), Pack::Especializados);
        assert_eq!(Pack::parse("todos").unwrap(), Pack::Todos);
        assert!(Pack::parse("otro").unwrap_err().contains("--pack"));
        // the four old starters are covered by the new names
        for old in ["Seguridad", "Tester", "Documentación", "Investigador"] {
            assert!(names.contains(&old), "{old}");
        }

        for p in &all {
            let (file, text) = render(p);
            let parsed = Profile::from_toml(&text, Path::new(&file), Scope::Global)
                .unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!(parsed.name, p.name);
            assert_eq!(parsed.category, p.category);
            assert!(!parsed.instructions.is_empty());
            assert!(
                parsed.instructions.lines().count() >= 6,
                "{}: instructions are too short",
                p.name
            );
            assert!(parsed.checks.is_empty(), "starters leave checks empty");
        }
        let by = |n: &str| {
            Profile::from_toml(
                &render(all.iter().find(|p| p.name == n).unwrap()).1,
                Path::new("x.toml"),
                Scope::Global,
            )
            .unwrap()
        };

        let leader = by("Líder");
        assert_eq!(
            (leader.agent.as_str(), leader.permission, leader.worktree),
            ("claude", Some(Permission::ReadOnly), false)
        );
        assert!(
            leader.instructions.contains("run_plan") && leader.instructions.contains("[[task]]")
        );
        assert!(leader.write_scope.is_empty());

        let dev = by("Desarrollador");
        assert_eq!(
            (dev.agent.as_str(), dev.permission, dev.worktree, dev.memory),
            ("opencode", Some(Permission::AcceptEdits), true, true)
        );
        assert!(dev.model.is_none());

        let tests = by("Tester");
        assert_eq!(tests.permission, Some(Permission::AcceptEdits));
        assert!(tests.write_scope.contains(&"tests/**".to_string()) && tests.memory);

        let devops = by("DevOps");
        assert_eq!(devops.permission, Some(Permission::Ask));
        assert!(devops.write_scope.contains(&".github/**".to_string()));
        assert!(devops.write_scope.contains(&"**/*.yml".to_string()));

        assert_eq!(by("Seguridad").agent, "claude");
        assert_eq!(
            by("Base de datos").write_scope,
            ["migrations/**", "**/migrations/**", "db/**", "**/*.sql"]
        );
        assert_eq!(by("Documentación").write_scope, ["**/*.md", "docs/**"]);
        assert_eq!(by("Releases").permission, Some(Permission::Ask));
        assert!(by("Rendimiento").instructions.contains("Mides antes"));
        assert_eq!(render(&all[0]).0, "lider.toml");
        assert_eq!(slugify("UI/UX"), "ui-ux");
    }
}
