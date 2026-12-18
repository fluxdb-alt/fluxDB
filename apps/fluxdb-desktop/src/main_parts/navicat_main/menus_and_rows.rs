impl NavicatMain {
    /// 侧边栏「查询」节点右键：与其他右键菜单互斥，统一走视口收敛。
    fn show_saved_query_context_menu(
        &mut self,
        query_id: u64,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = clamp_context_menu_position(position, 168., context_menu_height(2., 0.), window);
        self.close_context_menus(cx);
        self.saved_query_context_menu = Some(SavedQueryContextMenu { query_id, position });
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_connection_context_menu(
        &mut self,
        connection_id: ConnectionId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_group.is_some() {
            self.confirm_rename_group(cx);
        }
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        // 连接菜单此前未做视口收敛，右键底部连接时菜单会超出窗口（与表菜单同类问题）。
        // 注意：项数需与 connection_menu.rs 的 connection_context_menu 渲染保持一致：
        // Redis 8 项、MongoDB 9 项、DuckDB 9 项、其他 SQL 15 项；已分组再多 1 项（取消分组）。
        let state = self.controller.state();
        let connection = state
            .connections
            .iter()
            .find(|connection| connection.config.id == connection_id);
        let kind = connection.map(|connection| connection.config.kind);
        let is_redis = kind == Some(DatabaseKind::Redis);
        let is_mongo = kind == Some(DatabaseKind::MongoDb);
        let is_duckdb = kind == Some(DatabaseKind::DuckDb);
        let grouped = state.sidebar_layout.is_connection_grouped(connection_id);
        // MongoDB 保留「新建数据库」，去掉新建查询 / 用户 / 执行 SQL 文件 / 选择显示数据库，
        // 加上「显示连接信息」「查看性能指标」：净 9 项。
        let items = if is_redis {
            8.
        } else if is_mongo {
            9.
        } else if is_duckdb {
            9.
        } else {
            15.
        } + i32::from(grouped) as f32;
        let clamped_position = clamp_context_menu_position(
            position,
            230.,
            connection_menu_height(items, 2.),
            window,
        );
        self.connection_context_menu = Some(ConnectionContextMenu {
            connection_id,
            position: clamped_position,
            show_group_submenu: false,
        });
        self.database_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_database_context_menu(
        &mut self,
        mut menu: DatabaseContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        menu.position = clamp_context_menu_position(menu.position, 238., 314., window);
        self.database_context_menu = Some(menu);
        self.schema_context_menu = None;
        self.connection_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_schema_context_menu(
        &mut self,
        mut menu: SchemaContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        menu.position = clamp_context_menu_position(menu.position, 214., 164., window);
        self.schema_context_menu = Some(menu);
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_table_context_menu(
        &mut self,
        mut menu: TableContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        menu.position = clamp_context_menu_position(menu.position, 212., table_context_menu_height(), window);
        self.table_context_menu = Some(menu);
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_collection_context_menu(
        &mut self,
        mut menu: CollectionContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 项数/分隔符数必须与 `collection_context_menu` 渲染一致，否则贴底右键会被裁切。
        menu.position = clamp_context_menu_position(
            menu.position,
            208.,
            collection_context_menu_height(menu.read_only),
            window,
        );
        self.collection_context_menu = Some(menu);
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_table_group_context_menu(
        &mut self,
        mut menu: TableGroupContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        menu.position = clamp_context_menu_position(menu.position, 188., context_menu_height(3., 0.), window);
        self.table_group_context_menu = Some(menu);
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_table_folder_context_menu(
        &mut self,
        mut menu: TableFolderContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        menu.position = clamp_context_menu_position(menu.position, 188., context_menu_height(4., 0.), window);
        self.table_folder_context_menu = Some(menu);
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_tab_context_menu(
        &mut self,
        tab_id: TabId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        self.tab_context_menu = Some(TabContextMenu { tab_id, position });
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_group_context_menu(
        &mut self,
        group_id: ConnectionGroupId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_group.is_some() {
            self.confirm_rename_group(cx);
        }
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        self.group_context_menu = Some(GroupContextMenu { group_id, position });
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.tab_switcher = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_data_cell_context_menu(
        &mut self,
        mut menu: DataCellContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        menu.position = clamp_context_menu_position(menu.position, 238., data_cell_context_menu_height(&menu), window);
        self.data_cell_context_menu = Some(menu);
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_row_context_menu = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn show_data_row_context_menu(
        &mut self,
        mut menu: DataRowContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending_rename_table_folder.is_some() {
            self.confirm_rename_table_folder(cx);
        }
        menu.position = clamp_context_menu_position(menu.position, 196., data_row_context_menu_height(&menu), window);
        self.data_row_context_menu = Some(menu);
        self.connection_context_menu = None;
        self.database_context_menu = None;
        self.schema_context_menu = None;
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_group_context_menu = None;
        self.table_folder_context_menu = None;
        self.tab_context_menu = None;
        self.data_cell_context_menu = None;
        self.group_context_menu = None;
        self.saved_query_context_menu = None;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn set_data_row_context_submenu(
        &mut self,
        tab_id: TabId,
        submenu: Option<DataRowContextSubmenu>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = &mut self.data_row_context_menu else {
            return;
        };
        if menu.tab_id == tab_id && menu.submenu != submenu {
            menu.submenu = submenu;
            cx.notify();
        }
    }

    fn set_table_context_submenu(
        &mut self,
        object_path: ObjectPath,
        submenu: Option<TableContextSubmenu>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = &mut self.table_context_menu else {
            return;
        };
        if menu.object_path == object_path && menu.submenu != submenu {
            menu.submenu = submenu;
            cx.notify();
        }
    }

    fn handle_table_menu_action(
        &mut self,
        action: TableMenuAction,
        object_path: ObjectPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table_context_menu = None;
        self.collection_context_menu = None;
        match action {
            TableMenuAction::TogglePin => {
                let table_key = table_tree_key(&object_path);
                if !self.pinned_tables.remove(&table_key) {
                    self.pinned_tables.insert(table_key);
                }
            }
            TableMenuAction::CopyName => {
                cx.write_to_clipboard(ClipboardItem::new_string(object_path.name));
                self.show_message(tr("app.table.toast.name_copied").as_ref(), AppMessageKind::Success, cx);
            }
            TableMenuAction::SetShortcut => {
                self.open_table_shortcut_dialog_for(object_path, window, cx);
            }
            TableMenuAction::ViewData => {
                self.dispatch(AppCommand::OpenDataEditor(object_path), cx);
            }
            TableMenuAction::OpenErDiagram => {
                self.dispatch(AppCommand::OpenErDiagram(object_path), cx);
            }
            TableMenuAction::Design => {
                self.open_design_table_in_background(object_path, cx);
            }
            TableMenuAction::NewTable => {
                self.dispatch(
                    AppCommand::OpenCreateTable {
                        connection_id: object_path.connection_id,
                        database: object_path.database.clone(),
                        schema: object_path.schema.clone(),
                    },
                    cx,
                );
            }
            TableMenuAction::Refresh => {
                self.refresh_table_object(&object_path, cx);
            }
            TableMenuAction::Rename => {
                self.open_rename_table_modal(object_path, window, cx);
            }
            TableMenuAction::CopyTable => {
                self.open_copy_table_modal(object_path, window, cx);
            }
            TableMenuAction::ImportData => {
                self.open_table_import_wizard(object_path, window, cx);
            }
            TableMenuAction::GenerateData => {
                self.open_data_generation_wizard(object_path, window, cx);
            }
            TableMenuAction::ExportData => {
                self.open_table_data_export_from_object(object_path, cx);
            }
            TableMenuAction::ExportDatabase => {
                self.show_backup_modal_preselect(
                    Some(object_path.connection_id),
                    object_path.database.clone(),
                    None,
                    window,
                    cx,
                );
            }
            TableMenuAction::CopyStructure => {
                self.copy_table_structure(object_path, cx);
            }
            TableMenuAction::Backup => {
                self.show_backup_modal_preselect(
                    Some(object_path.connection_id),
                    object_path.database.clone(),
                    Some(&object_path.name),
                    window,
                    cx,
                );
            }
            TableMenuAction::Drop => {
                self.open_danger_table_modal(object_path, DangerTableAction::Drop, window, cx);
            }
            TableMenuAction::Truncate => {
                self.open_danger_table_modal(object_path, DangerTableAction::Truncate, window, cx);
            }
            TableMenuAction::RemoveFromGroup => {
                self.remove_table_from_group(object_path, cx);
            }
        }
        cx.notify();
    }

    fn handle_collection_menu_action(
        &mut self,
        action: CollectionMenuAction,
        menu: CollectionContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.collection_context_menu = None;
        let object_path = menu.object_path;
        match action {
            CollectionMenuAction::TogglePin => {
                let key = table_tree_key(&object_path);
                if !self.pinned_tables.remove(&key) {
                    self.pinned_tables.insert(key);
                }
            }
            CollectionMenuAction::CopyName => {
                cx.write_to_clipboard(ClipboardItem::new_string(object_path.name.clone()));
                self.show_message(
                    tr("app.table.toast.name_copied").as_ref(),
                    AppMessageKind::Success,
                    cx,
                );
            }
            CollectionMenuAction::Refresh => {
                self.refresh_mongo_collection_object(&object_path, cx);
            }
            CollectionMenuAction::Rename => {
                self.open_rename_collection_modal(object_path, window, cx);
            }
            CollectionMenuAction::Import => {
                self.open_mongo_import_for_object(object_path, cx);
            }
            CollectionMenuAction::Export => {
                self.open_mongo_export_dialog(object_path, window, cx);
            }
            CollectionMenuAction::Drop => {
                self.open_drop_collection_modal(object_path, cx);
            }
        }
        cx.notify();
    }

    fn handle_table_group_menu_action(
        &mut self,
        action: TableGroupMenuAction,
        menu: TableGroupContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table_group_context_menu = None;
        let database_key = database_tree_key(menu.connection_id, &menu.database);
        match action {
            TableGroupMenuAction::NewTable => {
                self.dispatch(
                    AppCommand::OpenCreateTable {
                        connection_id: menu.connection_id,
                        database: Some(menu.database),
                        schema: None,
                    },
                    cx,
                );
            }
            TableGroupMenuAction::NewGroup => {
                let parent_key = table_folder_parent_key(menu.connection_id, &menu.database);
                let group_key =
                    object_group_tree_key(menu.connection_id, &menu.database, ObjectGroup::Tables);
                let folder_name = next_table_folder_name(
                    self.table_folders
                        .get(&parent_key)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                );
                self.expanded_object_groups.insert(group_key, true);
                self.expanded_object_groups
                    .insert(table_folder_tree_key(&parent_key, &folder_name), true);
                self.table_folders
                    .entry(parent_key.clone())
                    .or_default()
                    .push(folder_name.clone());
                self.persist_sidebar_layout();
                self.start_rename_table_folder(parent_key, folder_name, window, cx);
            }
            TableGroupMenuAction::Refresh => {
                let (target, key) = match menu.schema.as_deref() {
                    Some(schema) => (
                        ObjectPath {
                            connection_id: menu.connection_id,
                            database: Some(menu.database.clone()),
                            schema: Some(schema.to_string()),
                            name: schema.to_string(),
                            kind: ObjectKind::Schema,
                        },
                        schema_tree_key(menu.connection_id, &menu.database, schema),
                    ),
                    None => (menu.database_path, database_key),
                };
                self.refresh_database_children(target, key, cx);
                return;
            }
        }
        cx.notify();
    }

    fn handle_table_folder_menu_action(
        &mut self,
        action: TableFolderMenuAction,
        menu: TableFolderContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table_folder_context_menu = None;
        match action {
            TableFolderMenuAction::MoveUp => {
                self.move_table_folder(&menu.parent_key, &menu.name, -1, cx);
            }
            TableFolderMenuAction::MoveDown => {
                self.move_table_folder(&menu.parent_key, &menu.name, 1, cx);
            }
            TableFolderMenuAction::Rename => {
                self.start_rename_table_folder(menu.parent_key, menu.name, window, cx);
            }
            TableFolderMenuAction::Delete => {
                self.delete_table_folder(&menu.parent_key, &menu.name, cx);
            }
        }
        cx.notify();
    }

    fn move_table_folder(
        &mut self,
        parent_key: &str,
        name: &str,
        direction: isize,
        cx: &mut Context<Self>,
    ) {
        let Some(folders) = self.table_folders.get_mut(parent_key) else {
            return;
        };
        move_table_folder_name(folders, name, direction);
        self.persist_sidebar_layout();
        cx.notify();
    }

    fn select_table_folder(&mut self, parent_key: String, name: String, cx: &mut Context<Self>) {
        self.selected_table_folder = Some((parent_key, name));
        cx.notify();
    }

    fn assign_table_to_folder(
        &mut self,
        object_path: ObjectPath,
        parent_key: String,
        folder: String,
        cx: &mut Context<Self>,
    ) {
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_folder_assignments
            .insert(table_tree_key(&object_path), (parent_key, folder));
        self.persist_sidebar_layout();
        cx.notify();
    }

    fn remove_table_from_group(&mut self, object_path: ObjectPath, cx: &mut Context<Self>) {
        self.table_context_menu = None;
        self.collection_context_menu = None;
        self.table_folder_assignments
            .remove(&table_tree_key(&object_path));
        self.persist_sidebar_layout();
        cx.notify();
    }

    fn start_rename_table_folder(
        &mut self,
        parent_key: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_table_folder = Some((parent_key.clone(), name.clone()));
        self.pending_rename_table_folder = Some(PendingRenameTableFolder {
            parent_key,
            original_name: name.clone(),
            name: name.clone(),
        });
        self.table_folder_rename_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_rename_table_folder(&mut self, cx: &mut Context<Self>) {
        self.pending_rename_table_folder = None;
        cx.notify();
    }

    fn confirm_rename_table_folder(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_rename_table_folder.take() else {
            return;
        };
        let name = pending.name.trim();
        if name.is_empty() || name == pending.original_name {
            cx.notify();
            return;
        }
        let Some(folders) = self.table_folders.get_mut(&pending.parent_key) else {
            cx.notify();
            return;
        };
        if folders
            .iter()
            .any(|folder| folder != &pending.original_name && folder == name)
        {
            self.pending_rename_table_folder = Some(pending);
            self.show_message(tr("app.group.error.duplicate").as_ref(), AppMessageKind::Warning, cx);
            return;
        }
        if let Some(folder) = folders
            .iter_mut()
            .find(|folder| **folder == pending.original_name)
        {
            *folder = name.to_string();
            let new_name = name.to_string();
            let old_expanded_key = table_folder_tree_key(&pending.parent_key, &pending.original_name);
            let new_expanded_key = table_folder_tree_key(&pending.parent_key, &new_name);
            if let Some(expanded) = self.expanded_object_groups.remove(&old_expanded_key) {
                self.expanded_object_groups.insert(new_expanded_key, expanded);
            }
            for (parent_key, assigned_folder) in self.table_folder_assignments.values_mut() {
                if parent_key == &pending.parent_key && assigned_folder == &pending.original_name {
                    *assigned_folder = new_name.clone();
                }
            }
            self.selected_table_folder = Some((pending.parent_key, new_name));
            self.persist_sidebar_layout();
        }
        cx.notify();
    }

    fn delete_table_folder(&mut self, parent_key: &str, name: &str, cx: &mut Context<Self>) {
        if let Some(folders) = self.table_folders.get_mut(parent_key) {
            folders.retain(|folder| folder != name);
            if folders.is_empty() {
                self.table_folders.remove(parent_key);
            }
        }
        self.expanded_object_groups
            .remove(&table_folder_tree_key(parent_key, name));
        if self
            .selected_table_folder
            .as_ref()
            .is_some_and(|(selected_parent, selected_name)| {
                selected_parent == parent_key && selected_name == name
            })
        {
            self.selected_table_folder = None;
        }
        if self
            .pending_rename_table_folder
            .as_ref()
            .is_some_and(|pending| pending.parent_key == parent_key && pending.original_name == name)
        {
            self.pending_rename_table_folder = None;
        }
        self.table_folder_assignments.retain(
            |_, (assigned_parent_key, assigned_folder)| {
                !(assigned_parent_key == parent_key && assigned_folder == name)
            },
        );
        self.persist_sidebar_layout();
        cx.notify();
    }

    fn row_fields_for_tab(
        &self,
        tab_id: TabId,
        query_result_page_index: Option<usize>,
        source_row: usize,
    ) -> Option<DataRowSnapshot> {
        self.controller.state().tabs.iter().find_map(|tab| {
            if tab.id != tab_id {
                return None;
            }
            match &tab.kind {
                TabKind::DataEditor(editor) => {
                    let page = editor.page.as_ref()?;
                    let fields = row_fields_for_page(page, source_row)?;
                    Some(DataRowSnapshot {
                        object: Some(editor.object.clone()),
                        display_name: editor.object.name.clone(),
                        fields,
                    })
                }
                TabKind::QueryEditor(editor) => {
                    let page_index = query_result_page_index.or(editor.active_result_editor)?;
                    let editable = editor.result_editors.get(&page_index);
                    let page = editable
                        .and_then(|editor| editor.page.as_ref())
                        .or_else(|| editor.results.get(page_index))?;
                    let fields = row_fields_for_page(page, source_row)?;
                    Some(DataRowSnapshot {
                        object: editable.map(|editor| editor.object.clone()),
                        display_name: editable
                            .map(|editor| editor.object.name.clone())
                            .unwrap_or_else(|| tr("app.query.result_fallback").replace("%{index}", &(page_index + 1).to_string())),
                        fields,
                    })
                }
                _ => None,
            }
        })
    }

    fn selected_source_rows_for_tab(&self, tab_id: TabId, cx: &App) -> Vec<usize> {
        let Some(table_state) = self.data_table_states.get(&tab_id) else {
            return Vec::new();
        };
        let table = table_state.read(cx);
        let delegate = table.delegate();
        delegate
            .effective_selected_rows()
            .iter()
            .filter_map(|row| delegate.source_row_indexes.get(*row).copied())
            .collect()
    }

    fn row_copy_source_rows_for_tab(
        &self,
        tab_id: TabId,
        fallback_source_row: usize,
        cx: &App,
    ) -> Vec<usize> {
        let selected_rows = self.selected_source_rows_for_tab(tab_id, cx);
        if selected_rows.is_empty() {
            vec![fallback_source_row]
        } else {
            selected_rows
        }
    }

    fn open_data_row_viewer(
        &mut self,
        tab_id: TabId,
        query_result_page_index: Option<usize>,
        source_row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.data_row_viewer = Some(DataRowViewer {
            tab_id,
            source_row,
            query_result_page_index,
        });
        self.data_row_context_menu = None;
        self.row_detail_search.clear();
        self.row_detail_search_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        cx.notify();
    }

    fn close_data_row_viewer(&mut self, cx: &mut Context<Self>) {
        self.data_row_viewer = None;
        cx.notify();
    }

    fn copy_data_row_text(
        &mut self,
        tab_id: TabId,
        query_result_page_index: Option<usize>,
        source_row: usize,
        kind: DataRowCopyKind,
        cx: &mut Context<Self>,
    ) {
        let source_rows = self.row_copy_source_rows_for_tab(tab_id, source_row, cx);
        let row_snapshots = source_rows
            .iter()
            .filter_map(|source_row| {
                self.row_fields_for_tab(tab_id, query_result_page_index, *source_row)
            })
            .collect::<Vec<_>>();
        if row_snapshots.is_empty() {
            return;
        };
        // 行里有只加载了预览的字段：复制成 SQL/TSV 会带出片段或占位 NULL，
        // 贴回去就是覆盖真值，直接拒绝并指路。
        if row_snapshots
            .iter()
            .any(|snapshot| snapshot.fields.iter().any(|field| field.value.is_truncated()))
        {
            self.show_message(
                tr("app.cell_detail.large_copy_disabled"),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }
        let object = row_snapshots[0].object.clone();
        // 复制为 SQL 时按该连接方言渲染字面量/标识符（PG 双引号 + `'\x..'::bytea`）。
        let copy_db_kind = object
            .as_ref()
            .map(|object| self.connection_database_kind(object.connection_id))
            .unwrap_or(DatabaseKind::MySql);
        let text = match kind {
            DataRowCopyKind::Json if row_snapshots.len() > 1 => row_json_array_text(
                row_snapshots
                    .iter()
                    .map(|snapshot| snapshot.fields.as_slice())
                    .collect::<Vec<_>>()
                    .as_slice(),
            ),
            DataRowCopyKind::Json => row_json_text(row_snapshots[0].fields.as_slice()),
            DataRowCopyKind::Insert => {
                let Some(object) = object.as_ref() else {
                    self.show_message(tr("app.query.error.no_table_info_copy").as_ref(), AppMessageKind::Warning, cx);
                    return;
                };
                row_snapshots
                    .iter()
                    .map(|snapshot| row_insert_sql(object, snapshot.fields.as_slice(), false, copy_db_kind))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            DataRowCopyKind::InsertWithoutPrimaryKey => {
                let Some(object) = object.as_ref() else {
                    self.show_message(tr("app.query.error.no_table_info_copy").as_ref(), AppMessageKind::Warning, cx);
                    return;
                };
                row_snapshots
                    .iter()
                    .map(|snapshot| row_insert_sql(object, snapshot.fields.as_slice(), true, copy_db_kind))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            DataRowCopyKind::Update => {
                let Some(object) = object.as_ref() else {
                    self.show_message(tr("app.query.error.no_table_info_copy").as_ref(), AppMessageKind::Warning, cx);
                    return;
                };
                row_snapshots
                    .iter()
                    .map(|snapshot| row_update_sql(object, snapshot.fields.as_slice(), copy_db_kind))
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            DataRowCopyKind::Tsv if row_snapshots.len() > 1 => row_tsv_rows_text(
                row_snapshots
                    .iter()
                    .map(|snapshot| snapshot.fields.as_slice())
                    .collect::<Vec<_>>()
                    .as_slice(),
            ),
            DataRowCopyKind::Tsv => row_tsv_text(row_snapshots[0].fields.as_slice()),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.data_row_context_menu = None;
        if row_snapshots.len() > 1 {
            self.show_message(
                tr("app.data.toast.rows_copied").replace("%{count}", &row_snapshots.len().to_string()),
                AppMessageKind::Success,
                cx,
            );
        } else {
            self.show_message(tr("app.data.toast.copied").as_ref(), AppMessageKind::Success, cx);
        }
    }

    /// 当前标签页正在展示的数据表格：表数据页或查询结果页。
    fn active_data_table_state(
        &self,
        tab_id: TabId,
    ) -> Option<Entity<TableState<DataPageTableDelegate>>> {
        let tab = self.controller.state().tabs.iter().find(|tab| tab.id == tab_id)?;
        match &tab.kind {
            TabKind::DataEditor(_) => self.data_table_states.get(&tab_id).cloned(),
            TabKind::QueryEditor(_) => self
                .query_result_table_states
                .get(&self.query_pane_key(tab_id))
                .cloned(),
            _ => None,
        }
    }

    /// 选区里是否有只加载了预览的单元格（复制/导出前统一拦一次）。
    fn selection_has_truncated_cells(&self, tab_id: TabId, cx: &App) -> bool {
        self.active_data_table_state(tab_id)
            .is_some_and(|table| table.read(cx).delegate().selection_contains_truncated())
    }

    fn data_table_selection_export(
        &self,
        tab_id: TabId,
        cx: &App,
    ) -> Option<DataTableSelectionExport> {
        self.active_data_table_state(tab_id)
            .and_then(|table_state| table_state.read(cx).delegate().selection_export())
    }

    fn copy_data_table_selection(&mut self, tab_id: TabId, cx: &mut Context<Self>) -> bool {
        if self.selection_has_truncated_cells(tab_id, cx) {
            self.show_message(
                tr("app.cell_detail.large_copy_disabled"),
                AppMessageKind::Warning,
                cx,
            );
            return false;
        }
        let Some(export) = self.data_table_selection_export(tab_id, cx) else {
            return false;
        };
        self.write_data_table_selection_clipboard(export, cx);
        true
    }

    /// ⌘⇧C / Ctrl+Shift+C：复制选区并在首行附带列名。
    ///
    /// 与普通复制共用同一套截断校验和提示，只有文本差一行表头。
    fn copy_data_table_selection_with_header(
        &mut self,
        tab_id: TabId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.selection_has_truncated_cells(tab_id, cx) {
            self.show_message(
                tr("app.cell_detail.large_copy_disabled"),
                AppMessageKind::Warning,
                cx,
            );
            return false;
        }
        let Some(export) = self.active_data_table_state(tab_id).and_then(|table_state| {
            table_state
                .read(cx)
                .delegate()
                .selection_export_with_header()
        }) else {
            return false;
        };
        self.write_data_table_selection_clipboard(export, cx);
        true
    }

    fn write_data_table_selection_clipboard(
        &mut self,
        export: DataTableSelectionExport,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(export.text));
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        let message = match export.kind {
            DataTableSelectionKind::Rows => tr("app.data.toast.rows_copied").replace("%{count}", &export.rows.to_string()),
            DataTableSelectionKind::Cells => tr("app.data.toast.cells_copied").replace("%{count}", &export.cells.to_string()),
        };
        self.show_message(message, AppMessageKind::Success, cx);
    }

    fn export_data_table_selection(&mut self, tab_id: TabId, cx: &mut Context<Self>) -> bool {
        if self.selection_has_truncated_cells(tab_id, cx) {
            self.show_message(
                tr("app.data_export.error.truncated_value").replace("%{column}", ""),
                AppMessageKind::Warning,
                cx,
            );
            return false;
        }
        let Some(export) = self.data_table_selection_export(tab_id, cx) else {
            return false;
        };
        let timestamp = Local::now().format("%Y%m%d-%H%M%S");
        let suggested_name = format!("gdb-selection-{}-{timestamp}.tsv", tab_id.0);
        let receiver =
            cx.prompt_for_new_path(&default_data_export_directory(), Some(&suggested_name));
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.spawn_data_selection_export_task(receiver, export, cx);
        true
    }

    fn export_data_rows(
        &mut self,
        tab_id: TabId,
        query_result_page_index: Option<usize>,
        source_row: usize,
        format: DataRowExportFormat,
        cx: &mut Context<Self>,
    ) -> bool {
        let source_rows = self.row_copy_source_rows_for_tab(tab_id, source_row, cx);
        let row_snapshots = source_rows
            .iter()
            .filter_map(|source_row| {
                self.row_fields_for_tab(tab_id, query_result_page_index, *source_row)
            })
            .collect::<Vec<_>>();
        if row_snapshots.is_empty() {
            return false;
        }

        let object = row_snapshots[0].object.clone();
        if format == DataRowExportFormat::SqlInsert && object.is_none() {
            self.show_message(tr("app.query.error.no_table_info_export").as_ref(), AppMessageKind::Warning, cx);
            return false;
        }
        let suggested_name = object
            .as_ref()
            .map(|object| data_row_export_suggested_name(object, format))
            .unwrap_or_else(|| {
                format!(
                    "gdb-{}.{}",
                    safe_data_export_filename_segment(&row_snapshots[0].display_name),
                    format.extension()
                )
            });
        let rows = row_snapshots
            .into_iter()
            .map(|snapshot| snapshot.fields)
            .collect::<Vec<_>>();
        let receiver =
            cx.prompt_for_new_path(&default_data_export_directory(), Some(&suggested_name));
        self.data_cell_context_menu = None;
        self.data_row_context_menu = None;
        self.spawn_data_row_export_task(receiver, object, rows, format, cx);
        true
    }

    fn next_data_export_task_id(&mut self) -> u64 {
        self.data_export_task_seq = self.data_export_task_seq.wrapping_add(1);
        self.data_export_task_seq
    }

    fn spawn_data_row_export_task(
        &mut self,
        receiver: futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>>,
        object: Option<ObjectPath>,
        rows: Vec<Vec<RowFieldSnapshot>>,
        format: DataRowExportFormat,
        cx: &mut Context<Self>,
    ) {
        let task_id = self.next_data_export_task_id();
        let row_count = rows.len();
        // 导出 SQL 字面量按连接方言渲染；在 spawn 前解析，避免把 self 借入异步块。
        let export_db_kind = object
            .as_ref()
            .map(|object| self.connection_database_kind(object.connection_id))
            .unwrap_or(DatabaseKind::MySql);
        self.show_message(
            tr("app.data_export.choose_location_rows").replace("%{count}", &row_count.to_string()),
            AppMessageKind::Success,
            cx,
        );
        let task = cx.spawn(async move |view, cx| {
            let selected = receiver.await;
            let path = match selected {
                Ok(Ok(Some(path))) => Some(safe_data_export_path(path, format)),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this.show_message(
                                tr("app.data_export.error.choose_location").replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                            this._data_export_tasks.remove(&task_id);
                            cx.notify();
                        });
                    });
                    None
                }
                Err(error) => {
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this.show_message(
                                tr("app.data_export.error.choose_location").replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                            this._data_export_tasks.remove(&task_id);
                            cx.notify();
                        });
                    });
                    None
                }
            };
            let Some(path) = path else {
                let _ = cx.update(|cx| {
                    let Some(view) = view.upgrade() else {
                        return;
                    };
                    view.update(cx, |this, cx| {
                        this._data_export_tasks.remove(&task_id);
                        cx.notify();
                    });
                });
                return;
            };

            let result = cx
                .background_spawn({
                    let path = path.clone();
                    let object = object.clone();
                    async move {
                        write_data_row_export_file(
                            &path,
                            format,
                            object.as_ref(),
                            rows.as_slice(),
                            export_db_kind,
                        )
                            .map(|_| path)
                    }
                })
                .await;

            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this._data_export_tasks.remove(&task_id);
                    match result {
                        Ok(path) => {
                            this.show_message(
                                tr("app.data_export.toast.exported_rows")
                                    .replace("%{count}", &row_count.to_string())
                                    .replace("%{format}", &format.label())
                                    .replace("%{path}", &path.display().to_string()),
                                AppMessageKind::Success,
                                cx,
                            );
                        }
                        Err(error) => {
                            this.show_message(tr("app.data_export.error.failed").replace("%{error}", &error.to_string()), AppMessageKind::Error, cx);
                        }
                    }
                    cx.notify();
                });
            });
        });
        self._data_export_tasks.insert(task_id, task);
        cx.notify();
    }

    fn spawn_data_selection_export_task(
        &mut self,
        receiver: futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>>,
        export: DataTableSelectionExport,
        cx: &mut Context<Self>,
    ) {
        let task_id = self.next_data_export_task_id();
        let label = match export.kind {
            DataTableSelectionKind::Rows => tr("app.data.count.rows").replace("%{count}", &export.rows.to_string()),
            DataTableSelectionKind::Cells => tr("app.data.count.cells").replace("%{count}", &export.cells.to_string()),
        };
        self.show_message(
            tr("app.data_export.choose_location").replace("%{label}", &label),
            AppMessageKind::Success,
            cx,
        );
        let task = cx.spawn(async move |view, cx| {
            let selected = receiver.await;
            let path = match selected {
                Ok(Ok(Some(path))) => Some(safe_data_export_path_with_extension(path, "tsv")),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this.show_message(
                                tr("app.data_export.error.choose_location").replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                            this._data_export_tasks.remove(&task_id);
                            cx.notify();
                        });
                    });
                    None
                }
                Err(error) => {
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this.show_message(
                                tr("app.data_export.error.choose_location").replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                            this._data_export_tasks.remove(&task_id);
                            cx.notify();
                        });
                    });
                    None
                }
            };
            let Some(path) = path else {
                let _ = cx.update(|cx| {
                    let Some(view) = view.upgrade() else {
                        return;
                    };
                    view.update(cx, |this, cx| {
                        this._data_export_tasks.remove(&task_id);
                        cx.notify();
                    });
                });
                return;
            };

            let result = cx
                .background_spawn({
                    let path = path.clone();
                    async move { write_data_selection_export_file(&path, &export).map(|_| path) }
                })
                .await;

            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this._data_export_tasks.remove(&task_id);
                    match result {
                        Ok(path) => {
                            this.show_message(
                                tr("app.data_export.toast.tsv").replace("%{path}", &path.display().to_string()),
                                AppMessageKind::Success,
                                cx,
                            );
                        }
                        Err(error) => {
                            this.show_message(tr("app.data_export.error.failed").replace("%{error}", &error.to_string()), AppMessageKind::Error, cx);
                        }
                    }
                    cx.notify();
                });
            });
        });
        self._data_export_tasks.insert(task_id, task);
        cx.notify();
    }

    fn insert_data_row(
        &mut self,
        tab_id: TabId,
        query_result_page_index: Option<usize>,
        after_row: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.data_row_context_menu = None;
        self.dispatch(
            AppCommand::InsertDataRow {
                tab_id,
                result_index: query_result_page_index,
                after_row,
            },
            cx,
        );
        self.refresh_active_data_table(tab_id, cx);
    }

    fn clone_data_row(
        &mut self,
        tab_id: TabId,
        query_result_page_index: Option<usize>,
        source_row: usize,
        cx: &mut Context<Self>,
    ) {
        self.data_row_context_menu = None;
        self.dispatch(
            AppCommand::CloneDataRow {
                tab_id,
                result_index: query_result_page_index,
                row: source_row,
                after_row: Some(source_row),
            },
            cx,
        );
        self.refresh_active_data_table(tab_id, cx);
    }

    fn delete_data_row(
        &mut self,
        tab_id: TabId,
        query_result_page_index: Option<usize>,
        source_row: usize,
        cx: &mut Context<Self>,
    ) {
        let source_rows = self.row_copy_source_rows_for_tab(tab_id, source_row, cx);
        self.data_row_context_menu = None;
        for row in source_rows {
            self.dispatch(
                AppCommand::DeleteDataRow {
                    tab_id,
                    result_index: query_result_page_index,
                    row,
                },
                cx,
            );
        }
        self.refresh_active_data_table(tab_id, cx);
    }

    fn set_data_cell_context_submenu(
        &mut self,
        tab_id: TabId,
        submenu: Option<DataCellContextSubmenu>,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = &mut self.data_cell_context_menu else {
            return;
        };
        if menu.tab_id == tab_id && menu.submenu != submenu {
            menu.submenu = submenu;
            cx.notify();
        }
    }

    /// 批量填充：复用右键单元格的内联编辑框，提交时把同一个值写到选中行。
    fn begin_batch_data_cell_edit(
        &mut self,
        menu: DataCellContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if menu.batch_edit_source_rows.len() < 2 {
            return;
        }
        let Some(table_state) = self.active_data_table_state(menu.tab_id) else {
            return;
        };
        let edit_state = menu.edit_state;
        let value = menu.value.clone();
        self.data_cell_context_menu = None;
        self.begin_data_cell_edit(edit_state, value, window, cx);
        // begin_data_cell_edit 会清空批量状态，因此必须在它之后写入。
        self.data_cell_batch_edit_rows = Some(menu.batch_edit_source_rows);
        table_state.update(cx, |table, cx| {
            table.delegate_mut().editing_cell = Some(edit_state);
            table.refresh(cx);
        });
        cx.notify();
    }

    fn set_data_cell_value(
        &mut self,
        menu: &DataCellContextMenu,
        value: CellValue,
        cx: &mut Context<Self>,
    ) {
        if data_type_is_binary(menu.type_name.as_str()) {
            self.data_cell_context_menu = None;
            self.show_message(tr("app.data.error.binary_readonly").as_ref(), AppMessageKind::Warning, cx);
            return;
        }
        self.dispatch(
            AppCommand::EditDataCell {
                tab_id: menu.tab_id,
                row: menu.source_row,
                column: menu.source_col,
                value,
            },
            cx,
        );
        self.refresh_active_data_table(menu.tab_id, cx);
        self.data_cell_context_menu = None;
    }

    fn request_delete_data_cell_row(&mut self, menu: DataCellContextMenu, cx: &mut Context<Self>) {
        self.pending_delete_data_row = Some(menu);
        self.data_cell_context_menu = None;
        cx.notify();
    }

    fn confirm_delete_data_cell_row(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.pending_delete_data_row.take() else {
            return;
        };
        let source_rows = self.row_copy_source_rows_for_tab(menu.tab_id, menu.source_row, cx);
        for row in source_rows {
            self.dispatch(
                AppCommand::DeleteDataRow {
                    tab_id: menu.tab_id,
                    result_index: menu.query_result_page_index,
                    row,
                },
                cx,
            );
        }
        self.refresh_active_data_table(menu.tab_id, cx);
        cx.notify();
    }

    fn cancel_delete_data_cell_row(&mut self, cx: &mut Context<Self>) {
        self.pending_delete_data_row = None;
        cx.notify();
    }

}

