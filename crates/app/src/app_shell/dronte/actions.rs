//! Actions of the shell towards Dronte apps: results to a draft (`send_attachment`), new chats
//! (`new_chat`), the confirm dialog resolution, `focus`/SQL chips, «Abrir en Dronte», «Ir a
//! Dronte» and `project_opened`. The wiring, open chats, strip and overlay live in the parent
//! module `app_shell::dronte`.

use super::*;

impl AppShell {
    // ------------------------------------------------------------------------------------
    // send_attachment
    // ------------------------------------------------------------------------------------

    pub(super) fn dronte_send_attachment(
        &mut self,
        call: UiCall,
        target: &str,
        attachment: Attachment,
        cx: &mut Context<Self>,
    ) {
        let Some((tab_id, tab)) = self.dronte_find_chat(target, cx) else {
            call.answer(LinkReply::error(
                error_codes::UNKNOWN_TARGET,
                "el chat ya no está abierto",
            ));
            return;
        };
        if attachment.environment == Environment::Production {
            // Before adding it, ask the user: the dialog is painted by `dronte_overlays`.
            self.dronte.pending_production = Some(PendingProduction {
                attachment,
                tab: tab_id,
                call,
                accepted: LinkReply::ack(dronte::ATTACHMENT_ACK),
            });
            cx.notify();
            return;
        }
        self.dronte_write_into_draft(
            tab_id,
            tab,
            attachment,
            call,
            LinkReply::ack(dronte::ATTACHMENT_ACK),
            cx,
        );
    }

    /// Writes the attachment to `<data>/dronte/attachments` off the UI thread, then adds it to the
    /// draft of `tab_id` (never sends) and answers `call` with `reply`.
    fn dronte_write_into_draft(
        &mut self,
        tab_id: TabId,
        _tab: Entity<ChatTab>,
        attachment: Attachment,
        call: UiCall,
        reply: LinkReply,
        cx: &mut Context<Self>,
    ) {
        let rows = attachment.rows.len();
        let alias = self
            .dronte_open_chats(cx)
            .into_iter()
            .find(|chat| chat.tab_id == tab_id)
            .and_then(|chat| chat.project)
            .and_then(|project| self.dronte.link_for(&project).cloned())
            .and_then(|link| link.connection_label);
        cx.spawn(async move |this, cx| {
            let written = cx
                .background_executor()
                .spawn(async move { dronte::write_attachment_file(&attachment, alias.as_deref()) })
                .await;
            let _ = this.update(cx, |shell, cx| match written {
                Ok(path) => {
                    if let Some(chat) = shell
                        .slot(tab_id)
                        .and_then(|s| s.handle.downcast::<ChatTab>())
                    {
                        let composer = chat.read(cx).view().read(cx).composer().clone();
                        composer.update(cx, |composer, cx| {
                            composer.add_dronte_attachment(
                                path,
                                ui_chat::rows_chip_label(rows),
                                cx,
                            );
                        });
                    }
                    if !shell.dronte_tab_visible(tab_id) {
                        shell.dronte_pulse_tab(tab_id, cx);
                    }
                    call.answer(reply);
                }
                Err(error) => {
                    log::warn!("dronte: could not write the attachment file: {error}");
                    call.answer(LinkReply::error(
                        error_codes::INTERNAL,
                        "no se pudo guardar el adjunto",
                    ));
                }
            });
        })
        .detach();
    }

    /// The user answered the production dialog: `add` puts the result in the draft, otherwise
    /// Dronte gets `error permission_denied`.
    pub(super) fn resolve_dronte_production(&mut self, add: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.dronte.pending_production.take() else {
            return;
        };
        cx.notify();
        if !add {
            pending.call.answer(LinkReply::error(
                error_codes::PERMISSION_DENIED,
                "el usuario canceló el resultado de producción",
            ));
            return;
        }
        let Some(tab) = self
            .slot(pending.tab)
            .and_then(|s| s.handle.downcast::<ChatTab>())
        else {
            pending.call.answer(LinkReply::error(
                error_codes::UNKNOWN_TARGET,
                "el chat ya no está abierto",
            ));
            return;
        };
        self.dronte_write_into_draft(
            pending.tab,
            tab,
            pending.attachment,
            pending.call,
            pending.accepted,
            cx,
        );
    }

