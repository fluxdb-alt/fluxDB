impl NavicatMain {
    fn fail_ai_table_page(
        &mut self,
        request: &fluxdb_app::AiTablePageRequest,
        code: &'static str,
        cx: &mut Context<Self>,
    ) {
        request.complete(Err(code));
        self.ai_chat.table_page_request = None;
        self.show_message(
            localize_backend_error_text(code),
            AppMessageKind::Warning,
            cx,
        );
    }

    fn apply_ai_table_page(
        &mut self,
        request: std::sync::Arc<fluxdb_app::AiTablePageRequest>,
        cx: &mut Context<Self>,
    ) {
        if !request.active()
            || !self
                .ai_chat
                .running
                .as_ref()
                .is_some_and(|job| job.turn_id == request.turn_id)
        {
            self.fail_ai_table_page(&request, "page_query_cancelled", cx);
            return;
        }
        if self.ai_chat.table_page_task.is_some() {
            self.fail_ai_table_page(&request, "page_query_busy", cx);
            return;
        }
        self.ai_chat.table_page_request = Some(request.clone());
        if let fluxdb_app::AiTablePageAction::Open(path) = &request.action {
            let path = path.clone();
            let source = self
                .controller
                .state()
                .connections
                .iter()
                .find(|c| c.config.id == path.connection_id);
            if !source.is_some_and(|c| {
                request.allows(path.connection_id) && request.matches_connection(&c.config)
            }) || self.connecting_connections.contains(&path.connection_id)
            {
                self.fail_ai_table_page(&request, "page_query_unavailable", cx);
                return;
            }
            let event = self.dispatch(fluxdb_app::AppCommand::OpenDataEditor(path.clone()), cx);
            if !matches!(
                event,
                fluxdb_app::AppEvent::TabOpened(_) | fluxdb_app::AppEvent::TabActivated(_)
            ) {
                self.fail_ai_table_page(&request, "page_query_failed", cx);
                return;
            }
            self.ai_chat.table_page_request = None;
            self.controller.bind_ai_table_target(&path);
            self.pilot_publish_active_page(cx);
            request.complete(Ok(serde_json::json!({
                "opened": true,
                "connection_id": path.connection_id.0,
                "name": path.name,
                "kind": format!("{:?}", path.kind),
            })));
            cx.notify();
            return;
        }
        if let fluxdb_app::AiTablePageAction::Find(name) = &request.action {
            let configs = request.configs();
            let find_name = name.clone();
            let cancel = request.cancel_flag();
            let controller = self.controller.clone();
            self.ai_chat.table_page_task = Some(cx.spawn(async move |view, cx| {
                let result = cx
                    .background_spawn(async move {
                        controller.find_table_in_connections(&configs, &find_name, &cancel)
                    })
                    .await;
                let _ = view.update(cx, |this, cx| {
                    this.ai_chat.table_page_task = None;
                    this.ai_chat.table_page_request = None;
                    match result {
                        Ok(value) => request.complete(Ok(value)),
                        Err(code) => this.fail_ai_table_page(&request, code, cx),
                    }
                    cx.notify();
                });
            }));
            cx.notify();
            return;
        }
        let fluxdb_app::AiTablePageAction::Browse {
            connection_id,
            parent,
            offset,
        } = &request.action
        else {
            return;
        };
        let connection_id = *connection_id;
        let parent = parent.clone();
        let offset = *offset;
        let source = self
            .controller
            .state()
            .connections
            .iter()
            .find(|c| c.config.id == connection_id);
        if !source
            .is_some_and(|c| request.allows(connection_id) && request.matches_connection(&c.config))
            || self.connecting_connections.contains(&connection_id)
        {
            self.fail_ai_table_page(&request, "page_query_unavailable", cx);
            return;
        }
        let was_connected = source.expect("validated connection").connected;
        let active_tab = self.controller.state().active_tab;
        self.connecting_connections.insert(connection_id);
        let mut controller = self.controller.clone();
        let command = AppCommand::BrowseAiTableObjects {
            connection_id,
            parent,
        };
        self.ai_chat.table_page_task = Some(cx.spawn(async move |view, cx| {
            let event = cx.background_spawn(async move { controller.dispatch(command) }).await;
            let _ = view.update(cx, |this, cx| {
                this.ai_chat.table_page_task = None;
                this.ai_chat.table_page_request = None;
                this.connecting_connections.remove(&connection_id);
                let unchanged = this.controller.state().connections.iter().find(|c|c.config.id == connection_id)
                    .is_some_and(|c| request.matches_connection(&c.config) && c.connected == was_connected);
                if !request.active() || !unchanged || this.controller.state().active_tab != active_tab {
                    this.fail_ai_table_page(&request, "page_query_conflict", cx);
                    return;
                }
                match event {
                    AppEvent::AiTableObjectsLoaded { connection_id, parent, objects } => {
                        let total = objects.len();
                        let items = objects.iter().skip(offset).take(50).map(|object| serde_json::json!({
                            "path":object.path,
                            "comment":object.comment.as_ref().map(|s|s.chars().take(256).collect::<String>())
                        })).collect::<Vec<_>>();
                        let event = this.controller.dispatch(AppCommand::FinishAiTableObjects {
                            connection_id, parent:parent.clone(), objects,
                        });
                        if matches!(event, AppEvent::Failed(_)) {
                            this.fail_ai_table_page(&request, "page_query_failed", cx);
                            return;
                        }
                        this.show_connection_browser = true;
                        if let Some(parent) = parent {
                            this.expand_ai_table_path(&parent);
                            let database = parent.database.as_deref().unwrap_or(&parent.name);
                            this.loaded_database_children.insert(object_group_children_key(connection_id, database, parent.schema.as_deref()));
                        }
                        request.complete(Ok(serde_json::json!({"items":items,"total":total,
                            "next_offset":(offset.saturating_add(50)<total).then_some(offset.saturating_add(50)),
                            "scope":"侧边栏对象元数据，不包含数据行"})));
                        cx.notify();
                    }
                    AppEvent::Failed(error) => {
                        this.show_message(localize_backend_error_text(&error.message), AppMessageKind::Error, cx);
                        request.complete(Err("page_query_failed"));
                    }
                    _ => this.fail_ai_table_page(&request, "page_query_failed", cx),
                }
            });
        }));
        cx.notify();
    }

    fn expand_ai_table_path(&mut self, object: &ObjectPath) {
        if let Some(group_id) = self
            .controller
            .state()
            .sidebar_layout
            .connection_group(object.connection_id)
            && self
                .controller
                .state()
                .sidebar_layout
                .groups
                .iter()
                .any(|group| group.id == group_id && group.collapsed)
        {
            self.controller
                .dispatch(AppCommand::ToggleConnectionGroup(group_id));
        }
        let database = object.database.as_deref().unwrap_or("main");
        self.expanded_databases
            .insert(database_tree_key(object.connection_id, database), true);
        if let Some(schema) = object.schema.as_deref() {
            self.expanded_databases.insert(
                schema_tree_key(object.connection_id, database, schema),
                true,
            );
        }
        for group in [ObjectGroup::Tables, ObjectGroup::Views] {
            self.expanded_object_groups.insert(
                object_group_tree_key_scoped(
                    object.connection_id,
                    database,
                    object.schema.as_deref(),
                    group,
                ),
                true,
            );
        }
    }
}
