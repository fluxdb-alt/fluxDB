impl NavicatMain {
    fn refresh_active_data_table(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if let Some(page) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => Some(editor),
                _ => None,
            })
            .and_then(|editor| editor.page.clone())
        {
            self.refresh_data_table_state(tab_id, &page, cx);
            cx.notify();
            return;
        }

        let query_result = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::QueryEditor(editor) => {
                    let pane = editor.pane(editor.active_pane)?;
                    let key = QueryPaneKey::new(tab_id, pane.id);
                    let result_index = self
                        .query_output_tabs
                        .get(&key)
                        .and_then(|tab| tab.result_index())
                        .unwrap_or(0);
                    let page_index = query_result_page_index(pane, result_index)?;
                    let result_editor = pane.result_editors.get(&page_index).cloned();
                    let page = result_editor
                        .as_ref()
                        .and_then(|editor| editor.page.clone())
                        .or_else(|| pane.results.get(page_index).cloned())?;
                    Some((key, result_index, page_index, page, result_editor))
                }
                _ => None,
            });
        if let Some((key, result_index, page_index, page, result_editor)) = query_result {
            self.refresh_query_result_table_state(
                key,
                &page,
                page_index,
                result_index,
                result_editor.as_ref(),
                cx,
            );
        }
        cx.notify();
    }

    fn update_field_filter_search(&mut self, query: String, cx: &mut Context<Self>) {
        self.field_filter_search = query;
        cx.notify();
    }

    fn update_field_jump_search(&mut self, query: String, cx: &mut Context<Self>) {
        self.field_jump_search = query;
        self.field_jump_selected = 0;
        self.field_jump_scroll.scroll_to_item(0);
        self.preview_selected_field_jump(cx);
        cx.notify();
    }

    /// 当前数据页的列定义；只复制列，不复制可能很大的行数据。
    fn data_editor_columns(&self, tab_id: TabId) -> Option<Vec<GdbColumn>> {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => {
                    editor.page.as_ref().map(|page| page.columns.clone())
                }
                _ => None,
            })
    }

    fn field_jump_matches(&self, tab_id: TabId) -> Vec<String> {
        let Some(columns) = self.data_editor_columns(tab_id) else {
            return Vec::new();
        };
        let query = self.field_jump_search.trim().to_ascii_lowercase();
        columns
            .into_iter()
            .filter(|column| {
                query.is_empty() || column.name.to_ascii_lowercase().contains(query.as_str())
            })
            .map(|column| column.name)
            .collect()
    }

    fn open_field_jump_for_tab(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.data_editor_columns(tab_id).is_none() {
            return;
        }
        self.data_filter_popover = None;
        self.field_filter_popover = None;
        self.local_filter_popover = None;
        self.local_filter_manager_popover = None;
        self.field_jump_popover = Some(tab_id);
        self.field_jump_search.clear();
        self.field_jump_selected = 0;
        self.field_jump_restore_x = self
            .data_table_states
            .get(&tab_id)
            .map(|table| table.read(cx).horizontal_scroll_handle.offset().x);
        self.field_jump_restore_visible = self.visible_table_fields.get(&tab_id).cloned();
        self.field_jump_search_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
        self.preview_selected_field_jump(cx);
        self.sync_table_hover_overlay_block(cx);
        cx.notify();
    }

    fn close_field_jump(&mut self, cx: &mut Context<Self>) {
        self.field_jump_popover = None;
        self.field_jump_search.clear();
        self.field_jump_selected = 0;
        self.field_jump_restore_x = None;
        self.field_jump_restore_visible = None;
        self.sync_table_hover_overlay_block(cx);
        cx.notify();
    }

    /// 取消预览：恢复打开前的滚动与列可见性，不留下半跳状态。
    fn cancel_field_jump(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.field_jump_popover else {
            return;
        };
        let restore_visible = self.field_jump_restore_visible.take();
        match restore_visible {
            Some(fields) => {
                self.visible_table_fields.insert(tab_id, fields);
            }
            None => {
                self.visible_table_fields.remove(&tab_id);
            }
        }
        self.refresh_visible_fields_table(tab_id, cx);
        if let (Some(offset_x), Some(table_state)) = (
            self.field_jump_restore_x,
            self.data_table_states.get(&tab_id).cloned(),
        ) {
            table_state.update(cx, |table, cx| {
                let mut offset = table.horizontal_scroll_handle.offset();
                offset.x = offset_x;
                table.horizontal_scroll_handle.set_offset(offset);
                table.refresh(cx);
            });
        }
        self.close_field_jump(cx);
    }

    fn preview_selected_field_jump(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.field_jump_popover else {
            return;
        };
        let Some(field) = self
            .field_jump_matches(tab_id)
            .get(self.field_jump_selected)
            .cloned()
        else {
            return;
        };
        self.locate_table_field(tab_id, &field, true, cx);
    }

    fn toggle_field_jump_popover(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.field_jump_popover == Some(tab_id) {
            self.cancel_field_jump(cx);
            self.focus_handle.focus(window, cx);
        } else {
            self.open_field_jump_for_tab(tab_id, window, cx);
        }
    }

    fn go_to_field(&mut self, _: &GoToField, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_data_editor_tab_id() else {
            return;
        };
        self.toggle_field_jump_popover(tab_id, window, cx);
    }

    fn field_jump_previous(
        &mut self,
        _: &FieldJumpPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.field_jump_popover else {
            return;
        };
        let len = self.field_jump_matches(tab_id).len();
        if len == 0 {
            return;
        }
        self.field_jump_selected = if self.field_jump_selected == 0 {
            len - 1
        } else {
            self.field_jump_selected - 1
        };
        self.field_jump_scroll.scroll_to_item(self.field_jump_selected);
        self.field_jump_search_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        self.preview_selected_field_jump(cx);
        cx.notify();
    }

    fn field_jump_next(
        &mut self,
        _: &FieldJumpNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.field_jump_popover else {
            return;
        };
        let len = self.field_jump_matches(tab_id).len();
        if len == 0 {
            return;
        }
        self.field_jump_selected = (self.field_jump_selected + 1) % len;
        self.field_jump_scroll.scroll_to_item(self.field_jump_selected);
        self.field_jump_search_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        self.preview_selected_field_jump(cx);
        cx.notify();
    }

    fn field_jump_confirm(
        &mut self,
        _: &FieldJumpConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.field_jump_popover else {
            return;
        };
        let Some(field) = self
            .field_jump_matches(tab_id)
            .get(self.field_jump_selected)
            .cloned()
        else {
            return;
        };
        self.locate_table_field(tab_id, &field, false, cx);
        self.close_field_jump(cx);
        self.focus_handle.focus(window, cx);
    }

    fn field_jump_cancel(
        &mut self,
        _: &FieldJumpCancel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.field_jump_popover.is_none() {
            return;
        }
        self.cancel_field_jump(cx);
        self.focus_handle.focus(window, cx);
    }

    /// 定位字段；预览时把列放到居中命令面板两侧的可视区，避免被面板遮住。
    fn locate_table_field(
        &mut self,
        tab_id: TabId,
        field: &str,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(columns) = self.data_editor_columns(tab_id) else {
            return;
        };
        let all_fields = columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        self.visible_table_fields
            .entry(tab_id)
            .or_insert_with(|| all_fields.iter().cloned().collect())
            .insert(field.to_string());
        self.refresh_visible_fields_table(tab_id, cx);

        let Some(table_state) = self.data_table_states.get(&tab_id).cloned() else {
            return;
        };
        table_state.update(cx, |table, cx| {
            // 表格第 0 列是行号列，字段下标不能直接用可见字段序号。
            let Some(col_ix) = table
                .delegate()
                .column_meta
                .iter()
                .position(|meta| meta.name == field)
            else {
                return;
            };
            if !table.delegate().page.rows.is_empty() {
                let row = table
                    .delegate()
                    .selected_cell
                    .map(|(row, _)| row)
                    .or(table.delegate().selected_row)
                    .unwrap_or(0);
                table.delegate_mut().select_cell_for_click(row, col_ix, false);
            }
            table.scroll_to_col(col_ix, cx);
            if preview {
                scroll_table_field_clear_of_field_jump(table, col_ix);
            }
            table.refresh(cx);
        });
        cx.notify();
    }

    /// 点击字段行立即确认并关闭面板。
    fn jump_to_table_field(
        &mut self,
        tab_id: TabId,
        field: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.locate_table_field(tab_id, field, false, cx);
        self.close_field_jump(cx);
        self.focus_handle.focus(window, cx);
    }

    fn active_redis_data_tab_id(&self) -> Option<TabId> {
        let tab = self.controller.state().active_tab()?;
        matches!(
            &tab.kind,
            TabKind::DataEditor(editor)
                if matches!(editor.object.kind, ObjectKind::RedisDb | ObjectKind::RedisKey)
        )
        .then_some(tab.id)
    }

    fn data_page_for_display<'a>(&self, tab_id: TabId, page: &'a DataPage) -> Cow<'a, DataPage> {
        if !self.is_redis_data_tab(tab_id) {
            return Cow::Borrowed(page);
        }
        let type_filter = self.redis_type_filter(tab_id);
        let query = self.redis_search_query(tab_id);
        if type_filter == REDIS_TYPE_FILTER_ALL && query.is_empty() {
            return Cow::Borrowed(page);
        }
        Cow::Owned(redis_filter_page(page, type_filter, query))
    }

    fn is_redis_data_tab(&self, tab_id: TabId) -> bool {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .is_some_and(|tab| {
                matches!(
                    &tab.kind,
                    TabKind::DataEditor(editor)
                        if matches!(editor.object.kind, ObjectKind::RedisDb | ObjectKind::RedisKey)
                )
            })
    }

    fn redis_search_query(&self, tab_id: TabId) -> &str {
        self.redis_search_queries
            .get(&tab_id)
            .map(String::as_str)
            .unwrap_or_default()
    }

    fn redis_search_draft(&self, tab_id: TabId) -> &str {
        self.redis_search_drafts
            .get(&tab_id)
            .map(String::as_str)
            .unwrap_or_default()
    }

    fn redis_type_filter(&self, tab_id: TabId) -> &str {
        self.redis_type_filters
            .get(&tab_id)
            .map(String::as_str)
            .unwrap_or(REDIS_TYPE_FILTER_ALL)
    }

    fn apply_redis_search(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let query = self.redis_search_draft(tab_id).trim().to_string();
        self.redis_key_folder_visible_cache.remove(&tab_id);
        if query.is_empty() {
            self.redis_search_queries.remove(&tab_id);
        } else {
            self.redis_search_queries.insert(tab_id, query.clone());
            // 一次成功应用即作为一条搜索历史（按连接 + DB 隔离），并落盘。
            self.record_redis_key_search_history(tab_id);
        }
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    fn clear_redis_search(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        self.redis_search_drafts.remove(&tab_id);
        self.redis_search_queries.remove(&tab_id);
        self.redis_key_folder_visible_cache.remove(&tab_id);
        self.redis_search_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
        self.sync_redis_search_controls(tab_id, window, cx);
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    /// 解析 Redis Key 列表 Tab 对应的 (连接 ID, DB 索引)，`database` 为 `None` 时按 `"0"` 处理。
    fn redis_tab_connection(&self, tab_id: TabId) -> Option<(ConnectionId, String)> {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor)
                    if matches!(editor.object.kind, ObjectKind::RedisDb | ObjectKind::RedisKey) =>
                {
                    Some((
                        editor.object.connection_id,
                        editor.object.database.clone().unwrap_or_else(|| "0".to_string()),
                    ))
                }
                _ => None,
            })
    }

    /// 惰性加载指定 Tab 的连接 + DB 的搜索历史（仅首次打开时读一次存储）。
    fn ensure_redis_key_search_history_loaded(&mut self, tab_id: TabId) {
        let Some(key) = self.redis_tab_connection(tab_id) else {
            return;
        };
        if self.redis_key_search_history_loaded.contains_key(&key) {
            return;
        }
        let records = self
            .storage
            .load_redis_key_search_history()
            .unwrap_or_default();
        let mut history: BTreeMap<(ConnectionId, String), Vec<String>> = BTreeMap::new();
        for record in records {
            let db = record.database.unwrap_or_else(|| "0".to_string());
            let list = history.entry((record.connection_id, db)).or_default();
            if !list.contains(&record.text) {
                list.push(record.text);
            }
        }
        self.redis_key_search_history = history;
        self.redis_key_search_history_loaded.insert(key, true);
    }

    /// 读取某 Tab 所属连接 + DB 的搜索历史词（队首最新，空表示无历史）。
    fn redis_key_search_history_for(&self, tab_id: TabId) -> Vec<String> {
        let Some(key) = self.redis_tab_connection(tab_id) else {
            return Vec::new();
        };
        self.redis_key_search_history
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// 搜索应用成功后，把搜索词写入当前连接 + DB 的历史（去重移队首，上限 200），并落盘标记。
    fn record_redis_key_search_history(&mut self, tab_id: TabId) {
        let Some(key) = self.redis_tab_connection(tab_id) else {
            return;
        };
        let query = self.redis_search_query(tab_id).to_string();
        if query.is_empty() {
            return;
        }
        let list = self.redis_key_search_history.entry(key.clone()).or_default();
        if let Some(index) = list.iter().position(|item| item == &query) {
            list.remove(index);
        }
        list.insert(0, query);
        list.truncate(SEARCH_HISTORY_LIMIT);
        self.redis_key_search_history_loaded.insert(key, true);
        self.flush_redis_key_search_history();
    }

    /// 把内存中的全部 Redis Key 搜索历史落盘。
    fn flush_redis_key_search_history(&self) {
        let records = self
            .redis_key_search_history
            .iter()
            .flat_map(|((connection_id, database), texts)| {
                texts.iter().map(move |text| RedisKeySearchHistoryRecord {
                    connection_id: *connection_id,
                    database: Some(database.clone()),
                    text: text.clone(),
                })
            })
            .collect::<Vec<_>>();
        let _ = self.storage.save_redis_key_search_history(&records);
    }

    /// 清除当前 Tab 所属连接 + DB 的搜索历史并落盘。
    fn clear_redis_key_search_history(&mut self, tab_id: TabId) {
        let Some(key) = self.redis_tab_connection(tab_id) else {
            return;
        };
        self.redis_key_search_history.remove(&key);
        self.redis_key_search_history_loaded.insert(key, true);
        self.flush_redis_key_search_history();
    }

    /// 切换搜索历史下拉开关，并确保该 Tab 历史已加载。
    fn toggle_redis_key_search_history(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        self.ensure_redis_key_search_history_loaded(tab_id);
        self.redis_key_search_history_open = !self.redis_key_search_history_open;
        cx.notify();
    }

    /// 点击历史词：回填搜索框并立即应用搜索。
    fn apply_redis_key_search_history(
        &mut self,
        tab_id: TabId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.redis_key_search_history_open = false;
        self.redis_search_drafts.insert(tab_id, text.clone());
        self.redis_search_input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
        });
        self.apply_redis_search(tab_id, cx);
    }

    /// 关闭搜索历史下拉。
    fn close_redis_key_search_history(&mut self, cx: &mut Context<Self>) {
        self.redis_key_search_history_open = false;
        cx.notify();
    }

    fn set_redis_type_filter(&mut self, tab_id: TabId, value: String, cx: &mut Context<Self>) {
        self.redis_key_folder_visible_cache.remove(&tab_id);
        if value == REDIS_TYPE_FILTER_ALL {
            self.redis_type_filters.remove(&tab_id);
        } else {
            self.redis_type_filters.insert(tab_id, value);
        }
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    fn apply_redis_type_filter_index(
        &mut self,
        tab_id: TabId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(option) = redis_type_filter_options().into_iter().nth(index) else {
            return;
        };
        self.redis_type_select.update(cx, |select, cx| {
            select.set_selected_index(Some(IndexPath::new(index)), window, cx);
        });
        self.set_redis_type_filter(tab_id, option.value, cx);
    }

    fn sync_redis_search_controls(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected = self.redis_search_draft(tab_id).to_string();
        let input_focused = self
            .redis_search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        if !input_focused && self.redis_search_input.read(cx).value().to_string() != expected {
            self.redis_search_input.update(cx, |input, cx| {
                input.set_value(expected, window, cx);
            });
        }
        self.redis_type_select.update(cx, |select, cx| {
            select.set_selected_index(
                redis_option_index(&redis_type_filter_options(), self.redis_type_filter(tab_id)),
                window,
                cx,
            );
        });
    }

    fn toggle_field_filter_popover(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if self.field_jump_popover.is_some() {
            self.close_field_jump(cx);
        }
        self.field_filter_popover = if self.field_filter_popover == Some(tab_id) {
            None
        } else {
            self.data_filter_popover = None;
            self.local_filter_popover = None;
            self.local_filter_manager_popover = None;
            Some(tab_id)
        };
        self.sync_table_hover_overlay_block(cx);
        cx.notify();
    }

    fn visible_fields_for_page(&self, tab_id: TabId, page: &DataPage) -> BTreeSet<String> {
        self.visible_table_fields
            .get(&tab_id)
            .cloned()
            .unwrap_or_else(|| {
                page.columns
                    .iter()
                    .map(|column| column.name.clone())
                    .collect::<BTreeSet<_>>()
            })
    }

    fn refresh_visible_fields_table(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some(tab) = self.controller.state().active_tab().cloned() else {
            return;
        };
        if tab.id != tab_id {
            return;
        }
        let TabKind::DataEditor(editor) = tab.kind else {
            return;
        };
        if let Some(page) = editor.page.as_ref() {
            self.refresh_data_table_state(tab.id, page, cx);
        }
        cx.notify();
    }

    fn toggle_visible_table_field(
        &mut self,
        tab_id: TabId,
        all_fields: Vec<String>,
        field: String,
        cx: &mut Context<Self>,
    ) {
        let visible = self
            .visible_table_fields
            .entry(tab_id)
            .or_insert_with(|| all_fields.iter().cloned().collect::<BTreeSet<_>>());
        if visible.contains(&field) {
            if visible.len() > 1 {
                visible.remove(&field);
            }
        } else {
            visible.insert(field);
        }
        self.refresh_visible_fields_table(tab_id, cx);
    }

    fn invert_visible_table_fields(
        &mut self,
        tab_id: TabId,
        all_fields: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .visible_table_fields
            .get(&tab_id)
            .cloned()
            .unwrap_or_else(|| all_fields.iter().cloned().collect::<BTreeSet<_>>());
        let mut inverted = all_fields
            .iter()
            .filter(|field| !current.contains(*field))
            .cloned()
            .collect::<BTreeSet<_>>();
        if inverted.is_empty() {
            if let Some(first) = all_fields.first() {
                inverted.insert(first.clone());
            }
        }
        self.visible_table_fields.insert(tab_id, inverted);
        self.refresh_visible_fields_table(tab_id, cx);
    }

    fn show_all_table_fields(
        &mut self,
        tab_id: TabId,
        all_fields: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.visible_table_fields
            .insert(tab_id, all_fields.into_iter().collect());
        self.refresh_visible_fields_table(tab_id, cx);
    }

    fn update_data_filter_manual_value(&mut self, value: String, cx: &mut Context<Self>) {
        self.data_filter_value_input_text = value.clone();
        // 输入只进草稿，不直接改条件；「添加」或「确定」才把值并入已选列表。
        if let Some(draft) = self.data_filter_value_draft.as_mut() {
            draft.input = value;
        }
        cx.notify();
    }

    fn active_data_filter_tab_id(&self) -> Option<TabId> {
        self.controller
            .state()
            .active_tab()
            .map(|tab| tab.id)
            .filter(|tab_id| self.data_filter_panels.contains(tab_id))
    }

    fn active_data_editor_tab_id(&self) -> Option<TabId> {
        self.controller
            .state()
            .active_tab()
            .filter(|tab| matches!(tab.kind, TabKind::DataEditor(_)))
            .map(|tab| tab.id)
    }

    fn active_searchable_data_tab_id(&self) -> Option<TabId> {
        self.controller
            .state()
            .active_tab()
            .filter(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => editor.page.is_some(),
                TabKind::QueryEditor(editor) => editor.pane(editor.active_pane).is_some_and(|pane| {
                    let key = QueryPaneKey::new(tab.id, pane.id);
                    self.query_output_tabs
                        .get(&key)
                        .copied()
                        .unwrap_or(QueryOutputTab::Result(0))
                        .result_index()
                        .is_some_and(|index| query_result_page_index(pane, index).is_some())
                }),
                _ => false,
            })
            .map(|tab| tab.id)
    }

    fn open_data_search(
        &mut self,
        _: &OpenDataSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.active_searchable_data_tab_id() else {
            return;
        };
        self.data_search_panels.insert(tab_id);
        self.data_search_highlight_all_tabs.insert(tab_id);
        let value = self
            .data_search_queries
            .get(&tab_id)
            .cloned()
            .unwrap_or_default();
        self.data_search_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    fn toggle_data_search_panel(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.data_search_panels.remove(&tab_id) {
            self.clear_data_search_state(tab_id, window, cx);
        } else {
            self.data_search_panels.insert(tab_id);
            self.data_search_highlight_all_tabs.insert(tab_id);
            let value = self
                .data_search_queries
                .get(&tab_id)
                .cloned()
                .unwrap_or_default();
            self.data_search_input.update(cx, |input, cx| {
                input.set_value(value, window, cx);
                input.focus(window, cx);
            });
        }
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    fn clear_data_search_state(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.data_search_queries.remove(&tab_id);
        self.data_search_active_matches.remove(&tab_id);
        self.data_search_highlight_all_tabs.remove(&tab_id);
        self.data_search_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
    }

    fn close_data_search_panel(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.data_search_panels.remove(&tab_id);
        self.clear_data_search_state(tab_id, window, cx);
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    fn update_data_search_query(&mut self, value: String, cx: &mut Context<Self>) {
        let Some(tab_id) = self.active_searchable_data_tab_id() else {
            return;
        };
        if value.trim().is_empty() {
            self.data_search_queries.remove(&tab_id);
        } else {
            self.data_search_queries.insert(tab_id, value);
        }
        self.data_search_active_matches.remove(&tab_id);
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    fn toggle_data_search_highlight_all(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if !self.data_search_highlight_all_tabs.remove(&tab_id) {
            self.data_search_highlight_all_tabs.insert(tab_id);
        }
        self.refresh_active_data_table(tab_id, cx);
        cx.notify();
    }

    fn select_next_data_search_match(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some(table_state) = self.data_table_states.get(&tab_id).cloned() else {
            return;
        };
        table_state.update(cx, |table, cx| {
            let matches = table.delegate().search_matches.clone();
            let next = next_data_search_match(
                matches.as_slice(),
                table
                    .delegate()
                    .active_search_match
                    .or_else(|| self.data_search_active_matches.get(&tab_id).copied()),
            );
            let Some(next) = next else {
                return;
            };
            self.data_search_active_matches.insert(tab_id, next);
            let delegate = table.delegate_mut();
            delegate.active_search_match = Some(next);
            delegate.select_cell_for_click(next.row_ix, next.col_ix, false);
            table.scroll_to_row(next.row_ix, cx);
            table.scroll_to_col(next.col_ix, cx);
            table.refresh(cx);
        });
        cx.notify();
    }

}

/// 预览时目标列只使用面板两侧的可视区；中央约 752px 被命令面板覆盖。
fn scroll_table_field_clear_of_field_jump(
    table: &mut TableState<DataPageTableDelegate>,
    col_ix: usize,
) {
    const FIELD_JUMP_PANEL_WIDTH: f32 = 720.;
    const FIELD_JUMP_PANEL_MARGIN: f32 = 16.;

    let scroll = &table.horizontal_scroll_handle;
    let viewport_width = scroll.bounds().size.width;
    if viewport_width <= px(0.) {
        return;
    }
    let covered = px(FIELD_JUMP_PANEL_WIDTH + FIELD_JUMP_PANEL_MARGIN * 2.);
    let mut offset_x = scroll.offset().x;
    // 中央放不下完整列时，退化为左对齐，保证列头与单元格可见。
    if covered + table.delegate().columns[col_ix].width >= viewport_width {
        let col_left: Pixels = table.delegate().columns[..col_ix]
            .iter()
            .map(|column| column.width)
            .sum();
        offset_x = -col_left;
    } else {
        let side_width = (viewport_width - covered) / 2.;
        let col_left: Pixels = table.delegate().columns[..col_ix]
            .iter()
            .map(|column| column.width)
            .sum();
        let col_right = col_left + table.delegate().columns[col_ix].width;
        if col_left + offset_x >= side_width && col_right + offset_x <= viewport_width - side_width
        {
            return;
        }
        let center = (side_width + viewport_width - side_width) / 2.;
        let target_center = if col_left + offset_x < center {
            side_width / 2.
        } else {
            viewport_width - side_width / 2.
        };
        offset_x = target_center - (col_left + col_right) / 2.;
    }
    // VirtualList 的 max_offset 未含固定列，需按总内容宽重新钳制。
    let total_width: Pixels = table.delegate().columns.iter().map(|column| column.width).sum();
    let min_offset = (viewport_width - total_width).min(px(0.));
    offset_x = offset_x.clamp(min_offset, px(0.));
    let mut offset = scroll.offset();
    offset.x = offset_x;
    scroll.set_offset(offset);
}

/// 「全部类型」的稳定筛选值；显示文案随语言变化，业务比较不依赖译文。
const REDIS_TYPE_FILTER_ALL: &str = "all";
/// 单连接 + 单 DB 的 Redis Key 搜索历史上限（保留最近 N 条）。
const SEARCH_HISTORY_LIMIT: usize = 200;

#[derive(Clone)]
struct RedisTypeFilterOption {
    value: String,
}

impl SelectItem for RedisTypeFilterOption {
    type Value = String;

    fn title(&self) -> SharedString {
        if self.value == REDIS_TYPE_FILTER_ALL {
            tr("app.redis.filter.all")
        } else {
            self.value.clone().into()
        }
    }

    fn value(&self) -> &String {
        &self.value
    }
}

fn redis_type_filter_options() -> Vec<RedisTypeFilterOption> {
    [
        REDIS_TYPE_FILTER_ALL,
        "string",
        "list",
        "set",
        "zset",
        "hash",
        "stream",
        "json",
    ]
        .into_iter()
        .map(|value| RedisTypeFilterOption {
            value: value.to_string(),
        })
        .collect()
}

/// 在模式搜索列表中定位选项索引；未命中时回退到首项。
fn redis_option_index(options: &[RedisTypeFilterOption], value: &str) -> Option<IndexPath> {
    options
        .iter()
        .position(|option| option.value == value)
        .map(IndexPath::new)
        .or_else(|| Some(IndexPath::new(0)))
}

/// 按类型过滤 + 键名匹配过滤，检索逻辑对齐 RedisInsight 的键搜索（无包含/前缀/后缀等显式模式，
/// 统一按 Redis `SCAN MATCH` 通配符语义匹配，空查询表示不过滤）。
fn redis_filter_page(page: &DataPage, type_filter: &str, query: &str) -> DataPage {
    let needle = query.to_ascii_lowercase();
    DataPage {
        columns: page.columns.clone(),
        rows: page
            .rows
            .iter()
            .filter(|row| redis_row_matches(row, type_filter, &needle))
            .cloned()
            .collect(),
        offset: page.offset,
        limit: page.limit,
        has_more: page.has_more,
            incomplete: page.incomplete.clone(),
    }
}

fn redis_row_matches(row: &Row, type_filter: &str, query: &str) -> bool {
    let key = row
        .values
        .first()
        .map(CellValue::display_label)
        .unwrap_or_default();
    let kind = row
        .values
        .get(1)
        .map(CellValue::display_label)
        .unwrap_or_default()
        .to_ascii_lowercase();
    (type_filter == REDIS_TYPE_FILTER_ALL || kind == type_filter)
        && (query.is_empty() || redis_glob_matches(&key, query))
}

/// Redis `SCAN MATCH` 通配符匹配：`*` 匹配零或多个任意字符，`?` 匹配单个任意字符，
/// 其余字符按字面匹配。键名不转小写（Redis 键区分大小写），查询已在调用侧转小写。
fn redis_glob_matches(key: &str, pattern_lower: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let k = key.as_bytes();
    let p = pattern_lower.as_bytes();
    // dp[i][j]：pattern 前 i 个字符是否匹配 key 前 j 个字符。
    let mut dp = vec![vec![false; k.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == b'*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=k.len() {
            dp[i][j] = match p[i - 1] {
                b'*' => dp[i - 1][j] || dp[i][j - 1],
                b'?' => dp[i - 1][j - 1],
                c => dp[i - 1][j - 1] && c == k[j - 1],
            };
        }
    }
    dp[p.len()][k.len()]
}
