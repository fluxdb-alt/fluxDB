impl NavicatMain {
    pub(crate) fn dispatch(&mut self, command: AppCommand, cx: &mut Context<Self>) -> AppEvent {
        if self.popout_window && is_popout_blocked_command(&command) {
            self.show_message(
                tr("app.popout.single_tab_only").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return AppEvent::TabActivated(self.controller.state().active_tab.unwrap_or(TabId(0)));
        }
        self.capture_ai_chat_tab_source(&command);
        self.sync_settings_tab_dirty();
        if matches!(&command, AppCommand::ConfirmCloseDirtyTab(tab_id) if self.is_settings_tab(*tab_id))
        {
            self.discard_settings_preview(cx);
        }
        // 知识库正文/标题编辑不会改查询历史；跳过逐键克隆整份历史，避免大历史下输入卡顿。
        let track_history = !matches!(
            &command,
            AppCommand::SetKnowledgeContent { .. } | AppCommand::SetKnowledgeTitle { .. }
        );
        let previous_query_history = track_history
            .then(|| self.controller.state().query_history.clone());
        let previous_redis_history = track_history
            .then(|| self.controller.state().redis_workbench_history.clone());
        let previous_tabs = self
            .controller
            .state()
            .tabs
            .iter()
            .map(|tab| tab.id)
            .collect::<Vec<_>>();
        let auto_commit_tab = self.auto_commit_edit_tab(&command);
        let event = self.controller.dispatch(command);
        self.remember_active_tab_for_scope();
        self.apply_app_event(&event, cx);
        self.apply_closed_tabs(previous_tabs.clone(), cx);
        // 编辑落定后立刻提交；只在命令成功时触发，失败不改动仍是内存态。
        if let Some(tab_id) = auto_commit_tab
            && matches!(&event, AppEvent::TabActivated(_))
        {
            self.auto_apply_data_changes(tab_id, cx);
        }
        let current_tabs = self
            .controller
            .state()
            .tabs
            .iter()
            .map(|tab| tab.id)
            .collect::<Vec<_>>();
        if !self.popout_window && current_tabs != previous_tabs {
            // 标签结构变化立即落盘；草稿文本在退出时统一保存。
            self.save_workspace_snapshot();
        }
        if !self.popout_window
            && let Some(previous) = &previous_query_history
            && self.controller.state().query_history != *previous
        {
            let _ = self.storage.save_query_history(
                &self
                    .controller
                    .state()
                    .query_history
                    .iter()
                    .map(query_history_entry_to_record)
                    .collect::<Vec<_>>(),
            );
        }
        if !self.popout_window
            && let Some(previous) = &previous_redis_history
            && self.controller.state().redis_workbench_history != *previous
        {
            let _ = self.storage.save_redis_workbench_history(
                &self
                    .controller
                    .state()
                    .redis_workbench_history
                    .iter()
                    .map(redis_workbench_entry_to_record)
                    .collect::<Vec<_>>(),
            );
        }
        cx.notify();
        event
    }

    fn is_settings_tab(&self, tab_id: TabId) -> bool {
        self.controller
            .state()
            .tabs
            .iter()
            .any(|tab| tab.id == tab_id && matches!(tab.kind, TabKind::Settings(_)))
    }

    fn sync_settings_tab_dirty(&mut self) {
        let Some(tab_id) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| matches!(tab.kind, TabKind::Settings(_)))
            .map(|tab| tab.id)
        else {
            return;
        };
        let dirty = settings_changed(
            &self.controller.state().settings,
            &self.settings_editor_draft,
        );
        let current = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .is_some_and(|tab| tab.dirty);
        if current != dirty {
            let _ = self
                .controller
                .dispatch(AppCommand::SetTabDirty { tab_id, dirty });
        }
    }

    fn discard_settings_preview(&mut self, cx: &mut Context<Self>) {
        self.settings_editor_draft = self.controller.state().settings.clone();
        self.theme_mode = theme_mode_from_app_theme(self.settings_editor_draft.theme);
        let locale = fluxdb_i18n::effective_locale(&self.controller.state().settings.locale);
        apply_ui_locale(&locale, cx);
        self.preview_settings(cx);
    }

    /// 首帧后一次性恢复查询/工作台历史与保存的查询（不阻塞 open_window 前主线程建窗）。
    /// 首屏不依赖这三类数据（仅在打开对应面板/命令时读取），故由后台任务异步恢复，
    /// 完成后经 `cx.notify()` 补显。
    fn load_persisted_history_in_background(&mut self, cx: &mut Context<Self>) {
        if self.persisted_history_loaded {
            return;
        }
        if self.popout_window {
            self.persisted_history_loaded = true;
            return;
        }
        self.persisted_history_loaded = true;
        let storage = self.storage.clone();
        // 必须 detach：GPUI 的 Task drop 即取消，丢掉句柄会让加载永远不执行。
        cx.spawn(async move |view, cx| {
            let query_history = storage.load_query_history().ok();
            let redis_history = storage.load_redis_workbench_history().ok();
            let saved_queries = storage.load_saved_queries().ok();
            let Some(view) = view.upgrade() else {
                return;
            };
            let _ = view.update(cx, |this, cx| {
                if let Some(history) = query_history {
                    let _ = this.controller.dispatch(AppCommand::ReplaceQueryHistory(
                        history
                            .into_iter()
                            .map(query_history_record_to_entry)
                            .collect(),
                    ));
                }
                // Redis Workbench 历史：无对应 AppCommand，沿用启动时的公共 trait
                // `WorkbenchHistoryStore::append_history` 按 scope（连接 + 逻辑库）逐条追加，
                // App 层会为其分配单调递增 ID，据此加载幂等。
                if let Some(history) = redis_history {
                    for record in history {
                        let scope = WorkbenchHistoryScope::Redis {
                            connection_id: record.connection_id,
                            database: record.database,
                        };
                        let item = WorkbenchHistoryItem {
                            id: record.id,
                            text: record.text,
                            success: record.success,
                            executed_at_unix_secs: record.executed_at_unix_secs,
                            summary: record.summary,
                            source: redis_workbench_source_from_str(&record.source),
                        };
                        this.controller.append_history(&scope, item);
                    }
                }
                if let Some(saved) = saved_queries {
                    this.saved_queries = saved;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_completion_index_warmup_for_tab(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some((connection_id, database)) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::QueryEditor(editor) => {
                    Some((editor.connection_id, editor.database.clone()))
                }
                _ => None,
            })
        else {
            return;
        };
        self.start_completion_index_warmup(connection_id, database, cx);
    }

    fn start_completion_index_warmup(
        &mut self,
        connection_id: ConnectionId,
        database: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.controller.state().settings.enable_completion_index {
            return;
        }
        let key = (connection_id, database.clone());
        if self._completion_index_tasks.contains_key(&key) {
            return;
        }

        let mut controller = self.controller.clone();
        let task_key = key.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    match controller.dispatch(AppCommand::WarmCompletionIndex {
                        connection_id,
                        database,
                    }) {
                        AppEvent::CompletionIndexWarmed(_, _) => Ok(()),
                        AppEvent::Failed(error) => Err(error),
                        _ => Err(fluxdb_core::UserFacingError {
                            title: tr("app.table.error.index_prewarm").to_string(),
                            message: tr("app.table.error.index_prewarm_no_result").to_string(),
                            detail: None,
                            retryable: true,
                        }),
                    }
                })
                .await;

            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, _cx| {
                    this._completion_index_tasks.remove(&task_key);
                    let _ = result;
                });
            });
        });
        self._completion_index_tasks.insert(key, task);
    }

    fn apply_closed_tabs(&mut self, previous_tabs: Vec<TabId>, cx: &mut Context<Self>) {
        for tab_id in previous_tabs {
            if self
                .controller
                .state()
                .tabs
                .iter()
                .any(|tab| tab.id == tab_id)
            {
                continue;
            }
            // 每个标签的自动提交开关只属于该标签的生命周期。
            self.auto_commit_data_tabs.remove(&tab_id);
            self.apply_app_event(&AppEvent::TabClosed(tab_id), cx);
        }
    }

    /// 本次命令是否是一次数据编辑，且该标签开了「编辑即提交」。
    fn auto_commit_edit_tab(&self, command: &AppCommand) -> Option<TabId> {
        let tab_id = match command {
            AppCommand::EditDataCell { tab_id, .. }
            | AppCommand::InsertDataRow { tab_id, .. }
            | AppCommand::CloneDataRow { tab_id, .. }
            | AppCommand::DeleteDataRow { tab_id, .. } => *tab_id,
            _ => return None,
        };
        self.auto_commit_data_tabs
            .contains(&tab_id)
            .then_some(tab_id)
    }

    fn active_cell_detail_edit_value(&self, cx: &App) -> Option<String> {
        if self.cell_detail_input.read(cx).value().is_empty() {
            return self
                .controller
                .state()
                .active_tab()
                .and_then(|tab| match &tab.kind {
                    TabKind::DataEditor(editor) => {
                        Some(editor.cell_detail_panel.edit_value.clone())
                    }
                    TabKind::QueryEditor(editor) => active_query_result_editor_state(editor)
                        .map(|editor| editor.cell_detail_panel.edit_value.clone()),
                    _ => None,
                });
        }

        Some(self.cell_detail_input.read(cx).value().to_string())
    }

    /// 后台读取截断单元格的完整文本。
    ///
    /// 详情面板先显示预览，完整值到达后经 `FinishCellTextLoad` 写回；数据库 I/O
    /// 一律在后台线程，避免打开详情时卡住 UI。
    fn spawn_cell_text_load(
        &mut self,
        tab_id: TabId,
        row: usize,
        column: usize,
        cx: &mut Context<Self>,
    ) {
        let key = (tab_id, row, column);
        if self._cell_text_load_tasks.contains_key(&key) {
            return;
        }
        let mut controller = self.controller.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    match controller.dispatch(AppCommand::LoadCellText {
                        tab_id,
                        row,
                        column,
                    }) {
                        AppEvent::CellTextLoaded { text, .. } => Ok(text),
                        AppEvent::Failed(error) => Err(error),
                        _ => Err(fluxdb_core::UserFacingError {
                            title: tr("app.data.error.load_full_text").to_string(),
                            message: tr("app.data.error.full_text_no_result").to_string(),
                            detail: None,
                            retryable: true,
                        }),
                    }
                })
                .await;
            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this._cell_text_load_tasks.remove(&key);
                    let event = this.controller.dispatch(AppCommand::FinishCellTextLoad {
                        tab_id,
                        row,
                        column,
                        result,
                    });
                    this.apply_app_event(&event, cx);
                    cx.notify();
                });
            });
        });
        self._cell_text_load_tasks.insert(key, task);
    }

    fn download_active_cell(&mut self, cx: &mut Context<Self>) {
        let Some((tab_id, row, column)) =
            self.controller
                .state()
                .active_tab()
                .and_then(|tab| match &tab.kind {
                    TabKind::DataEditor(editor) => {
                        let active_cell = editor.cell_detail_panel.active_cell?;
                        Some((tab.id, active_cell.row, active_cell.column))
                    }
                    TabKind::QueryEditor(editor) => {
                        let active_cell = active_query_result_editor_state(editor)?
                            .cell_detail_panel
                            .active_cell?;
                        Some((tab.id, active_cell.row, active_cell.column))
                    }
                    _ => None,
                })
        else {
            return;
        };

        let key = (tab_id, row, column);
        if self._cell_binary_download_tasks.contains_key(&key) {
            self.show_message(
                tr("app.data.toast.downloading").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }

        // 下载即「另存为」：先让用户选位置，再落盘；所选路径只用于写文件，不进日志与事件。
        let suggested = format!("cell-r{}-c{}.bin", row + 1, column + 1);
        let receiver = cx.prompt_for_new_path(&default_data_export_directory(), Some(&suggested));
        let mut controller = self.controller.clone();
        let task = cx.spawn(async move |view, cx| {
            let path = match receiver.await {
                Ok(Ok(Some(path))) => path,
                // 用户取消：不算失败，安静收尾。
                Ok(Ok(None)) => {
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this._cell_binary_download_tasks.remove(&key);
                            cx.notify();
                        });
                    });
                    return;
                }
                Ok(Err(error)) => {
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this._cell_binary_download_tasks.remove(&key);
                            this.show_message(
                                tr("app.data_export.error.choose_location")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                            cx.notify();
                        });
                    });
                    return;
                }
                Err(error) => {
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this._cell_binary_download_tasks.remove(&key);
                            this.show_message(
                                tr("app.data_export.error.choose_location")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                            cx.notify();
                        });
                    });
                    return;
                }
            };

            let result = cx
                .background_spawn(async move {
                    let bytes = match controller.dispatch(AppCommand::DownloadBinaryCell {
                        tab_id,
                        row,
                        column,
                    }) {
                        AppEvent::BinaryCellDownloaded { bytes, .. } => bytes,
                        AppEvent::Failed(error) => return Err(error),
                        _ => {
                            return Err(fluxdb_core::UserFacingError {
                                title: tr("app.data.error.download").to_string(),
                                message: tr("app.data.error.binary_no_result").to_string(),
                                detail: None,
                                retryable: true,
                            });
                        }
                    };

                    fs::write(&path, &bytes).map_err(|error| fluxdb_core::UserFacingError {
                        title: tr("app.data.error.download").to_string(),
                        message: tr("app.data.error.save_file")
                            .replace("%{error}", &error.to_string()),
                        detail: None,
                        retryable: true,
                    })?;
                    Ok(fluxdb_core::format_byte_length(bytes.len() as u64))
                })
                .await;

            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this._cell_binary_download_tasks.remove(&key);
                    match result {
                        Ok(size) => this.show_message(
                            tr("app.cell_detail.large_save_done").replace("%{size}", &size),
                            AppMessageKind::Success,
                            cx,
                        ),
                        Err(error) => {
                            this.show_message(error.message, AppMessageKind::Error, cx);
                        }
                    }
                    cx.notify();
                });
            });
        });
        self._cell_binary_download_tasks.insert(key, task);
    }

    /// 上传替换：二进制与文本大字段共用一条入口。
    ///
    /// 能不能替换由列类型决定（`upload_replace_kind`），与值当前长什么样无关——
    /// 这样空文本列、已截断的 CLOB 也能直接换成文件内容。
    fn upload_active_binary_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tab_id, row, column)) =
            self.controller
                .state()
                .active_tab()
                .and_then(|tab| match &tab.kind {
                    TabKind::DataEditor(editor) => {
                        let active_cell = editor.cell_detail_panel.active_cell?;
                        Some((tab.id, active_cell.row, active_cell.column))
                    }
                    TabKind::QueryEditor(editor) => {
                        let editor = active_query_result_editor_state(editor)?;
                        let active_cell = editor.cell_detail_panel.active_cell?;
                        Some((tab.id, active_cell.row, active_cell.column))
                    }
                    _ => None,
                })
        else {
            return;
        };
        if !self.active_upload_cell_supported(row, column) {
            return;
        }

        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("app.data.picker.upload_file").into()),
        });
        self._file_picker_task = Some(cx.spawn_in(window, async move |view, cx| {
            let selected = receiver.await;
            let path = match selected {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    let _ = cx.update(|_, cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this.show_message(
                                tr("app.data.error.file_picker")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        });
                    });
                    None
                }
                Err(error) => {
                    let _ = cx.update(|_, cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this.show_message(
                                tr("app.data.error.file_picker")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        });
                    });
                    None
                }
            };
            let Some(path) = path else {
                return;
            };

            let mut controller = view
                .upgrade()
                .map(|view| view.read_with(cx, |this, _| this.controller.clone()));
            let result = cx
                .background_spawn(async move {
                    let Some(mut controller) = controller.take() else {
                        return Err(fluxdb_core::UserFacingError {
                            title: tr("app.data.error.replace").to_string(),
                            message: tr("app.data.error.window_closed").to_string(),
                            detail: None,
                            retryable: false,
                        });
                    };
                    let event = controller.dispatch(AppCommand::ReplaceBinaryCellFromFile {
                        tab_id,
                        row,
                        column,
                        path,
                    });
                    match event {
                        AppEvent::TabActivated(_) => Ok(controller),
                        AppEvent::Failed(error) => Err(error),
                        _ => Err(fluxdb_core::UserFacingError {
                            title: tr("app.data.error.replace").to_string(),
                            message: tr("app.data.error.binary_replace_no_result").to_string(),
                            detail: None,
                            retryable: true,
                        }),
                    }
                })
                .await;
            let _ = cx.update(|_, cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| match result {
                    Ok(controller) => {
                        this.controller = controller;
                        this.dispatch(
                            AppCommand::OpenCellDetail {
                                tab_id,
                                row,
                                column,
                            },
                            cx,
                        );
                        this.refresh_active_data_table(tab_id, cx);
                        this.show_message(
                            tr("app.data.toast.file_read").as_ref(),
                            AppMessageKind::Success,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.show_message(error.message, AppMessageKind::Error, cx);
                    }
                });
            });
        }));
    }

    /// 当前详情单元格是否支持整值上传替换（按列类型判定）。
    fn active_upload_cell_supported(&self, row: usize, column: usize) -> bool {
        let Some(tab) = self.controller.state().active_tab() else {
            return false;
        };
        let editor = match &tab.kind {
            TabKind::DataEditor(editor) => editor,
            TabKind::QueryEditor(editor) => {
                let Some(editor) = active_query_result_editor_state(editor) else {
                    return false;
                };
                editor
            }
            _ => return false,
        };
        let Some(page) = editor.page.as_ref() else {
            return false;
        };
        let type_name = page
            .columns
            .get(column)
            .and_then(|column| column.type_name.as_deref());
        let Some(value) = page.rows.get(row).and_then(|row| row.values.get(column)) else {
            return false;
        };
        fluxdb_core::upload_replace_kind(type_name, value).is_some()
    }

    fn set_active_binary_cell_null(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some((row, column)) = self.active_detail_cell_position() else {
            return;
        };
        self.dispatch(
            AppCommand::SetBinaryCellNull {
                tab_id,
                row,
                column,
            },
            cx,
        );
        self.dispatch(
            AppCommand::OpenCellDetail {
                tab_id,
                row,
                column,
            },
            cx,
        );
        self.refresh_active_data_table(tab_id, cx);
    }

    fn active_detail_cell_position(&self) -> Option<(usize, usize)> {
        self.controller
            .state()
            .active_tab()
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => editor
                    .cell_detail_panel
                    .active_cell
                    .map(|cell| (cell.row, cell.column)),
                TabKind::QueryEditor(editor) => editor
                    .active_result_editor
                    .and_then(|page_index| editor.result_editors.get(&page_index))
                    .and_then(|editor| editor.cell_detail_panel.active_cell)
                    .map(|cell| (cell.row, cell.column)),
                _ => None,
            })
    }

    fn show_message(
        &mut self,
        text: impl Into<String>,
        kind: AppMessageKind,
        cx: &mut Context<Self>,
    ) {
        let text = localize_backend_error_text(&text.into());
        let message = next_app_message(self.app_message.as_ref(), text, kind);
        let message_id = message.id;
        self.app_message = Some(message);
        self._app_message_task = Some(cx.spawn(async move |view, cx| {
            // 跟随 GPUI executor，窗口销毁/测试结束时不由外部 reactor 唤醒失效 UI 任务。
            cx.background_executor().timer(APP_MESSAGE_DURATION).await;
            view.update(cx, move |this, cx| {
                if this
                    .app_message
                    .as_ref()
                    .is_some_and(|message| message.id == message_id)
                {
                    this.app_message = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn apply_app_event(&mut self, event: &AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::CellTextLoadRequested {
                tab_id,
                row,
                column,
            } => {
                self.spawn_cell_text_load(*tab_id, *row, *column, cx);
            }
            AppEvent::CellContentChunkLoaded {
                tab_id,
                row,
                column,
                chunk,
            } => {
                // 只写回仍指向同一单元格的窗口：后台期间用户可能已经切走。
                // 事件只带标签，按标签内的屏查找；在途任务已按内容引用校验，不会串屏。
                if let Some((_, window)) =
                    self.large_value_windows.iter_mut().find(|(key, window)| {
                        key.tab_id == *tab_id && window.row == *row && window.column == *column
                    })
                {
                    window.view.loading = false;
                    window.view.push_chunk(chunk.clone());
                }
            }
            AppEvent::CellContentSaved { tab_id, bytes } => {
                let _ = tab_id;
                self.show_message(
                    tr("app.cell_detail.large_save_done")
                        .replace("%{size}", &fluxdb_core::format_byte_length(*bytes)),
                    AppMessageKind::Success,
                    cx,
                );
            }
            AppEvent::ErRelationshipsLoaded {
                scope_key,
                relationships,
            } => {
                let tab_ids = self
                    .er_relationship_scope_keys
                    .iter()
                    .filter_map(|(tab_id, key)| (key == scope_key).then_some(*tab_id))
                    .collect::<Vec<_>>();
                for tab_id in tab_ids {
                    self.er_relationships.insert(tab_id, relationships.clone());
                    self.er_relationship_errors.remove(&tab_id);
                    self.sync_er_local_relationship_edges(tab_id);
                }
                self.refresh_logical_relationships_for_scope(
                    &scope_key,
                    |rows| *rows = relationships.clone(),
                    cx,
                );
            }
            AppEvent::ErRelationshipChanged {
                scope_key,
                relationship,
            } => {
                let tab_ids = self
                    .er_relationship_scope_keys
                    .iter()
                    .filter_map(|(tab_id, key)| (key == scope_key).then_some(*tab_id))
                    .collect::<Vec<_>>();
                for tab_id in tab_ids {
                    let rows = self.er_relationships.entry(tab_id).or_default();
                    if let Some(existing) = rows.iter_mut().find(|row| row.id == relationship.id) {
                        *existing = relationship.clone();
                    } else {
                        rows.push(relationship.clone());
                    }
                    rows.sort_by(|a, b| a.role.cmp(&b.role).then_with(|| a.id.cmp(&b.id)));
                    self.er_relationship_errors.remove(&tab_id);
                    self.sync_er_local_relationship_edges(tab_id);
                }
                self.refresh_logical_relationships_for_scope(
                    &scope_key,
                    |rows| {
                        if let Some(existing) =
                            rows.iter_mut().find(|row| row.id == relationship.id)
                        {
                            *existing = relationship.clone();
                        } else {
                            rows.push(relationship.clone());
                            rows.sort_by(|a, b| a.role.cmp(&b.role).then_with(|| a.id.cmp(&b.id)));
                        }
                    },
                    cx,
                );
            }
            AppEvent::ErRelationshipDeleted { scope_key, id } => {
                let tab_ids = self
                    .er_relationship_scope_keys
                    .iter()
                    .filter_map(|(tab_id, key)| (key == scope_key).then_some(*tab_id))
                    .collect::<Vec<_>>();
                for tab_id in tab_ids {
                    if let Some(rows) = self.er_relationships.get_mut(&tab_id) {
                        rows.retain(|row| row.id != *id);
                    }
                    self.er_relationship_errors.remove(&tab_id);
                    self.sync_er_local_relationship_edges(tab_id);
                }
                self.refresh_logical_relationships_for_scope(
                    &scope_key,
                    |rows| rows.retain(|row| row.id != *id),
                    cx,
                );
            }
            AppEvent::DataLoaded(tab_id, page) => {
                if self.is_redis_data_tab(*tab_id) {
                    self.redis_key_folder_visible_cache.remove(tab_id);
                    self.redis_data_refresh_times
                        .insert(*tab_id, Instant::now());
                    self.ensure_redis_refresh_time_ticker(cx);
                    // 首次分录（打开标签 / 刷新）走默认分页，不经过 redis_key_list_load_more /
                    // reload_redis_key_list_for_mode，不会设置 redis_key_list_loaded。这里把「已扫描」
                    // 同步到本次返回的加载上限，避免状态栏长时间显示「已扫描 0」。
                    let current_loaded = self.redis_key_list_loaded(*tab_id);
                    if page.limit > current_loaded {
                        self.set_redis_key_list_loaded(*tab_id, page.limit);
                    }
                    // 页面加载后触发可见行元信息惰性补全（首屏只拿键名，这里补齐类型/大小/TTL）。
                    self.ensure_redis_key_metadata(*tab_id, cx);
                }
                self.refresh_data_table_state(*tab_id, page, cx);
                // 新建 Key 后等这次刷新落地，再在新页里按键名选中它并展示详情。
                self.apply_redis_key_pending_selection(*tab_id, cx);
                if self.pending_table_data_export_after_load == Some(*tab_id) {
                    self.pending_table_data_export_after_load = None;
                    self.open_table_data_export(*tab_id, cx);
                }
                if !self.data_editor_has_dirty_changes(*tab_id) {
                    self.data_change_sql_preview_tabs.remove(tab_id);
                    if self.pending_apply_data_changes == Some(*tab_id) {
                        self.pending_apply_data_changes = None;
                    }
                }
            }
            AppEvent::RedisKeyMetadataLoaded { tab_id } => {
                // 元信息已由控制器合并进 editor.page。这里重建表格委托（refresh_active_data_table）
                // 让 type/value/size/TTL 立即上屏——否则 page 变了但 table delegate 仍是旧数据，看起来
                // 就像「永远没加载出来」。随后再续补下一批可见行；`loaded` 已含本次合并的键，
                // 没有新的缺元信息可见行时 `ensure_redis_key_metadata` 自然终止，不会重复循环。
                self.refresh_active_data_table(*tab_id, cx);
                // 新建 Key 的待选中可能在元信息补齐时才具备可用的表格状态，这里再消费一次。
                self.apply_redis_key_pending_selection(*tab_id, cx);
                self.ensure_redis_key_metadata(*tab_id, cx);
            }
            AppEvent::TabOpened(tab_id) => {
                if !self.tab_order.contains(tab_id) {
                    self.tab_order.push(*tab_id);
                }
                self.start_data_page_load_if_needed(*tab_id, cx);
                self.start_foreign_keys_prefetch(*tab_id, cx);
                self.start_logical_relationships_prefetch(*tab_id, cx);
                self.start_completion_index_warmup_for_tab(*tab_id, cx);
                self.start_mongo_load_if_needed(*tab_id, cx);
            }
            AppEvent::TableInfoChanged(tab_id, tab) => {
                self.start_table_info_load_if_needed(*tab_id, *tab, cx);
                let page = self
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|state_tab| state_tab.id == *tab_id)
                    .and_then(|state_tab| match &state_tab.kind {
                        TabKind::DataEditor(editor) => editor.page.clone(),
                        _ => None,
                    });
                if let Some(page) = page {
                    self.refresh_data_table_state(*tab_id, &page, cx);
                }
            }
            AppEvent::QueryFinished(tab_id, pane_id, execution) => {
                let key = QueryPaneKey::new(*tab_id, *pane_id);
                self.query_result_sort_rules.retain(|rule_key, _| {
                    !(rule_key.tab_id == key.tab_id && rule_key.pane_id == key.pane_id)
                });
                self.clear_query_result_display_pages_for_result(key, 0);
                self.collapsed_query_outputs.remove(&key);
                // 解释请求可能在结果返回前就把页签切到计划；结果一到就改回「结果 1」
                // 会让用户点了解释却看不到计划。只有能解析出计划时才保留该页签。
                let database_kind = self.query_editor_database_kind(*tab_id);
                let plan = execution
                    .results
                    .last()
                    .and_then(|page| fluxdb_app::query_plan_from_page(database_kind, page));
                let keep_plan = self.query_output_tabs.get(&key) == Some(&QueryOutputTab::Plan)
                    && plan.is_some();
                self.query_plan_cache.insert(
                    key,
                    CachedQueryPlan {
                        database_kind,
                        plan: plan.map(Arc::new),
                    },
                );
                self.query_plan_panels.remove(&key);
                self.query_output_tabs.insert(
                    key,
                    if keep_plan {
                        QueryOutputTab::Plan
                    } else if query_execution_result_entry_count(
                        execution.results.len(),
                        &execution.summaries,
                    ) > 0
                    {
                        QueryOutputTab::Result(0)
                    } else {
                        QueryOutputTab::Summary
                    },
                );
            }
            AppEvent::QueryResultPageRefreshed {
                tab_id,
                pane_id,
                result_index,
                page_index,
                page,
            } => {
                let key = QueryPaneKey::new(*tab_id, *pane_id);
                self.invalidate_query_plan(key);
                self.query_output_tabs
                    .insert(key, QueryOutputTab::Result(*result_index));
                let result_editor = self
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == *tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::QueryEditor(editor) => editor
                            .pane(*pane_id)
                            .and_then(|pane| pane.result_editors.get(page_index).cloned()),
                        _ => None,
                    });
                let display_page = result_editor
                    .as_ref()
                    .and_then(|editor| editor.page.clone())
                    .unwrap_or_else(|| page.clone());
                self.refresh_query_result_table_state(
                    key,
                    &display_page,
                    *page_index,
                    *result_index,
                    result_editor.as_ref(),
                    cx,
                );
            }
            AppEvent::KnowledgeChanged => {
                self.knowledge_ui.notebook_cells_revision =
                    self.knowledge_ui.notebook_cells_revision.wrapping_add(1);
            }
            AppEvent::QueryCompletionsLoaded(_tab_id, _pane_id, _request_seq, _result) => {
                // 新编辑器改由内部 provider 异步驱动补全，宿主不再分发 QueryCompletionsLoaded 事件；
                // 补全结果由编辑器内部请求与注入处理。此处仅保留分支以编译。
            }
            AppEvent::HttpRequestFinished { tab_id, result } => {
                if self.http_cancelled_requests.remove(tab_id) {
                    self.cancel_ai_http_page_for_tab(*tab_id, "http_page_cancelled");
                    return;
                }
                self.complete_ai_http_page_result(*tab_id, result, cx);
                if let Some(mut record) = self.http_pending_history.remove(tab_id) {
                    match result {
                        Ok(response) => {
                            record.status = response.status;
                            record.reason = response.reason.clone();
                            record.response_headers = response.headers.clone();
                            record.response_body = response.body.clone();
                            record.body_bytes = response.body_bytes;
                            record.truncated = response.truncated;
                            record.elapsed_ms = response.elapsed_ms;
                        }
                        Err(error) => {
                            record.error = error.message.clone();
                            record.reason = error.title.clone();
                        }
                    }
                    if let Ok(response) = result {
                        // 关闭 Cookie jar 时不写入本次响应下发的 Cookie。
                        let use_cookie_jar = self
                            .controller
                            .state()
                            .tabs
                            .iter()
                            .find(|tab| tab.id == *tab_id)
                            .and_then(|tab| match &tab.kind {
                                TabKind::HttpRequest(request) => Some(request.transport.use_cookie_jar),
                                _ => None,
                            })
                            .unwrap_or(true);
                        if use_cookie_jar {
                            let changed = crate::http_store_response_cookies(
                                &record.url,
                                &response.headers,
                                &mut self.http_cookies,
                            );
                            for cookie in changed {
                                if let Err(error) = self.storage.save_http_cookie(&cookie) {
                                    tracing::warn!(error = %error, "HTTP Cookie 保存失败");
                                }
                            }
                        }
                        self.http_response_cookie_rows.insert(
                            *tab_id,
                            crate::http_response_cookie_rows(&record.url, &response.headers),
                        );
                    } else {
                        self.http_response_cookie_rows.remove(tab_id);
                    }
                    if let Err(error) = self.storage.save_http_history(&record) {
                        tracing::warn!(error = %error, "HTTP 请求历史保存失败");
                    } else {
                        self.http_history.insert(0, record);
                        self.http_history.truncate(100);
                        cx.notify();
                    }
                }
                if let Ok(response) = result {
                    let mut post_sources = self.http_folder_script_sources(*tab_id, true);
                    // 父级共享脚本先执行，请求自身的脚本按列表顺序跟在后面。
                    post_sources.extend(self.http_script_sources(*tab_id, true, cx));
                    if !post_sources.is_empty() {
                        let env_vars = match self.http_active_environment.clone() {
                            Some(id) => self.http_env_values_for_send(&id),
                            None => std::collections::BTreeMap::new(),
                        };
                        let vars = self.http_variable_values_for_send(
                            *tab_id,
                            env_vars,
                            &std::collections::BTreeMap::new(),
                        );
                        let request_state = self
                                    .controller
                                    .state()
                                    .tabs
                                    .iter()
                                    .find(|tab| tab.id == *tab_id)
                                    .and_then(|tab| match &tab.kind {
                                        TabKind::HttpRequest(request) => Some(request.clone()),
                                        _ => None,
                                    })
                                    .unwrap_or_else(HttpRequestState::new);
                                let script_input = fluxdb_http_script::ScriptInput {
                                    method: request_state.method.as_str().to_string(),
                                    url: request_state.url.clone(),
                                    body: request_state.body.clone(),
                                    headers: parse_http_header_lines(&request_state.headers),
                                    variables: vars.clone(),
                                    response: Some(fluxdb_http_script::ScriptResponse {
                                        code: response.status,
                                        status: response.reason.clone(),
                                        headers: response.headers.clone(),
                                        body: response.body.clone(),
                                        elapsed_ms: response.elapsed_ms,
                                    }),
                                };
                                let libraries = self.http_script_libraries();
                                let script_http = http_script_http_executor(request_state.transport);
                                let tab = *tab_id;
                                // 响应后脚本也在后台线程执行，避免超时上限卡住 UI。
                                self.spawn_background_task(
                                    move || {
                                        fluxdb_http_script::run_scripts_with_libraries_and_http(
                                            &post_sources,
                                            &script_input,
                                            &libraries,
                                            Some(script_http),
                                        )
                                    },
                                    move |this, result, cx| match result {
                                        Ok(mut output) => {
                                            this.push_http_script_logs(
                                                tab,
                                                true,
                                                std::mem::take(&mut output.logs),
                                            );
                                            let persisted_env = this
                                                .http_apply_script_environment_changes(
                                                    &output.environment_variables,
                                                    cx,
                                                );
                                            // 只合并脚本新写入的变量，避免把环境变量整表复制进脚本作用域。
                                            let mut written = std::collections::BTreeMap::new();
                                            for (name, value) in &output.variables {
                                                if vars.get(name) != Some(value) {
                                                    written.insert(name.clone(), value.clone());
                                                }
                                            }
                                            if persisted_env {
                                                for name in output.environment_variables.keys() {
                                                    written.remove(name);
                                                }
                                            }
                                            if !written.is_empty() {
                                                this.http_script_variables
                                                    .entry(tab)
                                                    .or_default()
                                                    .extend(written);
                                            }
                                        }
                                        Err(error) => {
                                            this.show_message(
                                                tr("app.http.scripts_error")
                                                    .replace("%{message}", error.message()),
                                                AppMessageKind::Error,
                                                cx,
                                            );
                                        }
                                    },
                                    cx,
                                )
                                .detach();
                    }
                }
                let event = self.controller.dispatch(AppCommand::FinishHttpRequest {
                    tab_id: *tab_id,
                    outcome: result.clone(),
                });
                self.apply_app_event(&event, cx);
            }
            AppEvent::TabActivated(tab_id) => {
                // 切库/切 schema 会清空结果，激活时一并失效该标签的计划缓存。
                self.invalidate_query_plans_for_tab(*tab_id);
                self.sync_query_editor_text(*tab_id, None, cx);
                self.start_completion_index_warmup_for_tab(*tab_id, cx);
                // 恢复的表标签首次激活时才加载数据；已加载的标签由内部守卫跳过。
                self.start_data_page_load_if_needed(*tab_id, cx);
                // 激活标签切换时让 Redis 历史抽屉跟随当前 scope（connection_id + database），
                // 切换 / 关闭后不残留旧连接、旧库的历史数据。
                self.sync_redis_history_scope(cx);
                if !self.data_editor_has_dirty_changes(*tab_id) {
                    self.data_change_sql_preview_tabs.remove(tab_id);
                    if self.pending_apply_data_changes == Some(*tab_id) {
                        self.pending_apply_data_changes = None;
                    }
                }
            }
            AppEvent::TabClosed(tab_id) => {
                self.cancel_ai_http_page_for_tab(*tab_id, "http_page_cancelled");
                self.ai_chat_tab_closed(*tab_id, cx);
                self.close_mongo_tab_state(*tab_id);
                if self.hovered_tab == Some(*tab_id) {
                    self.hovered_tab = None;
                }
                // 关闭标签后也可能改变激活标签：让 Redis 历史抽屉同步到新 scope
                // （当前 Redis Workbench 关闭 → 无 Redis Workbench 激活则一并回收抽屉状态）。
                self.sync_redis_history_scope(cx);
                self.data_table_states.remove(tab_id);
                self._data_table_width_subscriptions.remove(tab_id);
                self.data_table_column_widths
                    .retain(|key, _| key.tab_id != *tab_id);
                // 查询相关状态按屏（QueryPaneKey）存放，关标签时按所属标签整批回收。
                let owned_by_tab = |key: &QueryPaneKey| key.tab_id == *tab_id;
                self.query_editors.retain(|key, _| !owned_by_tab(key));
                // 关标签即丢弃分段窗口；内容引用由控制器按归属释放。
                self.large_value_windows.retain(|key, _| !owned_by_tab(key));
                self._cell_content_chunk_tasks
                    .retain(|(owner, _), _| !owned_by_tab(owner));
                self._cell_content_save_tasks
                    .retain(|(owner, _, _), _| !owned_by_tab(owner));
                self.query_statement_statuses
                    .retain(|key, _| !owned_by_tab(key));
                self.query_execution_sources
                    .retain(|key, _| !owned_by_tab(key));
                self.query_save_targets.remove(tab_id);
                self._query_editor_subscriptions
                    .retain(|key, _| !owned_by_tab(key));
                self.redis_workbench_inputs.remove(tab_id);
                self._redis_workbench_input_subscriptions.remove(tab_id);
                self.http_request_section.remove(tab_id);
                self.http_auth_kind.remove(tab_id);
                self.http_auth_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_auth_textareas
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_auth_value_subscriptions
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_auth_scrolls.remove(tab_id);
                self.http_response_section.remove(tab_id);
                self.http_code_snippet_kind.remove(tab_id);
                self.http_header_row_counts.remove(tab_id);
                self.http_header_key_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_header_value_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_header_enabled
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_header_row_subscriptions
                    .retain(|(owner, _, _), _| owner != tab_id);
                self.http_param_row_counts.remove(tab_id);
                self.http_param_name_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_param_value_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_param_description_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_param_enabled
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_path_param_values
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_path_param_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_path_param_subscriptions
                    .retain(|(owner, _, _), _| owner != tab_id);
                self.http_body_kinds.remove(tab_id);
                self.http_body_languages.remove(tab_id);
                self.http_body_language_texts.remove(tab_id);
                self.http_body_row_counts.remove(tab_id);
                self.http_body_name_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_body_value_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_body_enabled
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_body_is_file
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_body_description_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_body_description_subscriptions
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_body_row_subscriptions
                    .retain(|(owner, _, _), _| owner != tab_id);
                self.http_body_scrolls.remove(tab_id);
                self.http_body_search_open.remove(tab_id);
                self.http_body_search_replace_mode.remove(tab_id);
                self.http_body_search_inputs.remove(tab_id);
                self.http_body_search_replace_inputs.remove(tab_id);
                self.http_body_search_subscriptions.remove(tab_id);
                self.http_body_search_widths.remove(tab_id);
                self.http_pre_script_selections.remove(tab_id);
                self.http_post_script_selections.remove(tab_id);
                self.http_pre_script_inputs.remove(tab_id);
                self.http_post_script_inputs.remove(tab_id);
                self.http_script_input_subscriptions
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_script_row_expanded
                    .retain(|(tab, _, _)| tab != tab_id);
                self.http_script_active_phase.remove(tab_id);
                self.http_script_variables.remove(tab_id);
                self.http_script_logs.remove(tab_id);
                if self
                    .http_param_bulk_modal
                    .as_ref()
                    .is_some_and(|m| m.tab_id == *tab_id)
                {
                    self.http_param_bulk_modal = None;
                }
                self.http_param_input_subscriptions
                    .retain(|(tab, _, _), _| tab != tab_id);
                if self
                    .http_var_completion
                    .as_ref()
                    .is_some_and(|completion| completion.tab_id == *tab_id)
                {
                    self.http_var_completion = None;
                }
                self.http_url_inputs.remove(tab_id);
                self.http_url_subscriptions.remove(tab_id);
                self.http_host_inputs.remove(tab_id);
                self.http_host_subscriptions.remove(tab_id);
                self.http_headers_inputs.remove(tab_id);
                self.http_headers_subscriptions.remove(tab_id);
                self.http_body_inputs.remove(tab_id);
                self.http_body_validation_subscriptions.remove(tab_id);
                self.http_send_tasks.remove(tab_id);
                self.http_response_preview.remove(tab_id);
                self.websocket_url_inputs.remove(tab_id);
                self.websocket_headers_inputs.remove(tab_id);
                self.websocket_message_inputs.remove(tab_id);
                self.websocket_url_subscriptions.remove(tab_id);
                self.websocket_headers_subscriptions.remove(tab_id);
                if let Some(session) = self.websocket_sessions.remove(tab_id) {
                    let _ = session.commands.send(fluxdb_app::WebSocketCommand::Close);
                    session
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
                if let Some(cancel) = self.http_stream_cancel.remove(tab_id) {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.http_cancelled_requests.remove(tab_id);
                if let Some(cancel) = self.http_oauth2_cancel.remove(tab_id) {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.http_oauth2_tasks.remove(tab_id);
                self.http_oauth2_status.remove(tab_id);
                self.http_transport_timeout_inputs.remove(tab_id);
                self.http_transport_timeout_subscriptions.remove(tab_id);
                self.http_transport_text_inputs
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_transport_text_subscriptions
                    .retain(|(owner, _), _| owner != tab_id);
                self.http_tab_saved_id.remove(tab_id);
                self.websocket_tab_saved_id.remove(tab_id);
                self.http_tab_history_id.remove(tab_id);
                if self.http_title_edit == Some(*tab_id) {
                    self.http_title_edit = None;
                }
                if self.http_pending_folders.remove(tab_id).is_some() {
                    // 仍是草稿：关闭即丢弃，不静默落盘。
                    self.show_message(
                        tr("app.http.discard_draft"),
                        AppMessageKind::Info,
                        cx,
                    );
                }
                self.http_pending_history.remove(tab_id);
                self.http_last_sent_requests.remove(tab_id);
                self.mongo_workbench_inputs.remove(tab_id);
                self.mongo_workbench_completion.remove(tab_id);
                self._mongo_workbench_input_subscriptions.remove(tab_id);
                // 关掉 Redis CLI 终端：终止 PTY 子进程并释放对应终端会话实体。
                if let Some(session) = self.terminal_sessions.remove(tab_id) {
                    session.update(cx, |comp, comp_cx| comp.shutdown(comp_cx));
                }
                // 关闭 Redis Pub/Sub 会话：随模型 drop 断开订阅连接，停止后续轮询派发。
                self.close_pubsub_session(*tab_id);
                // 上下分栏为全局状态，标签页关闭时一并复位拖动，避免残留中断态。
                self.workbench_panel_resize_start = None;
                if self
                    .pending_dangerous_redis_command
                    .as_ref()
                    .is_some_and(|pending| pending.tab_id == *tab_id)
                {
                    self.pending_dangerous_redis_command = None;
                }
                self._query_execute_tasks
                    .retain(|key, _| !owned_by_tab(key));
                self._query_completion_tasks
                    .retain(|(task_tab_id, _), _| task_tab_id != tab_id);
                self.query_output_tabs.retain(|key, _| !owned_by_tab(key));
                self.query_plan_selected_nodes
                    .retain(|key, _| !owned_by_tab(key));
                self.query_plan_view_modes
                    .retain(|key, _| !owned_by_tab(key));
                self.query_plan_cache
                    .retain(|key, _| !owned_by_tab(key));
                self.query_plan_panels
                    .retain(|key, _| !owned_by_tab(key));
                self.collapsed_query_outputs
                    .retain(|key| !owned_by_tab(key));
                self.query_output_heights
                    .retain(|key, _| !owned_by_tab(key));
                self.query_output_widths.retain(|key, _| !owned_by_tab(key));
                self.query_result_sort_rules
                    .retain(|key, _| key.tab_id != *tab_id);
                self.query_result_table_states
                    .retain(|key, _| !owned_by_tab(key));
                self._query_result_table_width_subscriptions
                    .retain(|key, _| !owned_by_tab(key));
                self.clear_query_result_display_pages_for_tab(*tab_id);
                if self
                    .query_output_resize_start
                    .is_some_and(|start| start.key.tab_id == *tab_id)
                {
                    self.query_output_resize_start = None;
                }
                self.query_pane_compact.retain(|key, _| !owned_by_tab(key));
                if self
                    .pending_close_query_pane
                    .is_some_and(|key| key.tab_id == *tab_id)
                {
                    self.pending_close_query_pane = None;
                }
                self.data_change_sql_preview_tabs.remove(tab_id);
                self._data_load_tasks.remove(&tab_id.0);
                self._table_info_tasks
                    .retain(|(task_tab_id, _), _| task_tab_id != tab_id);
                self._user_admin_users_tasks.remove(tab_id);
                self._user_admin_pg_membership_tasks.remove(tab_id);
                self._user_admin_grants_tasks.remove(tab_id);
                self._user_admin_member_grants_tasks.remove(tab_id);
                self._user_admin_apply_tasks.remove(tab_id);
                self._user_admin_preview_tasks.remove(tab_id);
                self._cell_binary_download_tasks
                    .retain(|(task_tab_id, _, _), _| task_tab_id != tab_id);
                self.data_filter_panels.remove(tab_id);
                self.data_relation_panels.remove(tab_id);
                self.data_relation_edges.remove(tab_id);
                self.data_logical_relationships.remove(tab_id);
                self.data_relation_loading.remove(tab_id);
                self.data_relation_failed.remove(tab_id);
                self._data_relation_tasks.remove(tab_id);
                self._data_logical_relationship_tasks.remove(tab_id);
                self.data_relation_expanded
                    .retain(|(task_tab_id, _)| task_tab_id != tab_id);
                self.data_relation_previews
                    .retain(|(task_tab_id, _), _| task_tab_id != tab_id);
                self._data_relation_preview_tasks
                    .retain(|(task_tab_id, _), _| task_tab_id != tab_id);
                self.data_view_modes.remove(tab_id);
                self.data_form_inputs
                    .retain(|(task_tab_id, _), _| task_tab_id != tab_id);
                self._data_form_input_subscriptions
                    .retain(|(task_tab_id, _), _| task_tab_id != tab_id);
                self.data_form_synced_row.remove(tab_id);
                self.data_form_synced_texts
                    .retain(|(task_tab_id, _), _| task_tab_id != tab_id);
                self.data_form_footers.remove(tab_id);
                self.data_form_choice_menus
                    .retain(|(menu_tab, _)| menu_tab != tab_id);
                self.data_relation_panel_widths.remove(tab_id);
                if self
                    .data_relation_panel_resize_start
                    .is_some_and(|start| start.tab_id == *tab_id)
                {
                    self.data_relation_panel_resize_start = None;
                }
                self.data_filter_rules.remove(tab_id);
                self.data_sort_rules.remove(tab_id);
                self.data_filter_draft_rules.remove(tab_id);
                self.data_sort_draft_rules.remove(tab_id);
                self.redis_data_refresh_times.remove(tab_id);
                // ER 图缓存与进行中任务随标签关闭一并回收，避免残留旧图/后台线程。
                // 关闭前持久化该 ER 作用域的视图状态（分组/固定/坐标，§十）。
                if self.er_scope_keys.contains_key(tab_id) {
                    // 取消该作用域仍在进行的字段加载（停止多表循环后续工作并丢弃过期结果，
                    // §二.5）。作用域由关闭标签的 ErDiagramState 提供；专属 ER 标签每作用域唯一，
                    // 同作用域不会再有其他标签消费这些在飞请求。
                    let er_scope = self
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .find(|t| t.id == *tab_id)
                        .and_then(|t| match &t.kind {
                            TabKind::ErDiagram(er) => Some(er.clone()),
                            _ => None,
                        });
                    if let Some(er) = er_scope
                        && let Some(config) = self
                            .controller
                            .connection_configs()
                            .into_iter()
                            .find(|c| c.id == er.connection_id)
                    {
                        self.controller
                            .er_columns_cancel(&config, &er.database, None);
                    }
                    self.er_save_view_state(*tab_id);
                }
                self.er_graphs.remove(tab_id);
                self.er_full_tables.remove(tab_id);
                self.er_errors.remove(tab_id);
                self.er_load_tasks.remove(tab_id);
                self.er_relation_tasks.remove(tab_id);
                self.er_pending_columns.remove(tab_id);
                self.er_column_debounce_tasks.remove(tab_id);
                self.er_canvas
                    .borrow_mut()
                    .er_node_scroll_px
                    .retain(|(task_tab_id, _), _| *task_tab_id != *tab_id);
                self.er_canvas.borrow_mut().er_selected_table.remove(tab_id);
                let clear_er_scroll_drag = self
                    .er_canvas
                    .borrow()
                    .er_scroll_drag
                    .as_ref()
                    .is_some_and(|(drag_tab, _)| *drag_tab == *tab_id);
                if clear_er_scroll_drag {
                    self.er_canvas.borrow_mut().er_scroll_drag = None;
                }
                if self
                    .er_canvas
                    .borrow()
                    .er_node_drag
                    .as_ref()
                    .is_some_and(|(drag_tab, ..)| *drag_tab == *tab_id)
                {
                    self.er_canvas.borrow_mut().er_node_drag = None;
                }
                // 字段手动连线拖拽/悬停/本帧节点缓存均为 tab 级状态，随 tab 关闭回收。
                if self
                    .er_canvas
                    .borrow()
                    .er_link_drag
                    .as_ref()
                    .is_some_and(|d| d.tab == *tab_id)
                {
                    self.er_canvas.borrow_mut().er_link_drag = None;
                }
                self.er_canvas.borrow_mut().er_row_hover.remove(tab_id);
                self.er_canvas.borrow_mut().er_port_hover.remove(tab_id);
                self.er_canvas.borrow_mut().er_frame_nodes.remove(tab_id);
                self.er_canvas
                    .borrow_mut()
                    .er_scene_positions
                    .remove(tab_id);
                self.er_canvas.borrow_mut().er_pinned.remove(tab_id);
                self.er_user_interacted.remove(tab_id);
                self.er_layout_applied.remove(tab_id);
                self.er_auto_placed.remove(tab_id);
                self.er_fit_done.remove(tab_id);
                self.er_canvas.borrow_mut().er_frame_edges.remove(tab_id);
                self.er_depths.remove(tab_id);
                self.er_expanded.remove(tab_id);
                self.er_canvas.borrow_mut().er_viewports.remove(tab_id);
                self.er_scenes.remove(tab_id);
                self.er_canvas.borrow_mut().er_canvas_sizes.remove(tab_id);
                self.er_canvas.borrow_mut().er_canvas_origins.remove(tab_id);
                self.er_all_edges.remove(tab_id);
                self.er_center_refs.remove(tab_id);
                self.er_canvas
                    .borrow_mut()
                    .er_field_highlights
                    .remove(tab_id);
                self.er_last_updated.remove(tab_id);
                self.er_refreshing.remove(tab_id);
                self.er_search_input.remove(tab_id);
                self.er_search_subs.remove(tab_id);
                self.er_search_query.remove(tab_id);
                self.er_search_sel.remove(tab_id);
                self.er_group.remove(tab_id);
                self.er_custom_groups.remove(tab_id);
                self.er_group_positions.remove(tab_id);
                self.er_group_inputs.remove(tab_id);
                self.er_group_dialog_open.remove(tab_id);
                self.er_group_dialog_focus.remove(tab_id);
                self.er_group_table_inputs.remove(tab_id);
                self.er_group_table_subs.remove(tab_id);
                self.er_group_table_query.remove(tab_id);
                self.er_group_members_only.remove(tab_id);
                self.er_group_built.remove(tab_id);
                self.er_canvas.borrow_mut().er_minimap_rect.remove(tab_id);
                self.er_export_open.remove(tab_id);
                self.er_export_sel.remove(tab_id);
                self.er_export_focus.remove(tab_id);
                self.er_last_import.remove(tab_id);
                self.er_view_restored.remove(tab_id);
                self.er_view_save_failed.remove(tab_id);
                self.er_previous_layout.remove(tab_id);
                self.er_generation.remove(tab_id);
                self.er_scope_keys.remove(tab_id);
                self.er_relationship_scope_keys.remove(tab_id);
                self.er_relationships.remove(tab_id);
                self.er_relationship_loading.remove(tab_id);
                self.er_relationship_tasks.remove(tab_id);
                self.er_relationship_errors.remove(tab_id);
                self.er_relationship_panel_open.remove(tab_id);
                self.er_relationship_panel_focus.remove(tab_id);
                self.er_relationship_form_open.remove(tab_id);
                self.er_relationship_form_editing.remove(tab_id);
                self.er_relationship_form_role_inputs.remove(tab_id);
                self.er_relationship_form_description_inputs.remove(tab_id);
                self.er_relationship_form_left_tables.remove(tab_id);
                self.er_relationship_form_right_tables.remove(tab_id);
                self.er_relationship_form_pairs.remove(tab_id);
                self.er_relationship_form_filters.remove(tab_id);
                self.er_relationship_form_cardinality.remove(tab_id);
                self.er_relationship_form_subscriptions.remove(tab_id);
                self.er_relationship_panel_width.remove(tab_id);
                self.er_relationship_panel_selected.remove(tab_id);
                self.er_rebind_pending.remove(tab_id);
                self.er_rebind_auto.remove(tab_id);
                self.er_rebind_tasks.remove(tab_id);
                self.er_rebuild_review_tasks.remove(tab_id);
                if self
                    .er_relationship_panel_resize_start
                    .as_ref()
                    .is_some_and(|_| self.er_relationship_scope_keys.contains_key(tab_id))
                {
                    // 拖动起点跟随最靠后的 ER 标签；简单起见关闭时清空。
                    self.er_relationship_panel_resize_start = None;
                }
                self.er_relationship_delete_pending.remove(tab_id);
                self.er_relationship_delete_undo.remove(tab_id);
                let clear_er_viewport_drag = self
                    .er_canvas
                    .borrow()
                    .er_viewport_drag
                    .as_ref()
                    .is_some_and(|(drag_tab, _, _, _, _)| *drag_tab == *tab_id);
                if clear_er_viewport_drag {
                    self.er_canvas.borrow_mut().er_viewport_drag = None;
                }
                // Redis Key 列表展示模式 / 展开态 / 叶子选中 / hover 均为 tab 级状态，随 tab 关闭回收。
                self.redis_key_list_modes.remove(tab_id);
                self.redis_key_list_expanded.remove(tab_id);
                self.redis_key_list_selected_leaf.remove(tab_id);
                self.redis_key_list_folder_hovered.remove(tab_id);
                self.redis_key_list_uniform_scroll.remove(tab_id);
                self.redis_key_folder_visible_cache.remove(tab_id);
                self.redis_key_list_loaded.remove(tab_id);
                self.redis_key_pending_selection.remove(tab_id);
                if self.redis_key_list_hovered_tab == Some(*tab_id) {
                    self.redis_key_list_hovered_tab = None;
                }
                self.redis_key_value_drafts
                    .retain(|(draft_tab_id, _), _| draft_tab_id != tab_id);
                self.redis_key_name_drafts
                    .retain(|(draft_tab_id, _), _| draft_tab_id != tab_id);
                self.redis_key_ttl_drafts
                    .retain(|(draft_tab_id, _), _| draft_tab_id != tab_id);
                self.redis_set_member_search_queries
                    .retain(|(search_tab_id, _), _| search_tab_id != tab_id);
                self.redis_set_member_search_pages
                    .retain(|(search_tab_id, _, _), _| search_tab_id != tab_id);
                self.redis_set_member_search_generation.remove(&tab_id.0);
                self.redis_set_member_search_debounce = None;
                self.redis_set_member_search_debounce_until = None;
                if self
                    .redis_set_member_search_active
                    .as_ref()
                    .is_some_and(|(active_tab_id, _)| active_tab_id == tab_id)
                {
                    self.redis_set_member_search_active = None;
                }
                if self
                    .redis_set_member_search_loading
                    .as_ref()
                    .is_some_and(|(loading_tab_id, _, _)| loading_tab_id == tab_id)
                {
                    self.redis_set_member_search_loading = None;
                }
                if self
                    .redis_set_member_search_more_loading
                    .as_ref()
                    .is_some_and(|(more_tab_id, _, _)| more_tab_id == tab_id)
                {
                    self.redis_set_member_search_more_loading = None;
                }
                if self
                    .redis_key_value_active
                    .as_ref()
                    .is_some_and(|(active_tab_id, _)| active_tab_id == tab_id)
                {
                    self.redis_key_value_active = None;
                }
                if self
                    .redis_key_meta_active
                    .as_ref()
                    .is_some_and(|(active_tab_id, _)| active_tab_id == tab_id)
                {
                    self.redis_key_meta_active = None;
                    self.redis_key_meta_editing = None;
                }
                if self
                    .pending_redis_key_delete
                    .as_ref()
                    .is_some_and(|pending| pending.tab_id == *tab_id)
                {
                    self.pending_redis_key_delete = None;
                }
                if self
                    .pending_redis_stream_entry_add
                    .as_ref()
                    .is_some_and(|pending| pending.tab_id == *tab_id)
                {
                    self.pending_redis_stream_entry_add = None;
                }
                if self
                    .pending_redis_stream_entry_delete
                    .as_ref()
                    .is_some_and(|pending| pending.tab_id == *tab_id)
                {
                    self.pending_redis_stream_entry_delete = None;
                }
                if self
                    .pending_redis_hash_field_drawer
                    .as_ref()
                    .is_some_and(|pending| pending.tab_id == *tab_id)
                {
                    self.pending_redis_hash_field_drawer = None;
                    self.redis_hash_field_rows.clear();
                    self.redis_hash_field_drawer_rows.clear();
                }
                if self
                    .pending_redis_zset_member_drawer
                    .as_ref()
                    .is_some_and(|pending| pending.tab_id == *tab_id)
                {
                    self.pending_redis_zset_member_drawer = None;
                    self.redis_zset_member_rows.clear();
                    self.redis_zset_member_drawer_rows.clear();
                }
                if self
                    .pending_redis_list_item_drawer
                    .as_ref()
                    .is_some_and(|pending| pending.tab_id == *tab_id)
                {
                    self.pending_redis_list_item_drawer = None;
                    self.redis_list_item_drawer_rows.clear();
                }
                self.redis_hash_field_search_queries
                    .retain(|(search_tab_id, _), _| search_tab_id != tab_id);
                self.redis_hash_field_search_pages
                    .retain(|(search_tab_id, _, _), _| search_tab_id != tab_id);
                self.redis_hash_field_search_generation.remove(&tab_id.0);
                self.redis_hash_field_search_debounce = None;
                self.redis_hash_field_search_debounce_until = None;
                if self
                    .redis_hash_field_search_active
                    .as_ref()
                    .is_some_and(|(active_tab_id, _)| active_tab_id == tab_id)
                {
                    self.redis_hash_field_search_active = None;
                }
                self.redis_zset_member_search_queries
                    .retain(|(search_tab_id, _), _| search_tab_id != tab_id);
                self.redis_zset_member_search_pages
                    .retain(|(search_tab_id, _, _), _| search_tab_id != tab_id);
                self.redis_zset_member_search_generation.remove(&tab_id.0);
                self.redis_zset_member_search_debounce = None;
                self.redis_zset_member_search_debounce_until = None;
                if self
                    .redis_zset_member_search_active
                    .as_ref()
                    .is_some_and(|(active_tab_id, _)| active_tab_id == tab_id)
                {
                    self.redis_zset_member_search_active = None;
                }
                self.redis_list_item_search_queries
                    .retain(|(search_tab_id, _), _| search_tab_id != tab_id);
                self.redis_list_item_search_pages
                    .retain(|(search_tab_id, _, _), _| search_tab_id != tab_id);
                self.redis_list_item_search_generation.remove(&tab_id.0);
                if self
                    .redis_list_item_search_active
                    .as_ref()
                    .is_some_and(|(active_tab_id, _)| active_tab_id == tab_id)
                {
                    self.redis_list_item_search_active = None;
                }
                self._redis_key_value_apply_tasks
                    .remove(&redis_key_value_apply_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_set_member_search_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_set_member_mutation_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_hash_field_search_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_hash_field_mutation_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_zset_member_search_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_zset_member_mutation_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_list_item_search_task_id(*tab_id));
                self._data_load_tasks
                    .remove(&redis_list_item_mutation_task_id(*tab_id));
                self.data_filter_modes.remove(tab_id);
                self.data_filter_texts.remove(tab_id);
                self.data_filter_condition_completion_signatures
                    .remove(tab_id);
                self.data_sort_texts.remove(tab_id);
                self.data_filter_panel_heights.remove(tab_id);
                if self
                    .data_filter_panel_resize_start
                    .is_some_and(|start| start.tab_id == *tab_id)
                {
                    self.data_filter_panel_resize_start = None;
                }
                self.data_filter_applying_tabs.remove(tab_id);
                self._data_filter_apply_tasks.remove(&tab_id.0);
                self._data_filter_apply_generations.remove(&tab_id.0);
                self.data_total_rows.remove(tab_id);
                self._data_total_count_tasks.remove(tab_id);
                self._data_total_count_generations.remove(tab_id);
                self.data_search_panels.remove(tab_id);
                self.data_search_queries.remove(tab_id);
                self.data_search_active_matches.remove(tab_id);
                self.data_search_highlight_all_tabs.remove(tab_id);
                if self
                    .data_cell_editing
                    .as_ref()
                    .is_some_and(|editing| editing.tab_id == *tab_id)
                {
                    self.data_cell_editing = None;
                }
                if self
                    .data_cell_context_menu
                    .as_ref()
                    .is_some_and(|menu| menu.tab_id == *tab_id)
                {
                    self.data_cell_context_menu = None;
                }
                if self.pending_apply_data_changes == Some(*tab_id) {
                    self.pending_apply_data_changes = None;
                }
                self.visible_table_fields.remove(tab_id);
                self.pinned_tabs.remove(tab_id);
                self.tab_order.retain(|order_tab_id| order_tab_id != tab_id);
                if self.field_filter_popover == Some(*tab_id) {
                    self.field_filter_popover = None;
                }
                if self.field_jump_popover == Some(*tab_id) {
                    self.field_jump_popover = None;
                    self.field_jump_search.clear();
                    self.field_jump_selected = 0;
                    self.field_jump_restore_x = None;
                    self.field_jump_restore_visible = None;
                }
                if self
                    .data_filter_popover
                    .is_some_and(|popover| popover.tab_id == *tab_id)
                {
                    self.data_filter_popover = None;
                }
                self.sync_table_hover_overlay_block(cx);
            }
            _ => {}
        }
    }
}