fn clamp_context_menu_position(
    position: Point<Pixels>,
    width: f32,
    height: f32,
    window: &Window,
) -> Point<Pixels> {
    let viewport = window.viewport_size();
    let margin = 8.;
    let max_x = (f32::from(viewport.width) - width - margin).max(margin);
    let max_y = (f32::from(viewport.height) - height - margin).max(margin);

    point(
        px(f32::from(position.x).clamp(margin, max_x)),
        px(f32::from(position.y).clamp(margin, max_y)),
    )
}

fn data_row_context_menu_height(menu: &DataRowContextMenu) -> f32 {
    let items = if menu.rows_editable { 6. } else { 3. };
    let separators = if menu.rows_editable { 3. } else { 2. };
    context_menu_height(items, separators)
}

// 连接菜单容器高度：菜单项高 32px（connection_menu_item 的 h(px(32.))），
// 分隔符 9px（1px 线 + 上下各 4px my_1），容器 p_2 上下共 16px。
fn connection_menu_height(items: f32, separators: f32) -> f32 {
    items * 32. + separators * 9. + 16.
}

// 注意：菜单项/分隔符数量必须与 context_menus.rs 中对应渲染函数保持一致，
// 少算会导致菜单底部（如"删除表/清空表"）被视口裁切。
fn table_context_menu_height() -> f32 {
    // table_context_menu：17 个菜单项 + 3 个分隔符。少算 2 项会让
    // “删除表/清空表”在贴底右键时被视口裁切。
    context_menu_height(17., 3.)
}

