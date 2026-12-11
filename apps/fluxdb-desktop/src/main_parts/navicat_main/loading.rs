impl NavicatMain {
    // ------------------------------------------------------------ 查询编辑器纯逻辑辅助
    //
    // 通用编辑器不感知 SQL 语义，以下方法基于编辑器文本 / 选区 + 适配层语句切分，
    // 提供 statement / selection 语义，供执行路径与工具栏使用。

    /// 取查询屏当前文本。
    fn query_editor_text(&self, key: QueryPaneKey, cx: &Context<Self>) -> String {
        self.query_editors
            .get(&key)
            .map(|editor| editor.read(cx).text())
            .unwrap_or_default()
    }

    /// 取当前选区字节区间（空选区为 `cursor..cursor`）。
    fn query_selection_range(&self, key: QueryPaneKey, cx: &Context<Self>) -> std::ops::Range<usize> {
        self.query_editors
            .get(&key)
            .map(|editor| {
                let range = editor.read(cx).selection_range();
                range.start..range.end
            })
            .unwrap_or(0..0)
    }

    /// 取当前全部语句列表（带稳定 id）。
    ///
    /// 按编辑器缓冲区版本缓存：工具栏每帧都要判断当前语句能否 Explain，
    /// 不能每帧重新分词整篇 SQL——4MB 文件会直接把 UI 卡死。
    fn query_statement_runs(
        &mut self,
        key: QueryPaneKey,
        cx: &Context<Self>,
    ) -> Rc<Vec<SqlStatementRun>> {
        let version = self
            .query_editors
            .get(&key)
            .map(|editor| editor.read(cx).buffer_version());
        if let Some(version) = version
            && let Some((cached_version, runs)) = self.query_statement_runs_cache.get(&key)
            && *cached_version == version
        {
            return runs.clone();
        }
        let text = self.query_editor_text(key, cx);
        let runs = Rc::new(sql_editor_adapter::build_statement_runs(
            &text,
            self.query_editor_database_kind(key.tab_id),
        ));
        if let Some(version) = version {
            self.query_statement_runs_cache
                .insert(key, (version, runs.clone()));
        }
        runs
    }

    /// 语句执行状态映射：写入某条语句状态（语句被编辑后 id 变化自然衰减）。
    ///
    /// 写入与 SqlAdapter 共享的状态仓库，并通知该 tab 的编辑器重绘，使行背景装饰
    /// 即时反映运行结果。仓库为空（无该 tab 的仓库）时仅记日志，不 panic。
    fn set_statement_status(
        &mut self,
        key: QueryPaneKey,
        id: SqlStatementId,
        status: SqlStatementStatus,
        cx: &mut Context<Self>,
    ) {
        if let Some(store) = self.query_statement_statuses.get(&key) {
            if let Ok(mut map) = store.lock() {
                map.set_id_status(id, status);
            }
        }
        if let Some(editor) = self.query_editors.get(&key) {
            let editor = editor.clone();
            editor.update(cx, |_, cx| cx.notify());
        }
    }

    /// 选中的 SQL 文本（非空选区且 trim 后非空）。
    fn selected_sql_text(&self, key: QueryPaneKey, cx: &Context<Self>) -> Option<String> {
        let range = self.query_selection_range(key, cx);
        if range.start >= range.end {
            return None;
        }
        let text = self.query_editor_text(key, cx);
        let selected = text.get(range)?.trim().to_string();
        (!selected.is_empty()).then_some(selected)
    }

    /// 选区恰好完整命中某条语句（trim 语义对齐旧实现）时返回该语句。
    fn selected_complete_statement(
        &mut self,
        key: QueryPaneKey,
        cx: &Context<Self>,
    ) -> Option<SqlStatementRun> {
        let range = self.query_selection_range(key, cx);
        if range.start >= range.end {
            return None;
        }
        let text = self.query_editor_text(key, cx);
        let selected = trim_range(&text, range)?;
        // 普通 SQL 的语句区间不含结尾分号，但用户全选一整行时通常会把 `;` 一起选进来。
        // 比较前去掉选区的结尾分号，避免“完整语句却按钮不可用”。
        let selected_text = &text[selected.clone()];
        self.query_statement_runs(key, cx)
            .iter()
            .find(|statement| selection_matches_statement(selected_text, &statement.text))
            .cloned()
    }

    /// 光标所在语句。
    fn current_statement(
        &mut self,
        key: QueryPaneKey,
        cx: &Context<Self>,
    ) -> Option<SqlStatementRun> {
        let cursor = self
            .query_editors
            .get(&key)
            .map(|editor| {
                let editor = editor.read(cx);
                editor.cursor_offset().min(editor.buffer_len())
            })
            .unwrap_or(0);
        self.query_statement_runs(key, cx)
            .iter()
            .find(|statement| statement.range.start <= cursor && cursor <= statement.range.end)
            .cloned()
    }

    /// 当前选中语句的 EXPLAIN 版本（仅 `EXPLAIN` 前缀方言的 EXPLAIN / SELECT / WITH）。
    fn selected_explain_sql_text(&mut self, key: QueryPaneKey, cx: &Context<Self>) -> Option<String> {
        // 与 Run 的取数顺序一致：完整语句选区 → 选区原文 → 光标所在语句。
        // 用户选了什么就解释什么，不会偷偷换成全文或另一条语句。
        let source = self
            .selected_complete_statement(key, cx)
            .map(|statement| statement.text)
            .or_else(|| self.selected_sql_text(key, cx))
            .or_else(|| self.current_statement(key, cx).map(|statement| statement.text))?;
        sql_editor_adapter::explain_sql_text(&source, self.query_editor_database_kind(key.tab_id))
    }

    /// 编辑器触发 Execute 事件时的统一入口：按区间还原语句执行，否则按文本执行。
    /// `mode` 表达用户本次操作的真实意图（Run/Select/Explain），不得丢弃：
    /// Explain 路由到 EXPLAIN 包装路径，Run/Select 走语句/文本执行（整改 6.1/6.2 模式保真）。
    fn start_query_execute_event(
        &mut self,
        key: QueryPaneKey,
        editor: Entity<editor_component::Editor>,
        range: fluxdb_editor_core::Range,
        mode: fluxdb_editor_core::ExecuteMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }
        // 按 range 还原成语句（用于状态追踪）；匹配不到则按该区间文本执行。
        // 事件不再携带全文，文本在此按需从编辑器读取。
        let full = editor.read(cx).text();
        let statement =
            sql_editor_adapter::build_statement_runs(&full, self.query_editor_database_kind(key.tab_id))
            .into_iter()
            .find(|statement| {
                statement.range.start == range.start && statement.range.end == range.end
            });

        // Explain 模式（cmd-shift-e）：把本次执行单元包装为 EXPLAIN 语句后按文本执行，
        // 与 Run/Select 走不同路径；不可解释的语句给出提示而非静默忽略。
        if mode == fluxdb_editor_core::ExecuteMode::Explain {
            let source = match statement {
                Some(statement) => statement.text,
                None => editor
                    .read(cx)
                    .text_in_range(fluxdb_editor_core::Range::new(range.start, range.end)),
            };
            // 手写的 EXPLAIN ANALYZE 会真正执行 SQL；解释入口不替用户做实际执行，
            // 与工具栏按钮保持同一条安全规则，用户仍可直接 Run。
            if sql_editor_adapter::explain_analyze_requested(&source) {
                self.show_message(
                    tr("app.query.plan.analyze_blocked").as_ref(),
                    AppMessageKind::Warning,
                    cx,
                );
                return;
            }
            match sql_editor_adapter::explain_sql_text(
                &source,
                self.query_editor_database_kind(key.tab_id),
            ) {
                Some(explain) => {
                    // 手写 EXPLAIN 已由 explain_sql_text 原样返回；这里只接管该屏结果页，
                    // 不改变用户语句，避免重复包装或误判实际执行。
                    self.query_output_tabs.insert(key, QueryOutputTab::Plan);
                    self.start_query_text_execution(key, explain, window, cx);
                }
                None => {
                    self.show_message(tr("app.query.error.explain_unsupported").as_ref(), AppMessageKind::Warning, cx);
                }
            }
            return;
        }

        // Run / Select：按语句或区间文本执行（Select 为只读语义，与 Run 共享执行流程）。
        if let Some(statement) = statement {
            self.start_query_statement_execution(key, editor, statement, window, cx);
        } else {
            let text = editor
                .read(cx)
                .text_in_range(fluxdb_editor_core::Range::new(range.start, range.end));
            self.start_query_text_execution(key, text, window, cx);
        }
    }
}

