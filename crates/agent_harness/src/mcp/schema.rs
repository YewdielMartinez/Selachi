//! Tool definitions (`tools/list`) and the argument validator that is driven by those same schemas,
//! so what is advertised and what is enforced cannot drift apart.
//!
//! Descriptions are English with a Spanish hint (`ES:`) for the people who read them in a client UI.

use serde_json::{json, Value};

pub const TOOL_NAMES: [&str; 18] = [
    "list_agents",
    "list_profiles",
    "run_agent",
    "agent_status",
    "agent_result",
    "cancel_agent",
    "get_diff",
    "apply_changes",
    "list_teams",
    "run_team",
    "team_status",
    "cancel_team",
    "run_plan",
    "plan_status",
    "cancel_plan",
    "list_plans",
    "report_problem",
    "list_problems",
];

fn events_prop() -> Value {
    json!({
        "type": "integer",
        "minimum": 1,
        "maximum": 200,
        "description": "Also return the latest N events of the run's transcript (assistant text, tool calls with arguments, commands with exit code and output, approvals) as `transcript`, and a readable `transcript_text`. Omitted: not included, to keep the response small. ES: incluir los últimos N eventos de lo que hizo el agente."
    })
}

fn run_id_prop() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "description": "Run id returned by run_agent. ES: id de la ejecución devuelto por run_agent."
    })
}

fn tool(name: &str, title: &str, description: &str, schema: Value, annotations: Value) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": schema,
        "annotations": annotations,
    })
}