// MongoDB 集合菜单：置顶/复制名称/刷新/重命名/导入/导出/删除 + 2 个分隔符；
// 视图只读时去掉重命名、导入、删除，留 4 项 1 个分隔符。
fn collection_context_menu_height(read_only: bool) -> f32 {
    if read_only {
        context_menu_height(4., 1.)
    } else {
        context_menu_height(7., 2.)
    }
}

fn data_cell_context_menu_height(menu: &DataCellContextMenu) -> f32 {
    // data_cell_context_menu：基础 11 个菜单项（含「编辑」）+ 4 个分隔符；
    // 选中复制（含带列名复制共 2 项）/选中导出各追加，任一存在时追加 1 个分隔符。
    let mut items = 11.;
    let mut separators = 4.;
    if menu.selection_copy_label.is_some() {
        items += 2.;
        separators += 1.;
    }
    if menu.selection_export_label.is_some() {
        items += 1.;
        separators += 1.;
    }
    if menu.batch_edit_source_rows.len() > 1 {
        items += 1.;
    }
    context_menu_height(items, separators)
}

// 菜单容器高度 = 菜单项 + 分隔符 + 内边距 + 边框。
// 菜单项高 26px（table_inert_menu_item 的 h(px(26.))）；
// 分隔符实际占 9px（1px 线 + 上下各 4px my_1）；容器 p_1 上下共 8px；
// 边框 border_1 上下各 1px，漏算会让贴底菜单溢出视口 2px。
fn context_menu_height(items: f32, separators: f32) -> f32 {
    items * 26. + separators * 9. + 8. + 2.
}
