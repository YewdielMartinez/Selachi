use super::*;

fn field(theme: Theme, placeholder: &str, cx: &mut Context<TeamsEditor>) -> Entity<TextField> {
    let placeholder = placeholder.to_string();
    cx.new(|cx| TextField::new(theme, cx).placeholder(placeholder))
}

fn area(
    theme: Theme,
    placeholder: &str,
    lines: usize,
    cx: &mut Context<TeamsEditor>,
) -> Entity<TextField> {
    let placeholder = placeholder.to_string();
    cx.new(|cx| {
        TextField::area(theme, cx)
            .lines(lines, 14)
            .enter_mode(EnterMode::Newline)
            .placeholder(placeholder)
    })
}

impl TeamsEditor {
    /// `data_dir` is `%APPDATA%\Selachi` (the global teams live in `data_dir\teams`).
    pub fn new(theme: Theme, data_dir: impl Into<PathBuf>, cx: &mut Context<Self>) -> Self {
        let inputs = Inputs {
            name: field(theme, "Nombre", cx),
            label: field(theme, "Nombre visible, p. ej. Ciberseguridad", cx),
            description: field(theme, "Qué hace y cuándo conviene usarlo", cx),
            focus: area(theme, "Qué mira o qué hace este rol", 4, cx),
            output: area(
                theme,
                "Formato del informe: hallazgos con severidad, archivos, parches…",
                3,
                cx,
            ),
            when: field(
                theme,
                "Solo si toca estos archivos, p. ej. **/*.tsx (Enter)",
                cx,
            ),
            model: field(theme, "por defecto del agente", cx),
            timeout: field(theme, "15", cx),
            budget: field(theme, "sin límite", cx),
            command: field(
                theme,
                "Añadir comando permitido, p. ej. cargo * (Enter)",
                cx,
            ),
            concurrency: field(theme, "3", cx),
            task: cx.new(|cx| TextField::new(theme, cx).with_text(SAMPLE_TASK)),
        };
        let mut subs = Vec::new();
        for f in [
            &inputs.name,
            &inputs.label,
            &inputs.description,
            &inputs.focus,
            &inputs.output,
            &inputs.model,
            &inputs.timeout,
            &inputs.budget,
            &inputs.concurrency,
            &inputs.task,
        ] {
            subs.push(cx.subscribe(f, |_, _, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }));
        }
        for (list, f) in [
            ("when", inputs.when.clone()),
            ("allowed_commands", inputs.command.clone()),
        ] {
            subs.push(
                cx.subscribe(&f, move |this, input, ev: &TextFieldEvent, cx| {
                    if matches!(ev, TextFieldEvent::Submit) {
                        let text = input.read(cx).text().trim().to_string();
                        this.add_item(list, &text, cx);
                    }
                }),
            );
        }
        Self {
            theme,
            data_dir: data_dir.into(),
            project_root: None,
            limits: Limits::default(),
            narrow: false,
            roles: Vec::new(),
            teams: Vec::new(),
            profiles: Vec::new(),
            starters: Vec::new(),
            loaded: false,
            draft: None,
            inputs,
            selects: HashMap::new(),
            notice: None,
            confirm: None,
            row_menus: RowMenus::new(),
            attempted: false,
            show_dry_run: false,
            pending_open: None,
            tasks: Vec::new(),
            _subs: subs,
        }
    }

    // ----- host API ---------------------------------------------------------------------------

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        for f in self.all_inputs() {
            f.update(cx, |f, cx| f.set_theme(theme, cx));
        }
        for s in self.selects.values() {
            s.entity.update(cx, |s, cx| s.set_theme(theme, cx));
        }
        cx.notify();
    }

    pub fn set_narrow(&mut self, narrow: bool, cx: &mut Context<Self>) {
        if self.narrow != narrow {
            self.narrow = narrow;
            cx.notify();
        }
    }

    pub fn set_limits(&mut self, limits: Limits, cx: &mut Context<Self>) {
        if self.limits != limits {
            self.limits = limits;
            cx.notify();
        }
    }

    /// The project the project-scoped files belong to (`None` = only global).
    pub fn set_project(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.project_root != root {
            self.project_root = root;
            self.loaded = false;
            cx.notify();
        }
    }

    /// The starter roles and teams, rendered by the harness (one copy of their text).
    pub fn set_starters(&mut self, starters: Vec<Starter>) {
        self.starters = starters;
    }

    /// Shows or hides the dry run.
    pub fn set_dry_run(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.show_dry_run != on {
            self.show_dry_run = on;
            cx.notify();
        }
    }

    /// Opens the team called `name` as soon as the folders are read (the host and the demos).
    pub fn open_team_when_loaded(&mut self, name: &str, dry_run: bool, cx: &mut Context<Self>) {
        self.pending_open = Some((name.to_string(), dry_run));
        if self.loaded {
            self.open_pending(cx);
        }
    }

    fn open_pending(&mut self, cx: &mut Context<Self>) {
        if let Some((name, dry_run)) = self.pending_open.take() {
            self.open_team(&name, cx);
            self.show_dry_run = dry_run;
        }
    }

    /// Opens the team called `name` for editing.
    pub fn open_team(&mut self, name: &str, cx: &mut Context<Self>) {
        let found = self
            .teams
            .iter()
            .find(|e| {
                e.item
                    .as_ref()
                    .is_ok_and(|t| t.name.eq_ignore_ascii_case(name))
            })
            .cloned();
        if let Some(Entry {
            scope,
            path,
            item: Ok(t),
        }) = found
        {
            self.open_draft(
                Draft {
                    item: Item::Team(t),
                    scope,
                    origin: Some(path),
                },
                cx,
            );
        }
    }

    /// Reads the folders off the UI thread (nothing is polled: the host calls this, and the editor
    /// itself after every write).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (data, project) = (self.data_dir.clone(), self.project_root.clone());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let mut roles =
                        teams::scan_roles(&teams::roles_dir(&data, Scope::Global), Scope::Global);
                    let mut tms =
                        teams::scan_teams(&teams::teams_dir(&data, Scope::Global), Scope::Global);
                    let mut profs: Vec<Profile> =
                        profiles::scan_dir(&profiles::global_dir(&data), Scope::Global)
                            .into_iter()
                            .filter_map(|e| e.profile.ok())
                            .collect();
                    if let Some(p) = project {
                        roles.extend(teams::scan_roles(
                            &teams::roles_dir(&p, Scope::Project),
                            Scope::Project,
                        ));
                        tms.extend(teams::scan_teams(
                            &teams::teams_dir(&p, Scope::Project),
                            Scope::Project,
                        ));
                        profs.extend(
                            profiles::scan_dir(&profiles::project_dir(&p), Scope::Project)
                                .into_iter()
                                .filter_map(|e| e.profile.ok()),
                        );
                    }
                    (roles, tms, profs)
                })
                .await;
            this.update(cx, |s, cx| {
                (s.roles, s.teams, s.profiles) = loaded;
                s.loaded = true;
                s.open_pending(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn ensure_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.loaded && self.tasks.is_empty() {
            self.reload(cx);
        }
        if self.loaded {
            self.tasks.retain(|_| false);
        }
    }

    fn all_inputs(&self) -> Vec<Entity<TextField>> {
        let i = &self.inputs;
        vec![
            i.name.clone(),
            i.label.clone(),
            i.description.clone(),
            i.focus.clone(),
            i.output.clone(),
            i.when.clone(),
            i.model.clone(),
            i.timeout.clone(),
            i.budget.clone(),
            i.command.clone(),
            i.concurrency.clone(),
            i.task.clone(),
        ]
    }

    // ----- drafts -----------------------------------------------------------------------------

    fn open_draft(&mut self, mut d: Draft, cx: &mut Context<Self>) {
        let set = |f: &Entity<TextField>, t: &str, cx: &mut Context<Self>| {
            f.update(cx, |f, cx| f.set_text(t, cx))
        };
        match &d.item {
            Item::Role(r) => {
                set(&self.inputs.name, &r.name, cx);
                set(&self.inputs.label, &r.label, cx);
                set(&self.inputs.description, &r.description, cx);
                set(&self.inputs.focus, &r.focus, cx);
                set(&self.inputs.output, &r.output, cx);
                set(&self.inputs.model, r.model.as_deref().unwrap_or(""), cx);
                set(
                    &self.inputs.timeout,
                    &r.timeout
                        .map(crate::delegation_ui::minutes_text)
                        .unwrap_or_default(),
                    cx,
                );
                set(
                    &self.inputs.budget,
                    &r.budget_tokens.map(|b| b.to_string()).unwrap_or_default(),
                    cx,
                );
            }
            Item::Team(t) => {
                set(&self.inputs.name, &t.name, cx);
                set(&self.inputs.description, &t.description, cx);
                set(
                    &self.inputs.budget,
                    &t.budget_tokens.map(|b| b.to_string()).unwrap_or_default(),
                    cx,
                );
                set(
                    &self.inputs.concurrency,
                    &t.max_concurrent.map(|n| n.to_string()).unwrap_or_default(),
                    cx,
                );
            }
        }
        for f in [&self.inputs.when, &self.inputs.command] {
            set(f, "", cx);
        }
        if d.scope == Scope::Project && self.project_root.is_none() {
            d.scope = Scope::Global;
        }
        self.draft = Some(d);
        self.attempted = false;
        self.confirm = None;
        self.show_dry_run = false;
        cx.notify();
    }

    pub(super) fn new_role(&mut self, cx: &mut Context<Self>) {
        let r = Role {
            agent: Some("claude".into()),
            ..Role::default()
        };
        self.open_draft(
            Draft {
                item: Item::Role(r),
                scope: Scope::Global,
                origin: None,
            },
            cx,
        );
    }

    pub(super) fn new_team(&mut self, cx: &mut Context<Self>) {
        self.open_draft(
            Draft {
                item: Item::Team(Team::default()),
                scope: Scope::Global,
                origin: None,
            },
            cx,
        );
    }

    pub(super) fn select_role(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(Entry {
            scope,
            path,
            item: Ok(r),
        }) = self.roles.get(i).cloned()
        {
            self.open_draft(
                Draft {
                    item: Item::Role(r),
                    scope,
                    origin: Some(path),
                },
                cx,
            );
        }
    }

    pub(super) fn select_team(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(Entry {
            scope,
            path,
            item: Ok(t),
        }) = self.teams.get(i).cloned()
        {
            self.open_draft(
                Draft {
                    item: Item::Team(t),
                    scope,
                    origin: Some(path),
                },
                cx,
            );
        }
    }

    pub(super) fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Draft)) {
        if let Some(d) = self.draft.as_mut() {
            f(d);
            cx.notify();
        }
    }

    fn add_item(&mut self, list: &'static str, text: &str, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let bad = match list {
            "when" => teams::when_problem(&text).map(|w| format!("«{text}» {w}.")),
            _ => profiles::command_pattern_error(&text).map(|w| format!("«{text}» {w}.")),
        };
        if let Some(msg) = bad {
            self.notice = Some((msg, true));
            cx.notify();
            return;
        }
        let input = if list == "when" {
            self.inputs.when.clone()
        } else {
            self.inputs.command.clone()
        };
        self.edit(cx, |d| {
            if let Item::Role(r) = &mut d.item {
                let v = if list == "when" {
                    &mut r.when
                } else {
                    &mut r.allowed_commands
                };
                if !v.contains(&text) {
                    v.push(text.clone());
                }
            }
        });
        input.update(cx, |f, cx| f.set_text("", cx));
        self.notice = None;
    }

    pub(super) fn remove_item(&mut self, list: &'static str, i: usize, cx: &mut Context<Self>) {
        self.edit(cx, |d| {
            if let Item::Role(r) = &mut d.item {
                let v = if list == "when" {
                    &mut r.when
                } else {
                    &mut r.allowed_commands
                };
                if i < v.len() {
                    v.remove(i);
                }
            }
        });
    }

    /// The role in the form: the draft plus the text inputs.
    pub(super) fn form_role(&self, cx: &App) -> Option<Role> {
        let Some(Draft {
            item: Item::Role(r),
            ..
        }) = &self.draft
        else {
            return None;
        };
        let text = |f: &Entity<TextField>| f.read(cx).text().to_string();
        let opt = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
        let mut r = r.clone();
        r.name = text(&self.inputs.name).trim().to_string();
        r.label = text(&self.inputs.label).trim().to_string();
        r.description = text(&self.inputs.description).trim().to_string();
        r.focus = text(&self.inputs.focus).trim_end().to_string();
        r.output = text(&self.inputs.output).trim_end().to_string();
        r.model = opt(text(&self.inputs.model));
        r.timeout = parse_number(text(&self.inputs.timeout).trim())
            .ok()
            .filter(|m| *m > 0.0)
            .map(|m| (m * 60.0) as u64);
        r.budget_tokens = text(&self.inputs.budget)
            .trim()
            .replace('_', "")
            .parse::<u64>()
            .ok();
        Some(r)
    }

    pub(super) fn form_team(&self, cx: &App) -> Option<Team> {
        let Some(Draft {
            item: Item::Team(t),
            ..
        }) = &self.draft
        else {
            return None;
        };
        let text = |f: &Entity<TextField>| f.read(cx).text().to_string();
        let mut t = t.clone();
        t.name = text(&self.inputs.name).trim().to_string();
        t.description = text(&self.inputs.description).trim().to_string();
        t.budget_tokens = text(&self.inputs.budget)
            .trim()
            .replace('_', "")
            .parse::<u64>()
            .ok();
        t.max_concurrent = text(&self.inputs.concurrency).trim().parse::<usize>().ok();
        if t.mode != "review" {
            t.executor = None;
        }
        Some(t)
    }

    /// Names of the roles that exist (project replaces global by name).
    fn role_names(&self) -> Vec<String> {
        self.roles_known().into_iter().map(|r| r.name).collect()
    }

    pub(super) fn roles_known(&self) -> Vec<Role> {
        let mut out: Vec<Role> = Vec::new();
        // project first so it wins
        for e in self
            .roles
            .iter()
            .filter(|e| e.scope == Scope::Project)
            .chain(self.roles.iter().filter(|e| e.scope == Scope::Global))
        {
            if let Ok(r) = &e.item
                && !out.iter().any(|x| x.name.eq_ignore_ascii_case(&r.name))
            {
                out.push(r.clone());
            }
        }
        out
    }

    pub(super) fn issues(&self, cx: &App) -> Vec<Issue> {
        let Some(d) = &self.draft else {
            return Vec::new();
        };
        match &d.item {
            Item::Role(_) => {
                let Some(r) = self.form_role(cx) else {
                    return Vec::new();
                };
                let taken: Vec<String> = self
                    .roles
                    .iter()
                    .filter(|e| e.scope == d.scope && Some(&e.path) != d.origin.as_ref())
                    .filter_map(|e| e.item.as_ref().ok().map(|r| r.name.clone()))
                    .collect();
                validate_role(&r, &taken)
            }
            Item::Team(_) => {
                let Some(t) = self.form_team(cx) else {
                    return Vec::new();
                };
                let taken: Vec<String> = self
                    .teams
                    .iter()
                    .filter(|e| e.scope == d.scope && Some(&e.path) != d.origin.as_ref())
                    .filter_map(|e| e.item.as_ref().ok().map(|t| t.name.clone()))
                    .collect();
                validate_team(&t, &taken, &self.role_names())
            }
        }
    }

    fn dir_for(&self, scope: Scope, role: bool) -> Option<PathBuf> {
        let base = match scope {
            Scope::Global => self.data_dir.clone(),
            Scope::Project => self.project_root.clone()?,
        };
        Some(if role {
            teams::roles_dir(&base, scope)
        } else {
            teams::teams_dir(&base, scope)
        })
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.draft.clone() else { return };
        self.attempted = true;
        if !self.issues(cx).is_empty() {
            self.notice = Some(("Corrige los campos marcados antes de guardar.".into(), true));
            cx.notify();
            return;
        }
        let is_role = matches!(d.item, Item::Role(_));
        let Some(dir) = self.dir_for(d.scope, is_role) else {
            self.notice = Some(("No hay proyecto abierto para este ámbito.".into(), true));
            cx.notify();
            return;
        };
        let (name, text) = match &d.item {
            Item::Role(_) => {
                let mut r = self.form_role(cx).unwrap_or_default();
                // a role never asks for more than Delegación allows
                if let Some(p) = r.permission.clone() {
                    r.permission =
                        Some(profiles::clamp_permission(&p, &self.limits.max_permission).0);
                }
                let n = r.name.clone();
                (n, teams::role_to_toml(&r))
            }
            Item::Team(_) => {
                let t = self.form_team(cx).unwrap_or_default();
                (t.name.clone(), teams::team_to_toml(&t))
            }
        };
        let target = dir.join(format!("{}.toml", profiles::slug(&name)));
        if target.exists() && Some(&target) != d.origin.as_ref() {
            self.notice = Some((
                format!(
                    "Ya existe el archivo {}: usa otro nombre.",
                    target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                true,
            ));
            cx.notify();
            return;
        }
        let origin = d.origin;
        self.notice = Some(("Guardando…".into(), false));
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = teams::write_text(&dir, &name, &text)?;
                    if let Some(old) = origin
                        && old != path
                    {
                        let _ = std::fs::remove_file(old);
                    }
                    Ok::<_, std::io::Error>(path)
                })
                .await;
            this.update(cx, |s, cx| match result {
                Ok(path) => {
                    s.notice = Some((format!("Guardado en {}", path.display()), false));
                    if let Some(d) = s.draft.as_mut() {
                        d.origin = Some(path.clone());
                    }
                    s.reload(cx);
                    cx.emit(TeamsEvent::Saved(path));
                    cx.notify();
                }
                Err(e) => {
                    s.notice = Some((format!("No se pudo guardar: {e}"), true));
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    pub(super) fn delete(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        let Some(path) = self.draft.as_ref().and_then(|d| d.origin.clone()) else {
            self.draft = None;
            cx.notify();
            return;
        };
        self.tasks.push(cx.spawn(async move |this, cx| {
            let p = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { std::fs::remove_file(&p) })
                .await;
            this.update(cx, |s, cx| {
                match result {
                    Ok(()) => {
                        s.draft = None;
                        s.notice = Some((format!("Se borró {}", path.display()), false));
                        s.reload(cx);
                        cx.emit(TeamsEvent::Deleted(path));
                    }
                    Err(e) => s.notice = Some((format!("No se pudo borrar: {e}"), true)),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn starter_path(&self, s: &Starter) -> PathBuf {
        let base = if s.is_team {
            teams::teams_dir(&self.data_dir, Scope::Global)
        } else {
            teams::roles_dir(&self.data_dir, Scope::Global)
        };
        base.join(&s.file)
    }

    pub(crate) fn ask_starters(&mut self, cx: &mut Context<Self>) {
        let missing: Vec<String> = self
            .starters
            .iter()
            .filter(|s| !self.starter_path(s).exists())
            .map(|s| s.name.clone())
            .collect();
        if self.starters.is_empty() {
            self.notice = Some((
                "No hay plantillas disponibles en esta compilación.".into(),
                true,
            ));
        } else if missing.is_empty() {
            self.notice = Some(("Las plantillas iniciales ya existen.".into(), false));
        } else {
            self.confirm = Some(Confirm::Starters(missing));
        }
        cx.notify();
    }

    pub(super) fn create_starters(&mut self, cx: &mut Context<Self>) {
        let Some(Confirm::Starters(names)) = self.confirm.take() else {
            return;
        };
        let wanted: Vec<(PathBuf, String)> = self
            .starters
            .iter()
            .filter(|s| names.contains(&s.name))
            .map(|s| (self.starter_path(s), s.text.clone()))
            .collect();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut n = 0usize;
                    for (path, text) in &wanted {
                        // never overwrite what the user has
                        if !path.exists() {
                            if let Some(dir) = path.parent() {
                                std::fs::create_dir_all(dir)?;
                            }
                            std::fs::write(path, text)?;
                            n += 1;
                        }
                    }
                    Ok::<_, std::io::Error>(n)
                })
                .await;
            this.update(cx, |s, cx| {
                s.notice = Some(match result {
                    Ok(n) => (
                        format!("Se crearon {n} plantillas: edítalas o bórralas como quieras."),
                        false,
                    ),
                    Err(e) => (format!("No se pudieron crear: {e}"), true),
                });
                s.reload(cx);
            })
            .ok();
        }));
        cx.notify();
    }
}
