#[derive(Default)]
struct QueryFilesUi {
    loading: bool,
    task: Option<Task<()>>,
}

/// SQL 文件来源：工具栏/菜单选择，或系统拖入、双击关联、第二实例转发。
enum SqlFileOpenSource {
    Paths(Vec<PathBuf>),
    Picker(SharedString),
}

impl NavicatMain {
    /// 工具栏「打开本地 SQL 文件」：沿用当前查询页签的连接/库/schema。
    fn choose_local_sql_file(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if self.popout_window {
            self.show_message(
                tr("app.popout.single_tab_only").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }
        if self.query_files.loading {
            return;
        }
        let Some(TabKind::QueryEditor(query)) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| &tab.kind)
        else {
            return;
        };
        // 固定用户点击时的执行作用域；选择文件期间切换页面不得改变新查询的目标。
        let scope = (
            query.connection_id,
            query.database.clone(),
            query.schema.clone(),
        );
        self.start_sql_file_open(
            SqlFileOpenSource::Picker(tr("app.query.picker.open_sql")),
            scope,
            true,
            cx,
        );
    }

    /// 系统入口（拖拽 / 文件关联 / 第二实例转发）：`.sql` 走当前连接，本地数据文件走 DuckDB。
    fn open_sql_file_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.popout_window {
            self.show_message(
                tr("app.popout.single_tab_only").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }
        let mut seen = BTreeSet::new();
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| seen.insert(path.clone()))
            .collect();
        let (data_paths, sql_paths): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .partition(|path| fluxdb_app::is_data_file_path(path));
        let sql_paths = sql_paths
            .into_iter()
            .filter(|path| fluxdb_app::is_sql_file_path(path))
            .collect::<Vec<_>>();
        if sql_paths.is_empty() && data_paths.is_empty() {
            self.show_message(
                tr("app.query.error.only_supported_files").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }
        if !data_paths.is_empty() {
            self.open_data_file_paths(data_paths, cx);
        }
        if sql_paths.is_empty() {
            return;
        }
        let Some(scope) = self.sql_file_open_scope() else {
            activate_main_window(cx);
            self.show_message(
                tr("app.query.error.no_connection_sql_file").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return;
        };
        // 双击/转发过来时主窗口可能被其他应用遮住，先激活再打开页签。
        activate_main_window(cx);
        self.start_sql_file_open(SqlFileOpenSource::Paths(sql_paths), scope, false, cx);
    }

    /// 本地 CSV/Parquet/JSON/Excel 用 DuckDB 只读函数打开为数据表页；复用同一内存连接。
    fn open_data_file_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut valid_paths = Vec::with_capacity(paths.len());
        for path in paths {
            match fluxdb_app::data_file_query(&path) {
                Ok(_) => valid_paths.push(path),
                Err(error) => self.show_message(error.message, AppMessageKind::Error, cx),
            }
        }
        if valid_paths.is_empty() {
            return;
        }
        activate_main_window(cx);
        let connection_id = match self
            .controller
            .state()
            .connections
            .iter()
            .find(|connection| {
                connection.config.kind == DatabaseKind::DuckDb
                    && matches!(
                        &connection.config.endpoint,
                        Endpoint::DuckDbFile { path } if path == Path::new(":memory:")
                    )
            })
            .map(|connection| connection.config.id)
        {
            Some(id) => id,
            None => {
                let draft = ConnectionDraft {
                    name: tr("app.connection.local_files_name").to_string(),
                    kind: DatabaseKind::DuckDb,
                    endpoint: Endpoint::DuckDbFile {
                        path: PathBuf::from(":memory:"),
                    },
                    options: std::collections::BTreeMap::new(),
                    redis_profile: None,
                    mysql_profile: None,
                    postgres_profile: None,
                    dameng_profile: None,
                    mongo_profile: None,
                    sqlserver_profile: None,
                    oracle_profile: None,
                };
                let previous = self.controller.clone();
                let event = self
                    .controller
                    .dispatch(AppCommand::CreateConnection(draft));
                if let Err(error) = self
                    .storage
                    .save_connections(&self.controller.connection_configs())
                {
                    self.controller = previous;
                    self.show_message(
                        tr("app.connection.error.save_failed")
                            .replace("%{error}", &error.to_string()),
                        AppMessageKind::Error,
                        cx,
                    );
                    cx.notify();
                    return;
                }
                self.persist_sidebar_layout();
                match event {
                    AppEvent::ConnectionCreated(config) => config.id,
                    _ => return,
                }
            }
        };
        let mut opened_any = false;
        for path in valid_paths {
            opened_any = true;
            self.dispatch(
                AppCommand::OpenLocalDataFile {
                    connection_id,
                    path,
                },
                cx,
            );
        }
        if opened_any {
            self.show_message(
                tr("app.query.toast.data_file_opened").as_ref(),
                AppMessageKind::Success,
                cx,
            );
        }
    }