/// 把选区/语句字节区间 trim 到首尾非空白（与旧实现语义一致）。
/// 选区是否覆盖同一条完整语句；允许用户把结尾 `;` 一起选中。
fn selection_matches_statement(selected: &str, statement: &str) -> bool {
    let selected = selected.trim_end();
    let selected = selected
        .strip_suffix(';')
        .map(str::trim_end)
        .unwrap_or(selected);
    statement.trim_end() == selected
}

fn trim_range(text: &str, range: std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
    let mut start = range.start.min(text.len());
    let mut end = range.end.min(text.len());
    while start < end {
        let ch = text.get(start..)?.chars().next()?;
        if !ch.is_whitespace() {
            break;
        }
        start += ch.len_utf8();
    }
    while end > start {
        let ch = text.get(..end)?.chars().next_back()?;
        if !ch.is_whitespace() {
            break;
        }
        end -= ch.len_utf8();
    }
    (start < end).then_some(start..end)
}

// 注：`explain_sql_text` / `first_sql_keyword` 已随旧 sql_editor 模块移除，迁移至
// `sql_editor_adapter`（statements.rs），本文件通过 `sql_editor_adapter::explain_sql_text` 引用。

impl NavicatMain {
    fn start_query_statement_execution(
        &mut self,
        key: QueryPaneKey,
        sql_editor: Entity<editor_component::Editor>,
        statement: SqlStatementRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        if self.prepare_query_parameter_prompt(
            key,
            &statement.text,
            PendingQueryExecution::Statement {
                statement: statement.clone(),
            },
            window,
            cx,
        ) {
            return;
        }
        if self.request_dangerous_query_confirmation(
            key,
            &statement.text,
            PendingQueryExecution::Statement {
                statement: statement.clone(),
            },
            cx,
        ) {
            return;
        }

        self.start_query_statement_execution_resolved(
            key,
            sql_editor,
            statement.clone(),
            statement.text.clone(),
            cx,
        );
    }

