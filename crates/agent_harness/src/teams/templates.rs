//! Starter roles and teams. They are written **only** by the explicit `selachi-agent team init`
//! command (or the editor's "Plantillas" button), never automatically: they are examples the user
//! edits or deletes, not a fixed set.

use super::{emit_role_toml, emit_team_toml, slugify, RoleFile, TeamFile};
use crate::profiles::TimeoutValue;

const ROLE_HEADER: &str = "Selachi team role (ola 11). Edit freely; `selachi-agent team show <team>` checks it.\n\
A role can only narrow what its profile, [delegation] in config.toml and the calling session allow.\n\
A role works best as a clear focus: what to look at and why. Teams pay off for independent reviews\n\
(for example security); for ordinary work one agent with its skills usually costs less.";
const TEAM_HEADER: &str = "Selachi team (ola 11). `selachi-agent team run \"<team>\" \"<task>\"` sends the task to each role.\n\
Teams are best for independent reviews (for example security); for ordinary work one agent with its\n\
skills usually costs less.";

fn role(
    name: &str,
    label: &str,
    description: &str,
    focus: &str,
    output: &str,
    when: &[&str],
    edits: bool,
) -> RoleFile {
    RoleFile {
        name: name.into(),
        role: label.into(),
        description: description.into(),
        focus: focus.into(),
        output: output.into(),
        when: when.iter().map(|w| w.to_string()).collect(),
        agent: Some("claude".into()),
        effort: Some(if edits { "medium" } else { "high" }.into()),
        permission: Some(if edits { "accept-edits" } else { "read-only" }.into()),
        worktree: edits.then_some(true),
        timeout: Some(TimeoutValue::Text("20m".into())),
        ..RoleFile::default()
    }
}

const FINDINGS: &str = "Informe en Markdown: una lista de hallazgos, cada uno con severidad (crítica, alta, media, baja), \
archivo y línea, por qué importa y un parche o paso concreto propuesto. Si no hay hallazgos, dilo. Termina con una línea \
«Veredicto: aprobar / aprobar con cambios / rechazar».";

/// The five starter roles (the user's examples: tester, backend, frontend, ciberseguridad, buenas prácticas).
pub fn starter_roles() -> Vec<RoleFile> {
    vec![
        role(
            "tester",
            "Tester",
            "Busca pruebas que faltan o son frágiles",
            "Revisa las pruebas del cambio: rutas sin cubrir, casos límite que faltan y pruebas frágiles \
             o vacías dejan pasar regresiones. Propón las pruebas concretas que añadirías, para que se \
             puedan ejecutar tal cual; no modifiques archivos.",
            FINDINGS,
            &[],
            false,
        ),
        role(
            "backend",
            "Backend",
            "Implementa el cambio en el servidor y la lógica, en un worktree propio",
            "Implementa la tarea en la lógica, los datos y las APIs del proyecto siguiendo sus \
             convenciones, para que el cambio funcione en el servidor. Ejecuta las pruebas relevantes y \
             deja la interfaz de usuario al rol de frontend.",
            "Resumen de lo que cambiaste (archivos y por qué), el resultado de las pruebas y lo que dejaste pendiente.",
            &["**/*.rs", "**/*.cs", "**/*.py", "**/*.go", "**/*.java", "**/*.sql"],
            true,
        ),
        role(
            "frontend",
            "Frontend",
            "Revisa o implementa la interfaz de usuario",
            "Revisa o implementa la interfaz —componentes, estados, accesibilidad, rendimiento de \
             renderizado y coherencia con el diseño existente— para que el cambio se vea y se use bien. \
             Si solo revisas, no modifiques archivos.",
            FINDINGS,
            &["**/*.tsx", "**/*.jsx", "**/*.ts", "**/*.css", "**/*.html", "**/*.vue", "**/*.svelte"],
            false,
        ),
        role(
            "ciberseguridad",
            "Ciberseguridad",
            "Busca vulnerabilidades, sin modificar nada",
            "Busca vulnerabilidades en el cambio —inyecciones, manejo de secretos, autenticación y \
             autorización rotas, deserialización insegura, rutas de archivo controladas por el usuario, \
             dependencias peligrosas y condiciones de carrera— y cita el código que demuestra cada una \
             para que se pueda comprobar. No inventes problemas ni modifiques archivos.",
            FINDINGS,
            &[],
            false,
        ),
        role(
            "buenas-practicas",
            "Buenas prácticas",
            "Revisa claridad, estructura y mantenimiento",
            "Revisa claridad, estructura y mantenimiento —nombres, tamaño de las funciones, duplicación, \
             manejo de errores, documentación y coherencia con las convenciones del proyecto— y prioriza \
             lo que dificultará el mantenimiento; ignora el gusto personal.",
            FINDINGS,
            &[],
            false,
        ),
    ]
}