    // ------------------------------------------------------------------------------------
    // new_chat
    // ------------------------------------------------------------------------------------

    pub(super) fn dronte_new_chat(
        &mut self,
        call: UiCall,
        request: NewChatRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(hub) = self.chat.read(cx).hub() else {
            // The hub opens lazily; this request cannot wait for it.
            self.chat.update(cx, |host, cx| host.ensure(cx));
            call.answer(LinkReply::error(
                error_codes::INTERNAL,
                "el chat todavía no está disponible",
            ));
            return;
        };
        let project = self.dronte_resolve_project(request.project.as_deref(), cx);
        let mut start = hub.read(cx).effective_start();
        if let Some(agent) = request.agent.as_deref().and_then(dronte::parse_agent) {
            start.agent = agent;
            start.model = None;
            start.effort = None;
        }
        let handle = hub.update(cx, |hub, cx| {
            hub.new_thread_tab_with(project.clone(), start, cx)
        });
        let tab_id = handle.id();
        self.add_handle_tab(handle, window, cx);
        let Some(tab) = self
            .slot(tab_id)
            .and_then(|s| s.handle.downcast::<ChatTab>())
        else {
            call.answer(LinkReply::error(
                error_codes::INTERNAL,
                "no se pudo abrir el chat",
            ));
            return;
        };
        if !request.title.trim().is_empty() {
            tab.update(cx, |tab, cx| tab.set_draft_title(request.title.clone(), cx));
        }
        let view = tab.read(cx).view().clone();
        let alias = project
            .as_deref()
            .and_then(|path| self.dronte.link_for(path))
            .and_then(|link| link.connection_label.clone());
        view.update(cx, |view, cx| view.set_dronte_origin(alias, cx));
        if let Some(prompt) = request.prompt.as_deref().filter(|p| !p.trim().is_empty()) {
            view.update(cx, |view, cx| view.debug_compose(prompt, cx));
        }
        let composer = view.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.focus(window, cx));
        // Nothing is sent: the draft waits for the user, like any other draft.
        let chat_id = chat_link_id(None, tab_id);
        let accepted = LinkReply::ack(chat_id);
        match request.attachment {
            Some(attachment) if attachment.environment == Environment::Production => {
                self.dronte.pending_production = Some(PendingProduction {
                    attachment,
                    tab: tab_id,
                    call,
                    accepted,
                });
                cx.notify();
            }
            Some(attachment) => {
                self.dronte_write_into_draft(tab_id, tab, attachment, call, accepted, cx);
            }
            None => call.answer(accepted),
        }
    }

    /// Existing project for `name` (label, folder name or an open chat's project), else `None`
    /// (the hub opens in its default project).
    fn dronte_resolve_project(&self, name: Option<&str>, cx: &gpui::App) -> Option<PathBuf> {
        let name = name?.trim();
        if name.is_empty() {
            return None;
        }
        let as_path = PathBuf::from(name);
        if as_path.is_dir() {
            return Some(as_path);
        }
        let matches = |label: &str, path: &Path| {
            label.eq_ignore_ascii_case(name)
                || path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
        };
        if let Some(known) = self
            .spaces
            .known
            .iter()
            .find(|k| matches(&k.label, &k.path))
        {
            return Some(known.path.clone());
        }
        self.dronte_open_chats(cx)
            .into_iter()
            .filter_map(|chat| chat.project)
            .find(|path| crate::grouping::project_name(path).eq_ignore_ascii_case(name))
    }

    pub(super) fn dronte_focus(
        &mut self,
        context: Option<FocusContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.activate_window();
        let Some(context) = context else {
            return;
        };
        let Some(sql) = context.sql.filter(|s| !s.trim().is_empty()) else {
            return;
        };
        let Some(tab) = self.active_chat_tab(cx) else {
            return;
        };
        let alias = context.connection_label.filter(|a| !a.trim().is_empty());
        let composer = tab.read(cx).view().read(cx).composer().clone();
        cx.spawn(async move |_this, cx| {
            let written = cx
                .background_executor()
                .spawn(async move { dronte::write_sql_note(&sql) })
                .await;
            match written {
                Ok(path) => {
                    let label = match alias {
                        Some(alias) => format!("SQL de Dronte · {alias}"),
                        None => "SQL de Dronte".to_string(),
                    };
                    let _ = composer.update(cx, |composer, cx| {
                        composer.add_dronte_attachment(path, label, cx)
                    });
                }
                Err(error) => log::warn!("dronte: could not write the SQL note: {error}"),
            }
        })
        .detach();
    }

    // ------------------------------------------------------------------------------------
    // Selachi -> Dronte: open_in_dronte, focus, project_opened
    // ------------------------------------------------------------------------------------

    /// «Abrir en Dronte» of a SQL code block: sends the SQL to Dronte in a new tab (never runs it)
    /// with the connection linked to the chat's project, when known.
    pub(in crate::app_shell) fn dronte_open_in_dronte(
        &mut self,
        sql: String,
        root: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let root = root.or_else(|| {
            self.dronte_open_chats(cx)
                .into_iter()
                .find(|chat| chat.focused)
                .and_then(|chat| chat.project)
        });
        let connection = root
            .as_deref()
            .and_then(|path| self.dronte.link_for(path))
            .and_then(|link| link.connection_label.clone());
        self.dronte_open_sql(sql, connection, cx);
    }

    /// Sends `sql` to Dronte in a new tab with `connection` (only a suggested alias; never
    /// executes it) and reports the outcome in the inline hint.
    /// Palette «Ir a Dronte»: brings Dronte to the front (`focus` with no context).
    pub(in crate::app_shell) fn dronte_focus_app(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.dronte.service() else {
            self.show_hint(Hint::text("Abre Dronte para usar esto"), cx);
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.focus() })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |shell, cx| {
                    shell.show_hint(Hint::text(dronte::link_error_message(&error)), cx)
                });
            }
        })
        .detach();
    }

    /// Sends `project_opened {name, path}` once per project change (never repeated while the same
    /// project stays selected) and stores Dronte's `ProjectLink`.
    pub(in crate::app_shell) fn dronte_project_changed(&mut self, cx: &mut Context<Self>) {
        if !self.config.dronte.enabled {
            return;
        }
        let root = self.projects.selected.clone();
        let alias = root
            .as_deref()
            .and_then(|path| self.dronte.link_for(path))
            .and_then(|link| link.connection_label.clone());
        self.dronte.shared.set_linked(alias);
        let Some(root) = root else {
            return;
        };
        if self
            .dronte
            .project_sent
            .as_deref()
            .is_some_and(|sent| crate::paths::same_path(sent, &root))
        {
            return;
        }
        let Some(service) = self.dronte.service() else {
            return;
        };
        self.dronte.project_sent = Some(root.clone());
        let name = crate::grouping::project_name(&root);
        let path = root.display().to_string();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { service.project_opened(&name, &path) })
                .await;
            let _ = this.update(cx, |shell, cx| match result {
                Ok(link) => {
                    if shell
                        .projects
                        .selected
                        .as_deref()
                        .is_some_and(|sel| crate::paths::same_path(sel, &root))
                    {
                        shell
                            .dronte
                            .shared
                            .set_linked(link.connection_label.clone());
                    }
                    shell.dronte.links.insert(root, link);
                    shell.refresh_dronte_strip(cx);
                    shell.refresh(cx);
                }
                Err(dronte_link::LinkError::DronteAbsent) => {
                    // Not linked yet: forget the attempt so Dronte's next hello retries it.
                    if shell
                        .dronte
                        .project_sent
                        .as_deref()
                        .is_some_and(|sent| crate::paths::same_path(sent, &root))
                    {
                        shell.dronte.project_sent = None;
                    }
                }
                Err(error) => log::warn!("dronte: project_opened failed: {error}"),
            });
        })
        .detach();
    }
}