    fn start_query_statement_execution_resolved(
        &mut self,
        key: QueryPaneKey,
        _sql_editor: Entity<editor_component::Editor>,
        statement: SqlStatementRun,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        self.query_execution_sources
            .insert(key, vec![statement.clone()]);
        self.set_statement_status(key, statement.id, SqlStatementStatus::Running, cx);
        self.dispatch(
            AppCommand::StartQueryExecution {
                tab_id: key.tab_id,
                pane_id: key.pane_id,
            },
            cx,
        );
        let mut controller = self.controller.clone();
        let statement_id = statement.id;
        let tab_id = key.tab_id;
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    match controller.dispatch(AppCommand::ExecuteQueryText {
                        tab_id,
                        pane_id: key.pane_id,
                        text,
                    }) {
                        AppEvent::QueryFinished(_, _, execution) => Ok(execution),
                        AppEvent::Failed(error) => Err(error),
                        _ => Err(fluxdb_core::UserFacingError {
                            title: tr("app.query.error.execution").to_string(),
                            message: tr("app.query.error.no_result").to_string(),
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
                    this._query_execute_tasks.remove(&key);
                    let status = if result
                        .as_ref()
                        .is_ok_and(|execution| execution.summaries.iter().all(|summary| summary.success))
                    {
                        SqlStatementStatus::Success
                    } else {
                        SqlStatementStatus::Failure
                    };
                    this.set_statement_status(key, statement_id, status, cx);
                    let tab_still_exists = this
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == tab_id);
                    if tab_still_exists {
                        this.dispatch(
                            AppCommand::FinishQueryExecution {
                                tab_id: key.tab_id,
                                pane_id: key.pane_id,
                                result,
                            },
                            cx,
                        );
                    }
                });
            });
        });
        self._query_execute_tasks.insert(key, task);
    }

    fn start_query_text_execution(
        &mut self,
        key: QueryPaneKey,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        if self.prepare_query_parameter_prompt(
            key,
            &text,
            PendingQueryExecution::Text,
            window,
            cx,
        ) {
            return;
        }
        if self.request_dangerous_query_confirmation(key, &text, PendingQueryExecution::Text, cx)
        {
            return;
        }

        self.start_query_text_execution_resolved(key, text, cx);
    }

    fn start_query_text_execution_resolved(
        &mut self,
        key: QueryPaneKey,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        self.query_execution_sources.remove(&key);
        self.dispatch(
            AppCommand::StartQueryExecution {
                tab_id: key.tab_id,
                pane_id: key.pane_id,
            },
            cx,
        );
        let mut controller = self.controller.clone();
        let tab_id = key.tab_id;
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    match controller.dispatch(AppCommand::ExecuteQueryText {
                        tab_id,
                        pane_id: key.pane_id,
                        text,
                    }) {
                        AppEvent::QueryFinished(_, _, execution) => Ok(execution),
                        AppEvent::Failed(error) => Err(error),
                        _ => Err(fluxdb_core::UserFacingError {
                            title: tr("app.query.error.execution").to_string(),
                            message: tr("app.query.error.no_result").to_string(),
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
                    this._query_execute_tasks.remove(&key);
                    let tab_still_exists = this
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == tab_id);
                    if tab_still_exists {
                        this.dispatch(
                            AppCommand::FinishQueryExecution {
                                tab_id: key.tab_id,
                                pane_id: key.pane_id,
                                result,
                            },
                            cx,
                        );
                    }
                });
            });
        });
        self._query_execute_tasks.insert(key, task);
    }

    fn start_query_result_page_refresh(
        &mut self,
        request: QueryResultRefreshRequest,
        cx: &mut Context<Self>,
    ) {
        let key = QueryPaneKey::new(request.tab_id, request.pane_id);
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        self.query_execution_sources.remove(&key);
        self.dispatch(
            AppCommand::StartQueryExecution {
                tab_id: request.tab_id,
                pane_id: request.pane_id,
            },
            cx,
        );
        let mut controller = self.controller.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn({
                    let sql = request.sql.clone();
                    let options = QueryExecutionOptions {
                        page_offset: request.offset,
                        page_size: request.limit,
                        ..QueryExecutionOptions::default()
                    };
                    async move {
                        match controller.dispatch(AppCommand::ExecuteQueryTextWithOptions {
                            tab_id: request.tab_id,
                            pane_id: request.pane_id,
                            text: sql,
                            options,
                        }) {
                            AppEvent::QueryFinished(_, _, execution) => Ok(execution),
                            AppEvent::Failed(error) => Err(error),
                            _ => Err(fluxdb_core::UserFacingError {
                                title: tr("app.query.error.refresh").to_string(),
                                message: tr("app.query.error.no_result").to_string(),
                                detail: None,
                                retryable: true,
                            }),
                        }
                    }
                })
                .await;

            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this._query_execute_tasks.remove(&key);
                    let tab_still_exists = this
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == request.tab_id);
                    if tab_still_exists {
                        this.dispatch(
                            AppCommand::FinishQueryResultPageRefresh {
                                tab_id: request.tab_id,
                                pane_id: request.pane_id,
                                result_index: request.result_index,
                                page_index: request.page_index,
                                result,
                            },
                            cx,
                        );
                    }
                });
            });
        });
        self._query_execute_tasks.insert(key, task);
    }

    fn start_query_selected_execution(
        &mut self,
        key: QueryPaneKey,
        sql_editor: Entity<editor_component::Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(statement) = self.selected_complete_statement(key, cx) {
            self.start_query_statement_execution(key, sql_editor, statement, window, cx);
            return true;
        }

        if let Some(text) = self.selected_sql_text(key, cx) {
            self.start_query_text_execution(key, text, window, cx);
            return true;
        }

        if let Some(statement) = self.current_statement(key, cx) {
            self.start_query_statement_execution(key, sql_editor, statement, window, cx);
            return true;
        }

        false
    }

    fn start_query_explain_execution(
        &mut self,
        key: QueryPaneKey,
        sql_editor: Entity<editor_component::Editor>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let _ = &sql_editor;
        let Some(text) = self.selected_explain_sql_text(key, cx) else {
            return false;
        };
        // `EXPLAIN ANALYZE` 会真正执行 SQL；工具栏的“解释”按钮只做预估计划，
        // 不能把实际执行当成计划预览。以警告拦住，用户仍可在编辑器主动运行。
        if sql_editor_adapter::explain_analyze_requested(&text) {
            self.show_message(
                tr("app.query.plan.analyze_blocked").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return false;
        }

        self.query_output_tabs.insert(key, QueryOutputTab::Plan);
        self.start_query_text_execution(key, text, _window, cx);
        true
    }

    /// 工具栏「停止」：请求取消该标签正在执行的查询。
    ///
    /// 只置位取消标志交给后台执行线程（PG 会在检查点用 CancelToken 通知服务端），
    /// 不复用 `_query_execute_tasks` 的取消：线程收尾后仍要走 `FinishQueryExecution`，
    /// 结果区才能如实显示「已取消：结果待核实」，而不是把整块结果清空或谎报成功。
    fn request_query_cancel(&mut self, key: QueryPaneKey, cx: &mut Context<Self>) {
        if !self._query_execute_tasks.contains_key(&key) {
            return;
        }
        self.dispatch(
            AppCommand::CancelQueryExecution {
                tab_id: key.tab_id,
                pane_id: key.pane_id,
            },
            cx,
        );
        self.show_message(tr("app.query.toast.stop_requested").as_ref(), AppMessageKind::Info, cx);
    }

    fn start_query_execution(&mut self, key: QueryPaneKey, window: &mut Window, cx: &mut Context<Self>) {
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        if let Some(sql_editor) = self.query_editors.get(&key).cloned()
            && self.start_query_selected_execution(key, sql_editor, window, cx)
        {
            return;
        }

        let statements = (*self.query_statement_runs(key, cx)).clone();

        let text = self.query_editor_text(key, cx);
        if self.prepare_query_parameter_prompt(
            key,
            &text,
            PendingQueryExecution::All {
                statements: statements.clone(),
            },
            window,
            cx,
        ) {
            return;
        }
        if self.request_dangerous_query_confirmation(
            key,
            &text,
            PendingQueryExecution::All {
                statements: statements.clone(),
            },
            cx,
        ) {
            return;
        }

        self.start_query_all_execution_resolved(key, statements, None, cx);
    }

    fn start_query_all_execution_resolved(
        &mut self,
        key: QueryPaneKey,
        statements: Vec<SqlStatementRun>,
        text: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self._query_execute_tasks.contains_key(&key) {
            self.show_message(tr("app.query.error.running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        self.query_execution_sources
            .insert(key, statements.clone());
        for statement in &statements {
            self.set_statement_status(key, statement.id, SqlStatementStatus::Running, cx);
        }

        self.dispatch(
            AppCommand::StartQueryExecution {
                tab_id: key.tab_id,
                pane_id: key.pane_id,
            },
            cx,
        );
        let mut controller = self.controller.clone();
        let tab_id = key.tab_id;
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    let pane_id = key.pane_id;
                    let event = if let Some(text) = text {
                        controller.dispatch(AppCommand::ExecuteQueryText {
                            tab_id,
                            pane_id,
                            text,
                        })
                    } else {
                        controller.dispatch(AppCommand::ExecuteQuery { tab_id, pane_id })
                    };
                    match event {
                        AppEvent::QueryFinished(_, _, execution) => Ok(execution),
                        AppEvent::Failed(error) => Err(error),
                        _ => Err(fluxdb_core::UserFacingError {
                            title: tr("app.query.error.execution").to_string(),
                            message: tr("app.query.error.no_result").to_string(),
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
                    this._query_execute_tasks.remove(&key);
                    {
                        let statuses = match &result {
                            Ok(execution) => statements
                                .iter()
                                .enumerate()
                                .map(|(index, statement)| {
                                    let status = if execution
                                        .summaries
                                        .get(index)
                                        .is_some_and(|summary| summary.success)
                                    {
                                        SqlStatementStatus::Success
                                    } else {
                                        SqlStatementStatus::Failure
                                    };
                                    (statement.id, status)
                                })
                                .collect::<Vec<_>>(),
                            Err(_) => statements
                                .iter()
                                .map(|statement| (statement.id, SqlStatementStatus::Failure))
                                .collect::<Vec<_>>(),
                        };
                        for (statement_id, status) in statuses {
                            this.set_statement_status(key, statement_id, status, cx);
                        }
                    }
                    let tab_still_exists = this
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == tab_id);
                    if tab_still_exists {
                        this.dispatch(
                            AppCommand::FinishQueryExecution {
                                tab_id: key.tab_id,
                                pane_id: key.pane_id,
                                result,
                            },
                            cx,
                        );
                    }
                });
            });
        });
        self._query_execute_tasks.insert(key, task);
    }

    fn table_info_highlighted_column(&self, tab_id: TabId) -> Option<String> {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => editor.table_info.highlighted_column.clone(),
                _ => None,
            })
    }

    fn scroll_to_data_column(&mut self, tab_id: TabId, column: &str, cx: &mut Context<Self>) {
        let Some(page) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => editor.page.as_ref(),
                _ => None,
            })
        else {
            return;
        };
        let visible_fields = self.visible_table_fields.get(&tab_id);
        let visible_columns = page
            .columns
            .iter()
            .filter(|data_column| {
                visible_fields
                    .map(|fields| fields.contains(&data_column.name))
                    .unwrap_or(true)
            })
            .collect::<Vec<_>>();
        let Some(column_ix) = visible_columns
            .iter()
            .position(|data_column| data_column.name == column)
            .map(|ix| ix + 1)
        else {
            return;
        };
        let Some(table_state) = self.data_table_states.get(&tab_id).cloned() else {
            return;
        };
        let redis_table_width = table_state.read(cx).delegate().redis_table_width();
        let changes = self.data_changes_for_tab(tab_id);
        let column_choices = self.column_choices_for_tab(tab_id);
        let mut delegate = DataPageTableDelegate::from_page_with_rule(
            cx.entity().downgrade(),
            tab_id,
            DATA_EDITOR_PANE,
            Arc::new(page.clone()),
            self.data_sort_rules.get(&tab_id).map(Vec::as_slice),
            self.visible_table_fields.get(&tab_id),
            &column_choices,
            changes.as_ref(),
            self.data_search_queries.get(&tab_id).map(String::as_str),
            self.data_search_active_matches.get(&tab_id).copied(),
            self.data_search_highlight_all_tabs.contains(&tab_id),
            Some(column.to_string()),
            None,
            self.data_cell_edit_input.clone(),
            self.data_cell_editing.clone(),
            self.temporal_part_input.clone(),
            self.temporal_part_editing,
            true,
            redis_table_width,
            self.data_table_sort_handler(cx),
        );
        self.apply_foreign_key_targets_to_delegate(tab_id, &mut delegate);
        if !delegate.redis_page {
            self.apply_data_table_column_widths(&mut delegate, cx);
        }
        table_state.update(cx, |table, cx| {
            *table.delegate_mut() = delegate;
            table.scroll_to_col(column_ix, cx);
            table.refresh(cx);
        });
    }

    fn request_dangerous_query_confirmation(
        &mut self,
        key: QueryPaneKey,
        text: &str,
        execution: PendingQueryExecution,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings = &self.controller.state().settings;
        if !settings.confirm_dangerous_sql
            || !is_dangerous_sql(text, &settings.dangerous_sql_actions)
        {
            return false;
        }
        self.pending_dangerous_query = Some(PendingDangerousQuery {
            key,
            text: text.to_string(),
            execution,
        });
        cx.notify();
        true
    }

    fn cancel_dangerous_query(&mut self, cx: &mut Context<Self>) {
        self.pending_dangerous_query = None;
        cx.notify();
    }

    fn confirm_dangerous_query(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_dangerous_query.take() else {
            return;
        };
        match pending.execution {
            PendingQueryExecution::All { statements } => {
                self.start_query_all_execution_resolved(
                    pending.key,
                    statements,
                    Some(pending.text),
                    cx,
                );
            }
            PendingQueryExecution::Text => {
                self.start_query_text_execution_resolved(pending.key, pending.text, cx);
            }
            PendingQueryExecution::Statement { statement } => {
                let Some(sql_editor) = self.query_editors.get(&pending.key).cloned() else {
                    self.show_message(tr("app.query.error.editor_not_ready").as_ref(), AppMessageKind::Warning, cx);
                    return;
                };
                self.start_query_statement_execution_resolved(
                    pending.key,
                    sql_editor,
                    statement,
                    pending.text,
                    cx,
                );
            }
        }
    }

    /// Redis Workbench 执行前拦截：文本含破坏性命令且启用二次确认时，
    /// 挂起待确认目标并返回 true（由渲染层弹出确认弹框）。
    fn request_redis_dangerous_confirmation(
        &mut self,
        tab_id: TabId,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.controller.state().settings.confirm_dangerous_redis
            || !is_dangerous_redis_command(text)
        {
            return false;
        }
        self.pending_dangerous_redis_command = Some(PendingDangerousRedisCommand {
            tab_id,
            text: text.to_string(),
            execution_id: None,
        });
        cx.notify();
        true
    }

    /// 结果区某条执行记录重跑前的危险命令二次确认：确认后按记录 id 重跑该条记录。
    fn request_redis_record_rerun_confirmation(
        &mut self,
        tab_id: TabId,
        text: &str,
        execution_id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.controller.state().settings.confirm_dangerous_redis
            || !is_dangerous_redis_command(text)
        {
            return false;
        }
        self.pending_dangerous_redis_command = Some(PendingDangerousRedisCommand {
            tab_id,
            text: text.to_string(),
            execution_id: Some(execution_id),
        });
        cx.notify();
        true
    }

    fn cancel_dangerous_redis_command(&mut self, cx: &mut Context<Self>) {
        self.pending_dangerous_redis_command = None;
        cx.notify();
    }

    /// 确认危险命令后才真正派发执行：顶部草稿与结果区记录重跑共用同一条后台链路，
    /// 由 `execution_id` 区分（None 执行草稿，Some 重跑该条记录）。
    fn confirm_dangerous_redis_command(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_dangerous_redis_command.take() else {
            return;
        };
        self.run_redis_workbench(pending.tab_id, pending.execution_id, cx);
    }

    /// Redis Workbench 执行入口：把网络 I/O 挪到后台线程，主线程只负责状态回写。
    ///
    /// 三段式与 SQL 执行保持一致：
    /// 1. `Begin` 在主线程同步置运行态并按需清空草稿，loading 立即可见；
    /// 2. `Run` 在 Begin 之前取的控制器副本上执行——副本自己按 `execution_id` 解析待执行
    ///    文本，因此不会被主线程的后续编辑干扰，也不会把整份状态合并回来覆盖用户输入；
    /// 3. `Finish` 回到主线程写结果与历史，标签页已关闭时直接丢弃。
    fn run_redis_workbench(
        &mut self,
        tab_id: TabId,
        execution_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if self._redis_workbench_tasks.contains_key(&tab_id.0) {
            self.show_message(tr("app.redis.error.command_running").as_ref(), AppMessageKind::Warning, cx);
            return;
        }

        // 副本必须在 Begin 之前取：Begin 会清空顶部草稿，后台线程要按清空前的快照解析文本。
        let mut controller = self.controller.clone();
        self.dispatch(AppCommand::BeginRedisWorkbenchExecution {
            tab_id,
            execution_id,
        }, cx);

        let task = cx.spawn(async move |view, cx| {
            let event = cx
                .background_spawn(async move {
                    controller.dispatch(AppCommand::RunRedisWorkbench {
                        tab_id,
                        execution_id,
                    })
                })
                .await;
            let (text, result) = match event {
                AppEvent::RedisWorkbenchCommandsRan { text, result, .. } => (text, result),
                AppEvent::Failed(error) => (String::new(), Err(error)),
                _ => (
                    String::new(),
                    Err(fluxdb_core::UserFacingError {
                        title: tr("app.query.error.execution").to_string(),
                        message: tr("app.redis.error.no_command_result").to_string(),
                        detail: None,
                        retryable: true,
                    }),
                ),
            };

            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this._redis_workbench_tasks.remove(&tab_id.0);
                    let tab_still_exists = this
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == tab_id);
                    if tab_still_exists {
                        this.dispatch(
                            AppCommand::FinishRedisWorkbenchExecution {
                                tab_id,
                                text,
                                result,
                            },
                            cx,
                        );
                    }
                });
            });
        });
        self._redis_workbench_tasks.insert(tab_id.0, task);
        cx.notify();
    }

    /// MongoDB 命令工作台执行入口：与 Redis Workbench 同一套三段式
    /// （Begin 主线程置运行态 → Run 在控制器副本上跑 → Finish 回主线程落记录）。
    ///
    /// `execution_id` 为 `Some` 表示重跑结果区里的某条记录。
    pub(crate) fn run_mongo_workbench(
        &mut self,
        tab_id: TabId,
        execution_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if self._mongo_workbench_tasks.contains_key(&tab_id.0) {
            self.show_message(
                tr("app.mongo.workbench.running").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }
        // 副本必须在 Begin 之前取：Begin 会清空草稿，后台要按清空前的快照解析语句。
        let mut controller = self.controller.clone();
        self.dispatch(
            AppCommand::BeginMongoWorkbenchExecution {
                tab_id,
                execution_id,
            },
            cx,
        );

        let task = cx.spawn(async move |view, cx| {
            let event = cx
                .background_spawn(async move {
                    controller.dispatch(AppCommand::RunMongoWorkbench {
                        tab_id,
                        execution_id,
                    })
                })
                .await;
            let (text, result) = match event {
                AppEvent::MongoWorkbenchRan { text, result, .. } => (text, result),
                AppEvent::Failed(error) => (String::new(), Err(error)),
                _ => (
                    String::new(),
                    Err(fluxdb_core::UserFacingError {
                        title: tr("app.query.error.execution").to_string(),
                        message: tr("app.mongo.error.no_result").to_string(),
                        detail: None,
                        retryable: true,
                    }),
                ),
            };
            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this._mongo_workbench_tasks.remove(&tab_id.0);
                    let tab_still_exists = this
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == tab_id);
                    if tab_still_exists {
                        this.dispatch(
                            AppCommand::FinishMongoWorkbenchExecution {
                                tab_id,
                                text,
                                result,
                            },
                            cx,
                        );
                    }
                });
            });
        });
        self._mongo_workbench_tasks.insert(tab_id.0, task);
        cx.notify();
    }
}