fn team(name: &str, description: &str, mode: &str, roles: &[&str]) -> TeamFile {
    TeamFile {
        name: name.into(),
        description: description.into(),
        mode: mode.into(),
        roles: roles.iter().map(|r| r.to_string()).collect(),
        max_concurrent: Some(3),
        ..TeamFile::default()
    }
}

/// The starter teams, one per mode.
pub fn starter_teams() -> Vec<TeamFile> {
    vec![
        team(
            "Revisión en paralelo",
            "La misma tarea a cada especialista a la vez; cada uno responde desde su rol",
            "broadcast",
            &["tester", "ciberseguridad", "buenas-practicas", "frontend"],
        ),
        TeamFile {
            executor: Some("backend".into()),
            ..team(
                "Cambio con revisión",
                "Backend hace el cambio en su worktree; tester, seguridad y buenas prácticas revisan su diff",
                "review",
                &["backend", "tester", "ciberseguridad", "buenas-practicas"],
            )
        },
        TeamFile {
            synthesizer: Some("buenas-practicas".into()),
            ..team(
                "Equipo con síntesis",
                "Todos opinan en paralelo y buenas prácticas junta los informes: conflictos, prioridades y qué aplicar",
                "synthesis",
                &["tester", "ciberseguridad", "frontend", "buenas-practicas"],
            )
        },
    ]
}

/// File name (`ciberseguridad.toml`) and text of a starter role.
pub fn render_role(r: &RoleFile) -> (String, String) {
    (
        format!("{}.toml", slugify(&r.name)),
        emit_role_toml(r, Some(ROLE_HEADER)),
    )
}

/// File name and text of a starter team.
pub fn render_team(t: &TeamFile) -> (String, String) {
    (
        format!("{}.toml", slugify(&t.name)),
        emit_team_toml(t, Some(TEAM_HEADER)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Permission;
    use crate::teams::{resolve, Mode, Role, Scope, Team};
    use std::path::Path;

    #[test]
    fn starters_are_valid_and_resolve() {
        let roles: Vec<Role> = starter_roles()
            .iter()
            .map(|r| {
                let (file, text) = render_role(r);
                Role::from_toml(&text, Path::new(&file), Scope::Global)
                    .unwrap_or_else(|e| panic!("{file}: {e}"))
            })
            .collect();
        assert_eq!(
            roles.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            [
                "tester",
                "backend",
                "frontend",
                "ciberseguridad",
                "buenas-practicas"
            ]
        );
        let backend = roles.iter().find(|r| r.name == "backend").unwrap();
        assert_eq!(backend.permission, Some(Permission::AcceptEdits));
        assert_eq!(backend.worktree, Some(true));
        // the reviewers never edit
        for n in ["tester", "ciberseguridad", "buenas-practicas", "frontend"] {
            let r = roles.iter().find(|r| r.name == n).unwrap();
            assert_eq!(r.permission, Some(Permission::ReadOnly), "{n}");
        }
        let modes: Vec<Mode> = starter_teams()
            .iter()
            .map(|t| {
                let (file, text) = render_team(t);
                let team = Team::from_toml(&text, Path::new(&file), Scope::Global)
                    .unwrap_or_else(|e| panic!("{file}: {e}"));
                resolve(&team, &roles).unwrap_or_else(|e| panic!("{file}: {e}"));
                team.mode
            })
            .collect();
        assert_eq!(modes, [Mode::Broadcast, Mode::Review, Mode::Synthesis]);
        assert_eq!(render_role(&starter_roles()[3]).0, "ciberseguridad.toml");
        // the focus is what to look at and why, not a persona order
        for r in starter_roles() {
            assert!(
                !r.focus.trim_start().starts_with("Eres "),
                "{}: the focus should say what to look at, not a persona",
                r.name
            );
        }
        assert!(TEAM_HEADER.contains("independent reviews") && TEAM_HEADER.contains("costs less"));
    }
}
