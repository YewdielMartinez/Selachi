use super::*;

fn field(theme: Theme, placeholder: &str, cx: &mut Context<ProfilesEditor>) -> Entity<TextField> {
    let placeholder = placeholder.to_string();
    cx.new(|cx| TextField::new(theme, cx).placeholder(placeholder))
}

fn area(
    theme: Theme,
    placeholder: &str,
    lines: usize,
    cx: &mut Context<ProfilesEditor>,
) -> Entity<TextField> {
    let placeholder = placeholder.to_string();
    cx.new(|cx| {
        TextField::area(theme, cx)
            .lines(lines, 10)
            .enter_mode(EnterMode::Newline)
            .placeholder(placeholder)
    })
}

impl ProfilesEditor {
    /// `data_dir` is `%APPDATA%\Selachi` (the global profiles live in `data_dir\agents`).
    pub fn new(theme: Theme, data_dir: impl Into<PathBuf>, cx: &mut Context<Self>) -> Self {
        let inputs = Inputs {
            name: field(theme, "Revisor de seguridad", cx),
            description: field(theme, "Qué hace y cuándo conviene usarlo", cx),
            acp: field(theme, "comando --acp", cx),
            model: field(theme, "por defecto del agente", cx),
            timeout: field(theme, "15", cx),
            budget: field(theme, "sin límite", cx),
            instructions: cx.new(|cx| {
                TextField::area(theme, cx)
                    .lines(6, 14)
                    .enter_mode(EnterMode::Newline)
                    .placeholder("Prompt de sistema o prefijo en Markdown")
            }),
            allow: field(theme, "Añadir herramienta permitida (Enter)", cx),
            deny: field(theme, "Añadir herramienta prohibida (Enter)", cx),
            command: field(
                theme,
                "Añadir comando permitido, p. ej. cargo * (Enter)",
                cx,
            ),
            context: field(theme, "Buscar un archivo del proyecto…", cx),
            write_scope: area(
                theme,
                "Un glob por línea, p. ej. crates/api/** o tests/**",
                3,
                cx,
            ),
            checks: area(
                theme,
                "Un comando por línea, p. ej. cargo check --workspace",
                3,
                cx,
            ),
            task: cx.new(|cx| TextField::new(theme, cx).with_text(SAMPLE_TASK)),
            import: field(theme, "C:\\ruta\\perfil.toml o .claude\\agents\\x.md", cx),
        };
        let mut subs = Vec::new();
        let text_inputs: [(&'static str, Entity<TextField>); 10] = [
            ("name", inputs.name.clone()),
            ("description", inputs.description.clone()),
            ("acp", inputs.acp.clone()),
            ("model", inputs.model.clone()),
            ("timeout", inputs.timeout.clone()),
            ("budget_tokens", inputs.budget.clone()),
            ("instructions", inputs.instructions.clone()),
            ("write_scope", inputs.write_scope.clone()),
            ("checks", inputs.checks.clone()),
            ("task", inputs.task.clone()),
        ];
        for (key, f) in text_inputs {
            subs.push(cx.subscribe(&f, move |this, _, ev: &TextFieldEvent, cx| {
                if matches!(ev, TextFieldEvent::Changed) {
                    if key != "task"
                        && let Some(d) = this.draft.as_mut()
                    {
                        d.dirty = true;
                    }
                    cx.notify();
                }
            }));
        }
        for (list, f) in [
            ("allowed_tools", inputs.allow.clone()),
            ("denied_tools", inputs.deny.clone()),
            ("allowed_commands", inputs.command.clone()),
            ("context_files", inputs.context.clone()),
        ] {
            subs.push(
                cx.subscribe(&f, move |this, input, ev: &TextFieldEvent, cx| match ev {
                    TextFieldEvent::Submit => {
                        let text = input.read(cx).text().trim().to_string();
                        this.add_item(list, &text, cx);
                    }
                    TextFieldEvent::Changed if list == "context_files" => {
                        this.add_errors.remove("context_files");
                        this.refresh_suggestions(cx);
                        cx.notify();
                    }
                    TextFieldEvent::Changed => {
                        this.add_errors.remove(list);
                        cx.notify();
                    }
                    _ => {}
                }),
            );
        }
        Self {
            theme,
            data_dir: data_dir.into(),
            project_root: None,
            limits: Limits::default(),
            narrow: false,
            entries: Vec::new(),
            loaded: false,
            draft: None,
            inputs,
            selects: HashMap::new(),
            notice: None,
            confirm: None,
            row_menus: RowMenus::new(),
            attempted: false,
            show_dry_run: false,
            show_import: false,
            add_errors: HashMap::new(),
            files: None,
            files_for: None,
            suggestions: Vec::new(),
            memory_info: None,
            show_install: false,
            catalog: agents_driver::catalog::Catalog::default(),
            models_busy: None,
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

    /// The project the "Proyecto" scope points at (`None`: only global profiles).
    pub fn set_project(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.project_root != root {
            self.project_root = root;
            self.files = None;
            self.files_for = None;
            if self
                .draft
                .as_ref()
                .is_some_and(|d| d.scope == Scope::Project)
                && self.project_root.is_none()
                && let Some(d) = self.draft.as_mut()
            {
                d.scope = Scope::Global;
            }
            self.memory_info = None;
            if self.loaded {
                self.reload(cx);
            }
            if self.draft.is_some() {
                self.refresh_memory(cx);
            }
            cx.notify();
        }
    }

    /// The Delegación limits (permission maximum, timeout, depth).
    pub fn set_limits(&mut self, limits: Limits, cx: &mut Context<Self>) {
        if self.limits != limits {
            self.limits = limits;
            self.clamp_draft_permission();
            cx.notify();
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|(t, _)| t.as_str())
    }

    pub fn has_draft(&self) -> bool {
        self.draft.is_some()
    }

    /// Opens the profile named `name` (case-insensitive) for editing, as a click on its row does.
    pub fn open_profile(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        match self
            .entries
            .iter()
            .position(|e| e.title().eq_ignore_ascii_case(name))
        {
            Some(i) => {
                self.select_entry(i, cx);
                true
            }
            None => false,
        }
    }

    /// Shows or hides the dry run ("Prueba en seco").
    pub fn set_dry_run(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.show_dry_run != on {
            self.show_dry_run = on;
            cx.notify();
        }
    }

    /// Reads the profile folders off the UI thread (nothing is polled: the host calls this, and the
    /// editor itself after every write).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_catalog(cx);
        let global = profiles::global_dir(&self.data_dir);
        let project = self.project_root.as_deref().map(profiles::project_dir);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let entries = cx
                .background_executor()
                .spawn(async move {
                    let mut all = profiles::scan_dir(&global, Scope::Global);
                    if let Some(p) = project {
                        all.extend(profiles::scan_dir(&p, Scope::Project));
                    }
                    all
                })
                .await;
            this.update(cx, |s, cx| {
                s.entries = entries;
                s.loaded = true;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Reads the cached model catalog (a file read: it never starts an agent).
    fn load_catalog(&mut self, cx: &mut Context<Self>) {
        let dir = self.data_dir.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let catalog = cx
                .background_executor()
                .spawn(async move { agents_driver::catalog::load(&dir) })
                .await;
            this.update(cx, |s, cx| {
                s.catalog = catalog;
                cx.notify();
            })
            .ok();
        }));
    }

    /// «Actualizar lista»: asks the agent itself for its models (a background task, started only by
    /// this click) and stores the answer in the shared catalog.
    pub(super) fn refresh_models(&mut self, agent: &str, cx: &mut Context<Self>) {
        if self.models_busy.is_some() {
            return;
        }
        self.models_busy = Some(agent.to_string());
        cx.notify();
        let (dir, name) = (self.data_dir.clone(), agent.to_string());
        self.tasks.push(cx.spawn(async move |this, cx| {
            let catalog = cx
                .background_executor()
                .spawn(async move {
                    agents_driver::catalog::refresh(
                        &dir,
                        &name,
                        agents_driver::catalog::FETCH_TIMEOUT,
                    );
                    agents_driver::catalog::load(&dir)
                })
                .await;
            this.update(cx, |s, cx| {
                s.catalog = catalog;
                s.models_busy = None;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Reads the draft's memory file (its size) once, off the UI thread: when the draft opens,
    /// after saving and when the project or the switch changes. Never per frame.
    pub(super) fn refresh_memory(&mut self, cx: &mut Context<Self>) {
        let target = self.draft.as_ref().and_then(|d| {
            if !d.profile.memory {
                return None;
            }
            let root = self.project_root.as_ref()?;
            let typed = self.inputs.name.read(cx).text().trim().to_string();
            let name = if typed.is_empty() {
                d.profile.name.trim().to_string()
            } else {
                typed
            };
            (!name.is_empty()).then(|| profiles::memory_path(root, &name))
        });
        self.memory_info = None;
        let Some(path) = target else {
            cx.notify();
            return;
        };
        let read = path.clone();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let bytes = cx
                .background_executor()
                .spawn(async move { std::fs::metadata(&read).ok().map(|m| m.len()) })
                .await;
            this.update(cx, |s, cx| {
                s.memory_info = Some(MemoryInfo { path, bytes });
                cx.notify();
            })
            .ok();
        }));
    }

    /// Loads the list the first time the section is shown.
    pub fn ensure_loaded(&mut self, cx: &mut Context<Self>) {
        if !self.loaded {
            self.reload(cx);
        }
    }

    /// Opens a new profile (optionally seeded: "Duplicar como perfil" from the map).
    pub fn start_new(&mut self, seed: Option<Profile>, cx: &mut Context<Self>) {
        let profile = seed.unwrap_or_default();
        self.open_draft(
            Draft {
                profile,
                scope: Scope::Global,
                origin: None,
                dirty: true,
            },
            cx,
        );
    }

    /// The profile as the form holds it now, and what is wrong with the numbers typed.
    pub fn form_profile(&self, cx: &App) -> (Profile, Vec<Issue>) {
        let Some(d) = &self.draft else {
            return (Profile::default(), Vec::new());
        };
        let text = |f: &Entity<TextField>| f.read(cx).text().to_string();
        let mut p = d.profile.clone();
        let mut issues = Vec::new();
        p.name = text(&self.inputs.name).trim().to_string();
        p.description = text(&self.inputs.description).trim().to_string();
        if p.agent.starts_with("acp:") || p.agent == "acp" {
            p.agent = format!("acp:{}", text(&self.inputs.acp).trim());
        }
        p.model = Some(text(&self.inputs.model).trim().to_string()).filter(|m| !m.is_empty());
        p.instructions = text(&self.inputs.instructions);
        p.write_scope = lines(&text(&self.inputs.write_scope));
        p.checks = lines(&text(&self.inputs.checks));
        let t = text(&self.inputs.timeout);
        p.timeout = if t.trim().is_empty() {
            None
        } else {
            match parse_number(&t) {
                Ok(min) if min > 0.0 => Some((min * 60.0).round() as u64),
                _ => {
                    issues.push(Issue {
                        field: "timeout",
                        message: "Escribe los minutos (por ejemplo 15 o 7,5).".into(),
                    });
                    None
                }
            }
        };
        let b = text(&self.inputs.budget);
        p.budget_tokens = if b.trim().is_empty() {
            None
        } else {
            match b.trim().replace(['.', ' '], "").parse::<u64>() {
                Ok(n) => Some(n),
                Err(_) => {
                    issues.push(Issue {
                        field: "budget_tokens",
                        message: "Escribe un número entero de tokens.".into(),
                    });
                    None
                }
            }
        };
        (p, issues)
    }

    /// Every problem of the form (typed numbers included).
    pub fn issues(&self, cx: &App) -> Vec<Issue> {
        let Some(d) = &self.draft else {
            return Vec::new();
        };
        let (p, mut issues) = self.form_profile(cx);
        issues.extend(profiles::validate(&p, &self.taken_names(d)));
        issues
    }

    fn taken_names(&self, d: &Draft) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.scope == d.scope && Some(&e.path) != d.origin.as_ref())
            .filter_map(|e| e.profile.as_ref().ok().map(|p| p.name.clone()))
            .collect()
    }

    // ----- draft ------------------------------------------------------------------------------

    fn all_inputs(&self) -> Vec<Entity<TextField>> {
        let i = &self.inputs;
        vec![
            i.name.clone(),
            i.description.clone(),
            i.acp.clone(),
            i.model.clone(),
            i.timeout.clone(),
            i.budget.clone(),
            i.instructions.clone(),
            i.allow.clone(),
            i.deny.clone(),
            i.command.clone(),
            i.context.clone(),
            i.write_scope.clone(),
            i.checks.clone(),
            i.task.clone(),
            i.import.clone(),
        ]
    }

    pub(super) fn open_draft(&mut self, mut d: Draft, cx: &mut Context<Self>) {
        let p = &d.profile;
        let set = |f: &Entity<TextField>, t: &str, cx: &mut Context<Self>| {
            f.update(cx, |f, cx| f.set_text(t, cx))
        };
        set(&self.inputs.name, &p.name, cx);
        set(&self.inputs.description, &p.description, cx);
        set(
            &self.inputs.acp,
            p.agent.strip_prefix("acp:").unwrap_or(""),
            cx,
        );
        set(&self.inputs.model, p.model.as_deref().unwrap_or(""), cx);
        set(
            &self.inputs.timeout,
            &p.timeout
                .map(crate::delegation_ui::minutes_text)
                .unwrap_or_default(),
            cx,
        );
        set(
            &self.inputs.budget,
            &p.budget_tokens.map(|b| b.to_string()).unwrap_or_default(),
            cx,
        );
        set(&self.inputs.instructions, &p.instructions, cx);
        set(&self.inputs.write_scope, &p.write_scope.join("\n"), cx);
        set(&self.inputs.checks, &p.checks.join("\n"), cx);
        for f in [
            &self.inputs.allow,
            &self.inputs.deny,
            &self.inputs.command,
            &self.inputs.context,
        ] {
            set(f, "", cx);
        }
        if d.scope == Scope::Project && self.project_root.is_none() {
            d.scope = Scope::Global;
        }
        self.draft = Some(d);
        self.clamp_draft_permission();
        self.attempted = false;
        self.confirm = None;
        self.add_errors.clear();
        self.suggestions.clear();
        self.show_dry_run = false;
        self.refresh_memory(cx);
        cx.notify();
    }

    /// A profile never gets more than Delegación allows: lower it and say so.
    pub(super) fn clamp_draft_permission(&mut self) {
        let max = self.limits.max_permission.clone();
        if let Some(d) = self.draft.as_mut() {
            let (perm, clamped) = profiles::clamp_permission(&d.profile.permission, &max);
            if clamped || d.profile.permission == "full" {
                d.profile.permission = perm.clone();
                d.dirty = true;
                self.notice = Some((
                    format!(
                        "El permiso se bajó a «{}»: es lo máximo que permite Delegación.",
                        profiles::permission_label(&perm)
                    ),
                    false,
                ));
            }
        }
    }

    pub(super) fn select_entry(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(e) = self.entries.get(i).cloned() else {
            return;
        };
        match e.profile {
            Ok(p) => {
                self.notice = None;
                self.open_draft(
                    Draft {
                        profile: p,
                        scope: e.scope,
                        origin: Some(e.path),
                        dirty: false,
                    },
                    cx,
                );
            }
            Err(msg) => {
                self.notice = Some((
                    format!("{} no se puede abrir: {msg}", e.path.display()),
                    true,
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Draft)) {
        if let Some(d) = self.draft.as_mut() {
            f(d);
            d.dirty = true;
        }
        cx.notify();
    }

    pub(super) fn add_item(&mut self, list: &'static str, text: &str, cx: &mut Context<Self>) {
        let text = text.trim();
        if text.is_empty() || self.draft.is_none() {
            return;
        }
        let value = if list == "context_files" {
            match normalize_context_path(text, self.project_root.as_deref()) {
                Some(v) => v,
                None => {
                    self.add_errors.insert(
                        list,
                        "Solo archivos dentro de la carpeta del proyecto.".to_string(),
                    );
                    cx.notify();
                    return;
                }
            }
        } else if list == "allowed_commands" {
            let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if let Some(why) = profiles::command_pattern_error(&one_line) {
                self.add_errors.insert(list, why.to_string());
                cx.notify();
                return;
            }
            one_line
        } else {
            text.to_string()
        };
        self.add_errors.remove(list);
        self.edit(cx, |d| {
            let v = match list {
                "allowed_tools" => &mut d.profile.allowed_tools,
                "denied_tools" => &mut d.profile.denied_tools,
                "allowed_commands" => &mut d.profile.allowed_commands,
                _ => &mut d.profile.context_files,
            };
            if !v.iter().any(|x| x.eq_ignore_ascii_case(&value)) {
                v.push(value);
            }
        });
        let input = match list {
            "allowed_tools" => &self.inputs.allow,
            "denied_tools" => &self.inputs.deny,
            "allowed_commands" => &self.inputs.command,
            _ => &self.inputs.context,
        };
        input.update(cx, |f, cx| f.set_text("", cx));
        self.suggestions.clear();
    }

    pub(super) fn remove_item(&mut self, list: &'static str, i: usize, cx: &mut Context<Self>) {
        self.edit(cx, |d| {
            let v = match list {
                "allowed_tools" => &mut d.profile.allowed_tools,
                "denied_tools" => &mut d.profile.denied_tools,
                "allowed_commands" => &mut d.profile.allowed_commands,
                _ => &mut d.profile.context_files,
            };
            if i < v.len() {
                v.remove(i);
            }
        });
    }

    /// The picker: files of the project that match what was typed. The list of files is read once
    /// per project, off the UI thread.
    pub(super) fn refresh_suggestions(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project_root.clone() else {
            self.suggestions.clear();
            return;
        };
        if self.files_for.as_ref() != Some(&root) {
            self.files_for = Some(root.clone());
            self.files = None;
            let r = root.clone();
            self.tasks.push(cx.spawn(async move |this, cx| {
                let files = cx
                    .background_executor()
                    .spawn(async move { profiles::project_files(&r, 2000) })
                    .await;
                this.update(cx, |s, cx| {
                    if s.files_for.as_ref() == Some(&root) {
                        s.files = Some(Rc::new(files));
                        s.update_suggestions(cx);
                        cx.notify();
                    }
                })
                .ok();
            }));
            return;
        }
        self.update_suggestions(cx);
    }

    pub(super) fn update_suggestions(&mut self, cx: &App) {
        let q = self.inputs.context.read(cx).text().trim().to_lowercase();
        let have: Vec<String> = self
            .draft
            .as_ref()
            .map(|d| d.profile.context_files.clone())
            .unwrap_or_default();
        self.suggestions = match (&self.files, q.is_empty()) {
            (Some(files), false) => files
                .iter()
                .filter(|f| f.to_lowercase().contains(&q) && !have.contains(f))
                .take(8)
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
    }

    // ----- actions ----------------------------------------------------------------------------

    fn dir_for(&self, scope: Scope) -> Option<PathBuf> {
        match scope {
            Scope::Global => Some(profiles::global_dir(&self.data_dir)),
            Scope::Project => self.project_root.as_deref().map(profiles::project_dir),
        }
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.draft.clone() else { return };
        self.attempted = true;
        let issues = self.issues(cx);
        if !issues.is_empty() {
            self.notice = Some((
                "Corrige los campos marcados antes de guardar.".to_string(),
                true,
            ));
            cx.notify();
            return;
        }
        let (mut p, _) = self.form_profile(cx);
        let (perm, _) = profiles::clamp_permission(&p.permission, &self.limits.max_permission);
        p.permission = perm;
        let Some(dir) = self.dir_for(d.scope) else {
            self.notice = Some(("No hay proyecto abierto para este ámbito.".into(), true));
            cx.notify();
            return;
        };
        let target = dir.join(format!("{}.toml", profiles::slug(&p.name)));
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
        let origin = d.origin.clone();
        let scope = d.scope;
        self.notice = Some(("Guardando…".into(), false));
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // Comments and keys this editor does not know survive the save.
                    let existing = origin
                        .as_ref()
                        .and_then(|old| std::fs::read_to_string(old).ok());
                    let path = profiles::write_profile_merging(&dir, &p, existing.as_deref())?;
                    // renamed or moved: the old file goes away only after the new one exists
                    if let Some(old) = origin
                        && old != path
                    {
                        let _ = std::fs::remove_file(old);
                    }
                    Ok::<_, std::io::Error>((path, p))
                })
                .await;
            this.update(cx, |s, cx| s.saved(result, scope, cx)).ok();
        }));
        cx.notify();
    }

    fn saved(
        &mut self,
        result: std::io::Result<(PathBuf, Profile)>,
        scope: Scope,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((path, profile)) => {
                self.notice = Some((format!("Guardado en {}", path.display()), false));
                self.draft = Some(Draft {
                    profile,
                    scope,
                    origin: Some(path.clone()),
                    dirty: false,
                });
                self.refresh_memory(cx);
                self.reload(cx);
                cx.emit(ProfilesEvent::Saved(path));
            }
            Err(e) => self.notice = Some((format!("No se pudo guardar: {e}"), true)),
        }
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
                        cx.emit(ProfilesEvent::Deleted(path));
                    }
                    Err(e) => s.notice = Some((format!("No se pudo borrar: {e}"), true)),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub(super) fn ask_templates(&mut self, cx: &mut Context<Self>) {
        let dir = profiles::global_dir(&self.data_dir);
        let missing: Vec<String> = profiles::templates()
            .into_iter()
            .filter(|t| {
                !dir.join(format!("{}.toml", profiles::slug(&t.name)))
                    .exists()
            })
            .map(|t| t.name)
            .collect();
        if missing.is_empty() {
            self.notice = Some(("Las plantillas iniciales ya existen.".into(), false));
        } else {
            self.confirm = Some(Confirm::Templates(missing));
        }
        cx.notify();
    }

    pub(super) fn create_templates(&mut self, cx: &mut Context<Self>) {
        let Some(Confirm::Templates(names)) = self.confirm.take() else {
            return;
        };
        let dir = profiles::global_dir(&self.data_dir);
        let wanted: Vec<Profile> = profiles::templates()
            .into_iter()
            .filter(|t| names.contains(&t.name))
            .collect();
        self.tasks.push(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut n = 0usize;
                    for p in &wanted {
                        let path = dir.join(format!("{}.toml", profiles::slug(&p.name)));
                        // never overwrite what the user has
                        if !path.exists() {
                            profiles::write_profile(&dir, p)?;
                            n += 1;
                        }
                    }
                    Ok::<_, std::io::Error>(n)
                })
                .await;
            this.update(cx, |s, cx| {
                s.notice = Some(match result {
                    Ok(n) => (format!("Se crearon {n} plantillas."), false),
                    Err(e) => (format!("No se pudieron crear: {e}"), true),
                });
                s.reload(cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// "Instalar perfiles…": the editor writes nothing itself; the host runs
    /// `selachi-agent profiles init --pack <pack>` so the starters have a single owner.
    pub(super) fn install(&mut self, pack: &str, cx: &mut Context<Self>) {
        self.show_install = false;
        let label = match pack {
            "principales" => "los perfiles principales",
            "especializados" => "los perfiles especializados",
            _ => "todos los perfiles",
        };
        self.notice = Some((format!("Instalando {label}…"), false));
        cx.emit(ProfilesEvent::InstallProfiles(pack.to_string()));
        cx.notify();
    }

    /// Copies the TOML of the profile in the form to the clipboard.
    pub(super) fn export(&mut self, cx: &mut Context<Self>) {
        let (p, _) = self.form_profile(cx);
        cx.write_to_clipboard(ClipboardItem::new_string(profiles::to_toml(&p)));
        self.notice = Some(("TOML copiado al portapapeles.".into(), false));
        cx.notify();
    }

    pub(super) fn import_text(&mut self, text: &str, fallback: &str, cx: &mut Context<Self>) {
        let parsed = if text.trim_start().starts_with("---") {
            profiles::from_claude_md(text, fallback)
        } else {
            profiles::from_toml(text)
        };
        match parsed {
            Ok(mut p) => {
                if p.name.trim().is_empty() {
                    p.name = fallback.to_string();
                }
                p.permission =
                    profiles::clamp_permission(&p.permission, &self.limits.max_permission).0;
                self.start_new(Some(p), cx);
                self.show_import = false;
                self.notice = Some((
                    "Importado como borrador: revísalo y pulsa Guardar.".into(),
                    false,
                ));
            }
            Err(e) => self.notice = Some((format!("No se pudo importar: {e}"), true)),
        }
        cx.notify();
    }

    pub(super) fn import_clipboard(&mut self, cx: &mut Context<Self>) {
        match cx.read_from_clipboard().and_then(|c| c.text()) {
            Some(t) if !t.trim().is_empty() => self.import_text(&t, "Importado", cx),
            _ => {
                self.notice = Some(("El portapapeles no tiene texto.".into(), true));
                cx.notify();
            }
        }
    }

    pub(super) fn import_file(&mut self, cx: &mut Context<Self>) {
        let path = PathBuf::from(self.inputs.import.read(cx).text().trim().trim_matches('"'));
        let ext_ok = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("toml") || e.eq_ignore_ascii_case("md"));
        if !ext_ok {
            self.notice = Some(("Elige un archivo .toml o .md.".into(), true));
            cx.notify();
            return;
        }
        match std::fs::read_to_string(&path) {
            Ok(t) => {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Importado".into());
                self.import_text(&t, &stem, cx);
            }
            Err(e) => {
                self.notice = Some((format!("No se pudo leer el archivo: {e}"), true));
                cx.notify();
            }
        }
    }

}