    fn sql_file_open_scope(&self) -> Option<(ConnectionId, Option<String>, Option<String>)> {
        if let Some(query) = self
            .controller
            .state()
            .active_tab()
            .and_then(|tab| match &tab.kind {
                TabKind::QueryEditor(query) => Some(query),
                _ => None,
            })
        {
            return Some((
                query.connection_id,
                query.database.clone(),
                query.schema.clone(),
            ));
        }
        if let Some(scope) = self
            .controller
            .state()
            .active_tab()
            .and_then(tab_workspace_scope)
        {
            return Some((scope.connection_id, Some(scope.database), None));
        }
        let connection_id = self.first_connection_id()?;
        let database = self
            .controller
            .state()
            .connections
            .iter()
            .find(|connection| connection.config.id == connection_id)
            .and_then(|connection| connection_default_database(&connection.config));
        Some((connection_id, database, None))
    }

    fn start_sql_file_open(
        &mut self,
        source: SqlFileOpenSource,
        scope: (ConnectionId, Option<String>, Option<String>),
        from_picker: bool,
        cx: &mut Context<Self>,
    ) {
        if self.query_files.loading {
            return;
        }
        self.query_files.loading = true;
        cx.notify();
        self.query_files.task = Some(cx.spawn(async move |view, cx| {
            let paths = match source {
                SqlFileOpenSource::Paths(paths) => paths,
                SqlFileOpenSource::Picker(title) => pick_sql_file(title.as_ref())
                    .await
                    .into_iter()
                    .collect(),
            };
            let mut results = Vec::with_capacity(paths.len());
            for path in paths {
                results.push(
                    cx.background_spawn(async move {
                        fluxdb_app::read_sql_file(&path).map(|text| (path, text))
                    })
                    .await,
                );
            }
            let _ = view.update(cx, |this, cx| {
                this.query_files.loading = false;
                this.query_files.task = None;
                this.apply_opened_sql_files(results, scope, from_picker, cx);
                cx.notify();
            });
        }));
    }

    /// 在已固定作用域内应用读取结果：已打开的文件只激活页签，不覆盖未保存修改。
    fn apply_opened_sql_files(
        &mut self,
        results: Vec<fluxdb_core::Result<(PathBuf, String)>>,
        (connection_id, database, schema): (ConnectionId, Option<String>, Option<String>),
        from_picker: bool,
        cx: &mut Context<Self>,
    ) {
        let mut opened_any = false;
        for result in results {
            let (path, text) = match result {
                Ok(opened) => opened,
                Err(error) => {
                    self.show_message(error.message, AppMessageKind::Error, cx);
                    continue;
                }
            };
            opened_any = true;
            if let Some(existing) = self
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| {
                    matches!(
                        &tab.kind,
                        TabKind::QueryEditor(query)
                            if query.origin == Some(QueryOrigin::File { path: path.clone() })
                    )
                })
                .map(|tab| tab.id)
            {
                self.dispatch(AppCommand::ActivateTab(existing), cx);
                continue;
            }
            let event = self
                .controller
                .dispatch(AppCommand::OpenQueryEditorInDatabase {
                    connection_id,
                    database: database.clone(),
                    schema: schema.clone(),
                });
            self.apply_app_event(&event, cx);
            let AppEvent::TabOpened(id) = event else {
                continue;
            };
            let key = self.query_pane_key(id);
            self.dispatch(
                AppCommand::UpdateQueryText {
                    tab_id: id,
                    pane_id: key.pane_id,
                    text: text.clone(),
                },
                cx,
            );
            if let Some(editor) = self.query_editors.get(&key) {
                editor.update(cx, |editor, cx| editor.sync_text_silent(&text, cx));
            }
            self.query_save_targets
                .insert(id, QuerySaveTarget::Local(path.clone()));
            self.mark_query_saved(id, local_query_title(&path), QueryOrigin::File { path }, cx);
            self.show_message(
                tr("app.query.toast.opened_new_tab").as_ref(),
                AppMessageKind::Success,
                cx,
            );
        }
        if from_picker && opened_any && !self.sql_association_tip_shown {
            self.sql_association_tip_shown = true;
            self.show_message(
                tr("app.query.toast.sql_association_tip").as_ref(),
                AppMessageKind::Info,
                cx,
            );
        }
    }

    /// 接收主实例监听线程转发的打开请求（第二实例 / 冷启动参数）。
    fn listen_sql_open_requests(
        &mut self,
        mut requests: futures::channel::mpsc::UnboundedReceiver<Vec<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        self._sql_open_task = Some(cx.spawn(async move |view, cx| {
            while let Some(paths) = requests.next().await {
                let _ = view.update(cx, |this, cx| this.open_sql_file_paths(paths, cx));
            }
        }));
    }
}