/// All tools, in a stable order.
pub fn tools() -> Vec<Value> {
    vec![
        tool(
            "list_agents",
            "List coding agents",
            "List the coding agents Selachi can delegate to (claude, codex, opencode, gemini, agy): installed or not, \
             version, whether delegation to each is allowed, current usage limits, and the limits that apply to you \
             (maximum permission you may grant, depth, runs in flight, daily token budget). Useful when choosing an \
             agent or checking headroom before starting work; models=true also lists each agent's models and efforts. \
             ES: lista los agentes a los que se puede delegar, con sus límites de uso y los límites que te aplican.",
            json!({
                "type": "object",
                "properties": {
                    "models": {
                        "type": "boolean",
                        "description": "Also list each installed agent's models and efforts, as the agent itself reports them (cached for 24 h in Selachi's catalog; the first call may take several seconds). Each entry has id, label, efforts, default and available; pass id as `model` and one of its efforts as `effort` to run_agent. Default false. ES: incluir los modelos y esfuerzos de cada agente."
                    },
                    "refresh": {
                        "type": "boolean",
                        "description": "With models: ask every agent again instead of using the cache. Default false. ES: con models, volver a preguntar a los agentes."
                    }
                },
                "additionalProperties": false
            }),
            json!({"title": "List coding agents", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "list_profiles",
            "List subagent profiles",
            "List the subagent profiles you can pass as `profile` to run_agent: name, description, agent, model, effort, \
             permission (as the profile writes it), effective_permission (what it would really get for you), worktree, \
             timeout_secs, budget_tokens, output_format, and whether it has instructions and where they come from \
             (global or project). Profiles are optional: use one when a specialist's setup fits better than a bare \
             run_agent; a profile can only narrow your limits. \
             ES: lista los perfiles de subagente (especializaciones) disponibles para run_agent.",
            json!({
                "type": "object",
                "properties": {
                    "cwd": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path of the project, to include its .selachi/agents profiles. Optional (default: the global profiles only). ES: ruta del proyecto, para incluir sus perfiles."
                    }
                },
                "additionalProperties": false
            }),
            json!({"title": "List subagent profiles", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "run_agent",
            "Delegate a task to another agent",
            "Delegate a self-contained task to another coding agent running under Selachi's limits (permission never above \
             yours, isolated worktree on request, timeout, token budget, secrets redacted, approvals go to the Selachi window). \
             Blocks until the agent finishes unless async is true; then use agent_status / agent_result. \
             The prompt needs to stand on its own and contain no secrets, because it is sent to another process and provider. \
             Returns run_id, status, summary, files_changed, diff_stat, usage, cost, worktree_path, permission (the one that \
             applied) and permission_reason (why; read it before retrying). A read_only agent only runs inspection commands \
             (list, read, search, git log/diff/status); the others are refused and reported; an agent that ends without any \
             answer is reported as error, not done. With permission accept_edits use worktree=true and review with \
             get_diff before apply_changes. A `profile` (see list_profiles) is the easiest way to get a specialist's agent, \
             model, instructions and limits, and can only narrow yours. To switch agent or model keeping the context of a \
             finished run, pass continue_from=<run_id> (and `prompt` as the extra instruction): Selachi sends a \
             deterministic handoff and continues from where it stopped. \
             ES: delega una tarea autocontenida en otro agente; el prompt se envía a otro proceso, sin secretos.",
            json!({
                "type": "object",
                "properties": {
                    "agent": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Agent to run: claude | codex | opencode | gemini | agy (antigravity). Required unless `profile` is given (then optional: it overrides the profile's agent). ES: agente que ejecutará la tarea; opcional con un perfil."
                    },
                    "profile": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Name of a subagent profile from list_profiles (e.g. \"Tests\"). Its instructions, model, effort, context files and limits apply; it can never exceed your permission or the delegation limits. ES: nombre de un perfil de subagente (ver list_profiles)."
                    },
                    "prompt": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Self-contained task description (no secrets). ES: la tarea, completa y sin secretos."
                    },
                    "cwd": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path of the project directory the agent works in. ES: ruta absoluta del proyecto."
                    },
                    "model": {
                        "type": "string",
                        "description": "Model for the agent, as listed by list_agents models=true (a family such as gemini-4-neon, or a full id such as gemini-4-neon-medium; Claude accepts sonnet | opus | haiku or a full name). An unknown model is refused with the valid ones. Optional. ES: modelo opcional."
                    },
                    "effort": {
                        "type": "string",
                        "enum": ["low", "medium", "high", "xhigh", "max"],
                        "description": "Reasoning effort, separate from the model; only the levels that model offers (list_agents models=true) are accepted, `max` maps to the highest offered. Optional. ES: esfuerzo de razonamiento, separado del modelo."
                    },
                    "wait_for_background": {
                        "type": "boolean",
                        "description": "Default true: if the agent ends its turn while a command is still running (or says it is waiting for one), it is asked once to wait and report; if it still has not finished the run is status error (Incompleto), never done. false keeps the agent's turn as is. ES: pedir al agente que espere comandos en segundo plano; por defecto sí."
                    },
                    "permission": {
                        "type": "string",
                        "enum": ["read_only", "ask", "accept_edits"],
                        "description": "read_only (default): the agent only reads. ask: edits need approval in Selachi. accept_edits: edits allowed (use with worktree). A child cannot get more than your own permission, and full is not delegable. With a profile, omit it to use the profile's permission (lowered to yours if needed); giving it can only narrow the profile's. ES: permiso del agente hijo (nunca mayor que el tuyo)."
                    },
                    "worktree": {
                        "type": "boolean",
                        "description": "Run in a new git worktree and branch so your working tree is untouched (needs a git repo). Default false. ES: ejecutar en un worktree aparte."
                    },
                    "timeout_s": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 86400,
                        "description": "Seconds before the run is interrupted. Default 900 (15 min). ES: tiempo máximo en segundos."
                    },
                    "budget_tokens": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Interrupt the agent after this many billable tokens (input + output + cache writes). ES: presupuesto de tokens."
                    },
                    "approvals": {
                        "type": "string",
                        "enum": ["ask", "allowlist", "auto"],
                        "description": "How the child's commands are approved. ask (default): every request goes to the user's Selachi attention queue. allowlist: commands matching the profile's allowed_commands are approved on their own, the rest is asked. auto: nothing is asked. It can only lower what the user configured ([delegation] approvals and the profile's): you cannot grant yourself more. git push/commit/reset --hard, rm -rf outside the project, disk/registry commands and credential files are always denied. ES: modo de aprobación de los comandos del hijo (solo puede bajar el configurado)."
                    },
                    "async": {
                        "type": "boolean",
                        "description": "Return immediately with the run_id and poll with agent_status / agent_result. Default false (blocks). ES: devolver al instante y consultar después."
                    },
                    "continue_from": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Run id of a finished run (returned by run_agent / agent_status) to continue with another agent or model without losing its context: the harness sends a deterministic handoff (original task, state, last message, files touched, commands and failures, denied approvals, where it stopped) and continues in the same directory with the same limits, permission and profile unless you override them. `prompt` is then the extra instruction appended to the handoff. The previous run must be finished. ES: id de una ejecución terminada para continuarla con otro agente o modelo conservando su contexto; `prompt` es la instrucción adicional."
                    },
                    "cancel_previous": {
                        "type": "boolean",
                        "description": "Only with continue_from: if the previous run is still in flight, stop it (and wait for it) before continuing. Default false, which makes the call fail with a clear error. ES: detener la ejecución anterior si sigue en curso antes de continuarla."
                    }
                },
                "required": ["prompt", "cwd"],
                "additionalProperties": false
            }),
            json!({"title": "Delegate a task to another agent", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}),
        ),
        tool(
            "agent_status",
            "Status of a delegated run",
            "Status of a run: running | done | error | cancelled | timed_out | budget_exceeded | interrupted (said running but its process was gone or its deadline long passed), elapsed time, agent, worktree and whether it was applied. ES: estado de una ejecución delegada.",
            json!({"type": "object", "properties": {"run_id": run_id_prop(), "events": events_prop()}, "required": ["run_id"], "additionalProperties": false}),
            json!({"title": "Status of a delegated run", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "agent_result",
            "Result of a delegated run",
            "Final result of a run (summary, files_changed, diff_stat, usage, cost, worktree_path) plus any \
             `## Problemas del entorno` the agent reported. If the run is still going, returns status running. \
             ES: resultado final de una ejecución, con los problemas del entorno reportados.",
            json!({"type": "object", "properties": {"run_id": run_id_prop(), "events": events_prop()}, "required": ["run_id"], "additionalProperties": false}),
            json!({"title": "Result of a delegated run", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "cancel_agent",
            "Cancel a delegated run",
            "Stop a running delegation (the agent and everything it started are ended). ES: cancela una ejecución en curso.",
            json!({"type": "object", "properties": {"run_id": run_id_prop()}, "required": ["run_id"], "additionalProperties": false}),
            json!({"title": "Cancel a delegated run", "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "get_diff",
            "Diff of a delegated run",
            "Unified diff of what the run changed (secrets redacted, capped at 200 000 characters). stat=true returns only the per-file summary. ES: cambios de la ejecución.",
            json!({
                "type": "object",
                "properties": {
                    "run_id": run_id_prop(),
                    "stat": {"type": "boolean", "description": "Only the diff stat, not the patch. Default false. ES: solo el resumen por archivo."}
                },
                "required": ["run_id"],
                "additionalProperties": false
            }),
            json!({"title": "Diff of a delegated run", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "apply_changes",
            "Bring a worktree run's changes into the project",
            "Prepare to bring the changes of a worktree run into the project. It does not apply silently: it returns \
             the dry-run plan (files, diff stat, conflicts, risk). The user confirms in the Selachi window when one is \
             open, or runs `selachi-agent apply <run_id>` in a terminal; if nobody confirms, nothing is applied. Tell \
             the user what is pending. \
             ES: devuelve la vista previa; nunca aplica sin que el usuario confirme en Selachi o en la terminal.",
            json!({"type": "object", "properties": {"run_id": run_id_prop()}, "required": ["run_id"], "additionalProperties": false}),
            json!({"title": "Apply a run's changes (needs user confirmation)", "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false}),
        ),
        tool(
            "list_teams",
            "List teams of specialised agents",
            "List the agent teams you can pass as `team` to run_team: name, description, mode (broadcast = the same task to every role in parallel; review = one role changes the code and the others review its diff; synthesis = the reports are merged), the roles of each (visible name, focus, `when` globs, agent or profile, permission as written and effective_permission for you) and where it comes from (global or project). No role gets more permission than you. \
             ES: lista los equipos de agentes especializados disponibles para run_team.",
            json!({
                "type": "object",
                "properties": {
                    "cwd": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path of the project, to include its .selachi/teams. Optional (default: the global teams only). ES: ruta del proyecto, para incluir sus equipos."
                    }
                },
                "additionalProperties": false
            }),
            json!({"title": "List teams of specialised agents", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "run_team",
            "Send a task to a team of specialised agents",
            "Send one self-contained task to every role of a team (see list_teams); each role works from its own point of view as an ordinary delegated run (limits as run_agent: no role gets more permission than you, editing roles work in their own worktree, secrets are redacted, approvals go to the Selachi window grouped by team). Modes: broadcast (all roles in parallel), review (the executor role changes the code, then the reviewers get its diff), synthesis (the reports are merged by a role, or returned to you to merge). Roles whose `when` globs match none of the touched files are skipped. Blocks until the team ends unless async is true; then poll team_status. Returns a report per role (state, summary, files_changed, tokens) and the synthesis. The task contains no secrets, since it goes to several agents and providers. \
             ES: envía una tarea a cada rol de un equipo; devuelve el informe de cada rol y la síntesis.",
            json!({
                "type": "object",
                "properties": {
                    "team": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Name of a team from list_teams. ES: nombre de un equipo (ver list_teams)."
                    },
                    "task": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Self-contained task description (no secrets). ES: la tarea, completa y sin secretos."
                    },
                    "cwd": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path of the project directory the team works in. ES: ruta absoluta del proyecto."
                    },
                    "files": {
                        "type": "array",
                        "description": "Project-relative files the task is about; roles whose `when` matches none of them are skipped. Default: the uncommitted changes of the project. ES: archivos de la tarea, para decidir qué roles participan."
                    },
                    "all": {
                        "type": "boolean",
                        "description": "Run every role whatever its `when` says. Default false. ES: ejecutar todos los roles sin mirar `when`."
                    },
                    "budget_tokens": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Billable tokens the whole team may use (it can only lower the team's own budget). ES: presupuesto de tokens del equipo."
                    },
                    "async": {
                        "type": "boolean",
                        "description": "Return immediately with the team_run_id and poll with team_status. Default false (blocks). ES: devolver al instante y consultar después."
                    }
                },
                "required": ["team", "task", "cwd"],
                "additionalProperties": false
            }),
            json!({"title": "Send a task to a team of specialised agents", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}),
        ),
        tool(
            "team_status",
            "Status and reports of a team run",
            "Status of a team run: running | done | partial | error | cancelled, and for each role its state (pending, running, done, error, cancelled, timed_out, budget_exceeded, refused, skipped with the reason), run_id, report (summary), files_changed and tokens; plus the synthesis once there is one. While it runs the finished roles already have their report. ES: estado y informes de una ejecución de equipo.",
            json!({"type": "object", "properties": {"team_run_id": {"type": "string", "minLength": 1, "description": "Id returned by run_team. ES: id de la ejecución del equipo."}}, "required": ["team_run_id"], "additionalProperties": false}),
            json!({"title": "Status and reports of a team run", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "cancel_team",
            "Cancel a team run",
            "Cancel a running team: every running role is stopped and no other role starts. ES: cancela un equipo en curso, con todos sus roles.",
            json!({"type": "object", "properties": {"team_run_id": {"type": "string", "minLength": 1, "description": "Id returned by run_team. ES: id de la ejecución del equipo."}}, "required": ["team_run_id"], "additionalProperties": false}),
            json!({"title": "Cancel a team run", "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "run_plan",
            "Run a plan of dependent tasks",
            "Create (and, with start=true, run) a deterministic plan: a graph of tasks, each one done by an existing agent profile. \
             Selachi creates one git worktree for the plan and runs the tasks in dependency order (writing tasks one at a time, \
             read-only ones in parallel); after each task it verifies by itself the files changed against the task's scope and runs \
             the profile's and the task's shell checks; a failed task is retried with the failure in its prompt, and its dependents \
             are skipped. Nothing is applied to the project: review with plan_status and apply only with the user's confirmation \
             (`selachi-agent plan apply <id>` on a terminal). This call is always asynchronous: it returns the plan id at once. \
             Pass either `plan` (the plan object, see the minimal shape below) OR `path` (a TOML/JSON file, normally \
             `<project>/.selachi/plans/<name>.toml`), plus `project`. `start` defaults to true; false validates and leaves it in draft. \
             Minimal plan: {\"name\":\"Login\",\"goal\":\"add JWT login\",\"task\":[{\"id\":\"diseno\",\"profile\":\"Arquitecto\",\
             \"goal\":\"design the auth module\"},{\"id\":\"api\",\"profile\":\"Backend\",\"goal\":\"implement it\",\"depends\":[\"diseno\"],\
             \"accept\":[\"tests pass\"],\"scope\":[\"src/**\"]}]}. The task ids are [a-z0-9-]; a task's `scope` replaces its profile's \
             write_scope; `checks` add to the profile's. Prompts contain no secrets, since they are sent to the agents' providers. \
             ES: crea y (con start=true) ejecuta un plan de tareas con dependencias; devuelve el id al instante y nunca aplica solo.",
            json!({
                "type": "object",
                "properties": {
                    "plan": {
                        "type": "object",
                        "description": "The plan as an object: name, goal, optional budget_tokens / max_concurrent / max_retries / checks / start, and `task` (an array of {id, profile, goal, accept, depends, scope, checks, budget_tokens}). ES: el plan como objeto JSON."
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path of a plan file (TOML or JSON) instead of `plan`. ES: ruta de un archivo de plan en lugar de `plan`."
                    },
                    "project": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute path of the project (it must be a git repository; the plan's worktree is created from it). ES: ruta absoluta del proyecto."
                    },
                    "start": {
                        "type": "boolean",
                        "description": "true (default) starts the plan at once; false only validates and leaves it in draft (start it later with `selachi-agent plan start <id>`). ES: iniciar ya; false deja el plan en borrador."
                    }
                },
                "required": ["project"],
                "additionalProperties": false
            }),
            json!({"title": "Run a plan of dependent tasks", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}),
        ),
        tool(
            "plan_status",
            "Status and reports of a plan",
            "Status of a plan (draft, running, verifying, done, failed, cancelled), every task with its state, attempts, run ids, \
             scope violations and checks, the final checks and the diff stat. While it runs, finished tasks already have their report. \
             ES: estado y tareas de un plan, con intentos, checks y base del diff.",
            json!({"type": "object", "properties": {"plan_id": {"type": "string", "minLength": 1, "description": "Id returned by run_plan. ES: id del plan."}}, "required": ["plan_id"], "additionalProperties": false}),
            json!({"title": "Status and reports of a plan", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "cancel_plan",
            "Cancel a plan",
            "Cancel a running plan: every running task is stopped and no other task starts. ES: cancela un plan en curso.",
            json!({"type": "object", "properties": {"plan_id": {"type": "string", "minLength": 1, "description": "Id returned by run_plan. ES: id del plan."}}, "required": ["plan_id"], "additionalProperties": false}),
            json!({"title": "Cancel a plan", "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "list_plans",
            "List plans",
            "List the plans of this machine (newest first): id, name, status, project, tokens used and how many tasks are done. ES: lista los planes, del más nuevo al más viejo.",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
            json!({"title": "List plans", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
        tool(
            "report_problem",
            "Report a problem with the task or the environment",
            "Record a problem with your own task or environment (a missing file, a credential that fails, a tool failing \
             without an error, misleading instructions) so the person running Selachi in unattended mode can see it. Use \
             it when something blocked or misled you and you cannot surface it any other way. Delegated agents cannot \
             call Selachi tools; they report the same thing in their final message instead. The text is redacted and \
             stored, so it contains no secrets. \
             ES: registra un problema del entorno o de la tarea para que se vea en una ejecución desatendida.",
            json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "minLength": 1,
                        "description": "What blocked or misled you, in one or two sentences (no secrets: it is stored and shown to the user). ES: qué te bloqueó o confundió."
                    },
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Optional run id this is about, when it concerns a delegated run. ES: id de la ejecución, si aplica."
                    }
                },
                "required": ["text"],
                "additionalProperties": false
            }),
            json!({"title": "Report a problem with the task or the environment", "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false}),
        ),
        tool(
            "list_problems",
            "List recent problem reports",
            "List recent problem reports from delegated runs and from callers, newest first, so you or the user can spot \
             recurring environment issues before starting more work. \
             ES: lista los informes de problemas recientes, del más nuevo al más viejo.",
            json!({
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 500,
                        "description": "How many recent reports to return. Default 20. ES: cuántos informes recientes devolver."
                    }
                },
                "additionalProperties": false
            }),
            json!({"title": "List recent problem reports", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}),
        ),
    ]
}

/// The `inputSchema` of `name`.
pub fn input_schema(name: &str) -> Option<Value> {
    tools()
        .into_iter()
        .find(|t| t["name"] == name)
        .map(|t| t["inputSchema"].clone())
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Validate `args` against a (flat, object) schema: `required`, `additionalProperties: false`, property
/// `type` / `enum` / `minimum` / `maximum` / `minLength`. Returns the first problem as a sentence.
pub fn validate(schema: &Value, args: &Value) -> Result<(), String> {
    let Some(obj) = args.as_object() else {
        return Err(format!(
            "the arguments must be an object, not {}",
            type_name(args)
        ));
    };
    let empty = serde_json::Map::new();
    let props = schema["properties"].as_object().unwrap_or(&empty);
    if let Some(req) = schema["required"].as_array() {
        for r in req.iter().filter_map(Value::as_str) {
            match obj.get(r) {
                None | Some(Value::Null) => return Err(format!("`{r}` is required")),
                Some(_) => {}
            }
        }
    }
    for (k, v) in obj {
        let Some(p) = props.get(k) else {
            if schema["additionalProperties"] == Value::Bool(false) {
                let known: Vec<&str> = props.keys().map(String::as_str).collect();
                return Err(format!(
                    "unknown argument `{k}` (accepted: {})",
                    known.join(", ")
                ));
            }
            continue;
        };
        if v.is_null()
            && !schema["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|x| x == k.as_str()))
        {
            continue; // an explicit null for an optional argument means "not given"
        }
        if let Some(t) = p["type"].as_str() {
            let ok = match t {
                "integer" => v.is_i64() || v.is_u64(),
                "number" => v.is_number(),
                other => type_name(v) == other,
            };
            if !ok {
                return Err(format!("`{k}` must be of type {t}, not {}", type_name(v)));
            }
        }
        if let Some(e) = p["enum"].as_array() {
            if !e.contains(v) {
                let all: Vec<String> = e.iter().map(|x| x.to_string()).collect();
                return Err(format!("`{k}` must be one of {} (got {v})", all.join(", ")));
            }
        }
        if let (Some(min), Some(n)) = (p["minimum"].as_i64(), v.as_i64()) {
            if n < min {
                return Err(format!("`{k}` must be at least {min}"));
            }
        }
        if let (Some(max), Some(n)) = (p["maximum"].as_i64(), v.as_i64()) {
            if n > max {
                return Err(format!("`{k}` must be at most {max}"));
            }
        }
        if let (Some(min), Some(s)) = (p["minLength"].as_u64(), v.as_str()) {
            if (s.trim().chars().count() as u64) < min {
                return Err(format!("`{k}` must not be empty"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_a_well_formed_schema() {
        let all = tools();
        assert_eq!(
            all.iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            TOOL_NAMES
        );
        for t in &all {
            let name = t["name"].as_str().unwrap();
            assert!(
                name.len() <= 128 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{name}"
            );
            assert!(
                t["title"].is_string() && t["description"].as_str().unwrap().contains("ES:"),
                "{name} needs a Spanish hint"
            );
            let s = &t["inputSchema"];
            assert_eq!(s["type"], "object", "{name}");
            assert_eq!(s["additionalProperties"], false, "{name}");
            let props = s["properties"].as_object().unwrap();
            for (k, p) in props {
                assert!(p["type"].is_string(), "{name}.{k} needs a type");
                assert!(
                    p["description"].as_str().is_some_and(|d| d.contains("ES:")),
                    "{name}.{k} needs an EN+ES description"
                );
            }
            for r in s["required"].as_array().into_iter().flatten() {
                assert!(
                    props.contains_key(r.as_str().unwrap()),
                    "{name}: required {r} is not a property"
                );
            }
            assert!(t["annotations"]["readOnlyHint"].is_boolean());
        }
    }

    #[test]
    fn validator_follows_the_schema() {
        let s = input_schema("run_agent").unwrap();
        let ok = json!({"agent": "codex", "prompt": "x", "cwd": "C:/p", "permission": "ask", "timeout_s": 5, "async": true});
        assert!(validate(&s, &ok).is_ok());
        let bad = |v: Value| validate(&s, &v).unwrap_err();
        assert!(bad(json!({"agent": "codex", "cwd": "C:/p"})).contains("`prompt` is required"));
        // the agent is optional (a profile supplies it); `run_agent` itself asks for one of the two
        assert!(validate(
            &s,
            &json!({"profile": "Tests", "prompt": "x", "cwd": "C:/p"})
        )
        .is_ok());
        assert!(bad(json!({"profile": "", "prompt": "x", "cwd": "C:/p"}))
            .contains("`profile` must not be empty"));
        assert!(
            bad(json!({"agent": "codex", "prompt": "  ", "cwd": "C:/p"}))
                .contains("`prompt` must not be empty")
        );
        assert!(
            bad(json!({"agent": "codex", "prompt": "x", "cwd": "C:/p", "permission": "full"}))
                .contains("one of")
        );
        assert!(
            bad(json!({"agent": "codex", "prompt": "x", "cwd": "C:/p", "timeout_s": 0}))
                .contains("at least 1")
        );
        assert!(
            bad(json!({"agent": "codex", "prompt": "x", "cwd": "C:/p", "timeout_s": "5"}))
                .contains("must be of type integer")
        );
        assert!(
            bad(json!({"agent": "codex", "prompt": "x", "cwd": "C:/p", "worktree": 1}))
                .contains("boolean")
        );
        assert!(
            bad(json!({"agent": "codex", "prompt": "x", "cwd": "C:/p", "bogus": 1}))
                .contains("unknown argument `bogus`")
        );
        assert!(bad(json!(["x"])).contains("must be an object"));
        // an explicit null for an optional argument is "not given"
        assert!(validate(
            &s,
            &json!({"agent": "codex", "prompt": "x", "cwd": "C:/p", "model": null})
        )
        .is_ok());
        assert!(validate(&input_schema("list_agents").unwrap(), &json!({})).is_ok());
    }
}