/// 判断一段 Redis 命令文本是否含破坏性/高危命令，需要二次确认。
///
/// 按行粗分命令，取每行首个 argv 词判段；与 Workbench 切分逻辑保持一致，
/// 均把风险词做大写归一处理。
fn is_dangerous_redis_command(text: &str) -> bool {
    text.lines().any(|line| {
        let first = line
            .split_whitespace()
            .next()
            .map(str::to_ascii_uppercase);
        matches!(
            first.as_deref(),
            Some("FLUSHDB") | Some("FLUSHALL") | Some("SHUTDOWN") | Some("DEBUG")
                | Some("SLAVEOF") | Some("REPLICAOF") | Some("CLUSTER")
                | Some("MIGRATE") | Some("CLIENT")
        )
    })
}

/// 判断一段 SQL 文本是否命中已启用的危险操作清单（`enabled` 来自
/// `Settings.dangerous_sql_actions`，见 `DangerousSqlAction::ALL`）。
fn is_dangerous_sql(sql: &str, enabled: &std::collections::BTreeSet<String>) -> bool {
    sql.split(';').any(|s| is_dangerous_sql_statement(s, enabled))
}

fn is_dangerous_sql_statement(
    statement: &str,
    enabled: &std::collections::BTreeSet<String>,
) -> bool {
    let normalized = statement
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    let Some(first) = normalized.first().map(String::as_str) else {
        return false;
    };
    if enabled.contains("drop") && first == "drop" {
        return true;
    }
    if enabled.contains("truncate") && first == "truncate" {
        return true;
    }
    if enabled.contains("update_without_where")
        && first == "update"
        && !normalized.iter().any(|token| token == "where")
    {
        return true;
    }
    if enabled.contains("delete_without_where")
        && first == "delete"
        && !normalized.iter().any(|token| token == "where")
    {
        return true;
    }
    // 只匹配 `alter table`，避免误伤 `alter user` / `alter session` 等。
    if enabled.contains("alter_table")
        && first == "alter"
        && normalized.get(1).map(String::as_str) == Some("table")
    {
        return true;
    }
    false
}


#[cfg(test)]
mod loading_statement_match_tests {
    use super::selection_matches_statement;

    #[test]
    fn trailing_semicolon_does_not_break_complete_statement_match() {
        let sql = "SELECT * FROM `3d_countries` WHERE `id` = 'TEST_C'";
        assert!(selection_matches_statement(sql, sql));
        assert!(selection_matches_statement(&format!("{sql};"), sql));
        assert!(selection_matches_statement(&format!("{sql};  \n"), sql));
        assert!(!selection_matches_statement("SELECT * FROM t", sql));
    }
}
