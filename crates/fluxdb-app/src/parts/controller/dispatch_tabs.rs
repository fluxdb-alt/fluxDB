impl AppController {
    fn open_data_editor(&mut self, object: ObjectPath, activate: bool) -> AppEvent {
        if let Some(existing_tab_id) = self.state.tabs.iter().find_map(|tab| {
            if let TabKind::DataEditor(editor) = &tab.kind
                && editor.object == object
            {
                return Some(tab.id);
            }
            None
        }) {
            if activate {
                self.state.active_tab = Some(existing_tab_id);
                return AppEvent::TabActivated(existing_tab_id);
            }
            return AppEvent::TabOpened(existing_tab_id);
        }

        let tab_id = self.next_tab_id();
        let title = object.name.clone();
        // 数据表默认每页行数来自「设置-数据」，与 SQL 查询结果的 page_size 无关。
        // 经 Pagination::new 收敛到 1..=MAX_LIMIT，避免脏配置把页大小置成 0。
        let pagination = Pagination::new(0, self.state.settings.data_table_page_size);

        let tab = TabState {
            id: tab_id,
            title,
            kind: TabKind::DataEditor(DataEditorState {
                object,
                local_file: None,
                local_file_stamp: None,
                page: None,
                original_page: None,
                pagination,
                load_generation: 0,
                changes: None,
                editing_cell: None,
                cell_detail_panel: CellDetailPanelState::default(),
                table_info: TableInfoState::default(),
                loading: true,
                submitting: false,
                error: None,
            }),
            dirty: false,
        };
        if activate {
            self.push_tab(tab);
        } else {
            self.state.tabs.push(tab);
        }
        AppEvent::TabOpened(tab_id)
    }
}

impl AppController {
    // 标签创建、激活与关闭操作独立成帧，避免无关命令长期占用公共分派器的小栈空间。
    fn dispatch_tab_command(&mut self, command: AppCommand) -> AppEvent {
        match command {
            AppCommand::OpenObjectList(parent) => {
                // 按父对象（连接 + 库 + schema）去重：双击同一个 Tables 分组只激活既有页签。
                if let Some(existing_tab_id) = self.state.tabs.iter().find_map(|tab| {
                    if let TabKind::ObjectList(list) = &tab.kind
                        && list.parent == parent
                    {
                        return Some(tab.id);
                    }
                    None
                }) {
                    self.state.active_tab = Some(existing_tab_id);
                    return AppEvent::TabActivated(existing_tab_id);
                }

                let title = parent
                    .as_ref()
                    .map(|path| {
                        let database = path.database.as_deref().unwrap_or(&path.name);
                        match path.schema.as_deref() {
                            Some(schema) => format!("{database}.{schema} · 表"),
                            None => format!("{database} · 表"),
                        }
                    })
                    .unwrap_or_else(|| "对象".to_string());
                let tab_id = self.next_tab_id();
                self.push_tab(TabState {
                    id: tab_id,
                    title,
                    kind: TabKind::ObjectList(ObjectListState {
                        parent,
                        objects: Vec::new(),
                        search: String::new(),
                        loading: true,
                        error: None,
                    }),
                    dirty: false,
                });
                AppEvent::TabOpened(tab_id)
            }
            AppCommand::OpenDataEditor(object) => self.open_data_editor(object, true),
            AppCommand::OpenDataEditorInactive(object) => self.open_data_editor(object, false),
            AppCommand::OpenLocalDataFile { connection_id, path } => {
                if let Some(existing_tab_id) = self.state.tabs.iter().find_map(|tab| {
                    if let TabKind::DataEditor(editor) = &tab.kind
                        && editor.local_file.as_deref() == Some(path.as_path())
                    {
                        return Some(tab.id);
                    }
                    None
                }) {
                    self.state.active_tab = Some(existing_tab_id);
                    return AppEvent::TabActivated(existing_tab_id);
                }

                let path_text = path.to_string_lossy().into_owned();
                let title = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| path_text.clone());
                let tab_id = self.next_tab_id();
                let pagination = Pagination::new(0, self.state.settings.data_table_page_size);
                self.push_tab(TabState {
                    id: tab_id,
                    title,
                    kind: TabKind::DataEditor(DataEditorState {
                        // 对象名用完整路径，避免不同目录同名文件共用会话/暂存归属。
                        object: ObjectPath {
                            connection_id,
                            database: Some("main".into()),
                            schema: None,
                            name: path_text,
                            kind: ObjectKind::Table,
                        },
                        local_file: Some(path),
                        local_file_stamp: None,
                        page: None,
                        original_page: None,
                        pagination,
                        load_generation: 0,
                        changes: None,
                        editing_cell: None,
                        cell_detail_panel: CellDetailPanelState::default(),
                        table_info: TableInfoState::default(),
                        loading: true,
                        submitting: false,
                        error: None,
                    }),
                    dirty: false,
                });
                AppEvent::TabOpened(tab_id)
            }
            AppCommand::OpenBackupList(database_path) => {
                // 按库去重：同一连接+库已有备份 tab 则激活既有 tab。
                let database = database_path
                    .database
                    .clone()
                    .unwrap_or_else(|| database_path.name.clone());
                let connection_id = database_path.connection_id;
                if let Some(existing_tab_id) = self.state.tabs.iter().find_map(|tab| {
                    if let TabKind::BackupList(list) = &tab.kind
                        && list.connection_id == connection_id
                        && list.database == database
                    {
                        return Some(tab.id);
                    }
                    None
                }) {
                    self.state.active_tab = Some(existing_tab_id);
                    return AppEvent::TabActivated(existing_tab_id);
                }

                let tab_id = self.next_tab_id();
                self.push_tab(TabState {
                    id: tab_id,
                    title: format!("备份-{database}"),
                    kind: TabKind::BackupList(BackupListState {
                        connection_id,
                        database,
                    }),
                    dirty: false,
                });
                AppEvent::TabOpened(tab_id)
            }
            AppCommand::OpenErDiagram(path) => {
                // 表级 path → 当前表关联 ER（以该表为中心 1 跳）；库/其它 → 整库 ER。
                let database = path.database.clone().unwrap_or_else(|| path.name.clone());
                let schema = path.schema.clone();
                // 中心表用结构化身份（schema + 裸名）：PG 跨 schema 与含点标识符都安全；
                // 展示名由身份统一生成，匹配关系边不靠字符串拆解。
                let center_table =
                    (path.kind == ObjectKind::Table).then(|| fluxdb_core::ErTableRef {
                        database: database.clone(),
                        schema: schema.clone(),
                        name: path.name.clone(),
                    });
                let connection_id = path.connection_id;
                // 按「连接+库+schema+中心表」去重：整库与当前表关联视图各自唯一。
                if let Some(existing_tab_id) = self.state.tabs.iter().find_map(|tab| {
                    if let TabKind::ErDiagram(er) = &tab.kind
                        && er.connection_id == connection_id
                        && er.database == database
                        && er.schema == schema
                        && er.center_table == center_table
                    {
                        return Some(tab.id);
                    }
                    None
                }) {
                    self.state.active_tab = Some(existing_tab_id);
                    return AppEvent::TabActivated(existing_tab_id);
                }

                let tab_id = self.next_tab_id();
                let title = match &center_table {
                    Some(table) => format!("{} · 关联 ER", table.display()),
                    None => format!("{database} · ER"),
                };
                self.push_tab(TabState {
                    id: tab_id,
                    title,
                    kind: TabKind::ErDiagram(ErDiagramState {
                        connection_id,
                        database,
                        schema,
                        center_table,
                    }),
                    dirty: false,
                });
                AppEvent::TabOpened(tab_id)
            }
            AppCommand::OpenQueryEditor(connection_id) => {
                self.open_query_editor(connection_id, None, None)
            }
            AppCommand::OpenUserAdmin(connection_id) => self.open_user_admin(connection_id),
            AppCommand::OpenServerPanel(connection_id) => self.open_server_panel(connection_id),
            AppCommand::OpenRedisServerPanel(connection_id) => {
                self.open_redis_server_panel(connection_id)
            }
            AppCommand::OpenMongoServerPanel(connection_id) => {
                self.open_mongo_server_panel(connection_id)
            }
            AppCommand::OpenSettings => self.open_settings(),
            AppCommand::OpenAiChatTab => self.open_ai_chat_tab(),
            AppCommand::OpenHttpRequest => self.open_http_request(),
            AppCommand::OpenWebSocket => self.open_websocket(),
            AppCommand::UpdateWebSocketDraft {
                tab_id,
                url,
                headers,
            } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::WebSocket(state) = &mut tab.kind
                {
                    state.url = url;
                    state.headers = headers;
                    tab.dirty = true;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "WebSocket 标签页不存在"))
                }
            }
            AppCommand::SetWebSocketName { tab_id, name } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::WebSocket(state) = &mut tab.kind
                {
                    state.name = name;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "WebSocket 标签页不存在"))
                }
            }
            AppCommand::SetWebSocketStatus {
                tab_id,
                status,
                error,
            } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::WebSocket(state) = &mut tab.kind
                {
                    state.status = status;
                    state.error = error;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "WebSocket 标签页不存在"))
                }
            }
            AppCommand::AppendWebSocketMessage { tab_id, message } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::WebSocket(state) = &mut tab.kind
                {
                    state.messages.push(message);
                    if state.messages.len() > WebSocketState::MAX_MESSAGES {
                        let excess = state.messages.len() - WebSocketState::MAX_MESSAGES;
                        state.messages.drain(..excess);
                    }
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "WebSocket 标签页不存在"))
                }
            }
            AppCommand::ClearWebSocketMessages { tab_id } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::WebSocket(state) = &mut tab.kind
                {
                    state.messages.clear();
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "WebSocket 标签页不存在"))
                }
            }
            AppCommand::RestoreWorkspace { snapshot } => self.restore_workspace(snapshot),
            AppCommand::UpdateHttpRequest {
                tab_id,
                method,
                url,
                headers,
                body,
            } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::HttpRequest(request) = &mut tab.kind
                {
                    request.method = method;
                    request.url = url;
                    request.headers = headers;
                    request.body = body;
                    // 草稿变更即视为未保存：关闭前保留确认，避免误关丢失请求内容。
                    tab.dirty = true;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "HTTP 请求标签页不存在"))
                }
            }
            AppCommand::SetHttpRequestName { tab_id, name } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::HttpRequest(request) = &mut tab.kind
                {
                    request.name = name.filter(|name| !name.trim().is_empty());
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "HTTP 请求标签页不存在"))
                }
            }
            AppCommand::SetHttpRequestHost {
                tab_id,
                host_override,
            } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::HttpRequest(request) = &mut tab.kind
                {
                    request.host_override = host_override.filter(|host| !host.trim().is_empty());
                    tab.dirty = true;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "HTTP 请求标签页不存在"))
                }
            }
            AppCommand::SetHttpTransportSettings { tab_id, transport } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::HttpRequest(request) = &mut tab.kind
                {
                    request.transport = transport;
                    tab.dirty = true;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "HTTP 请求标签页不存在"))
                }
            }
            AppCommand::BeginHttpRequest { tab_id } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::HttpRequest(request) = &mut tab.kind
                {
                    request.sending = true;
                    // 新请求开始即丢弃上一次响应；否则本次失败会误把旧响应当成
                    // “已收到响应头后中断”，在失败面板里展示过期内容。
                    request.response = None;
                    request.error = None;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "HTTP 请求标签页不存在"))
                }
            }
            AppCommand::SendHttpRequest {
                tab_id,
                method,
                url,
                headers,
                body,
                user_agent,
                disabled_auto_headers,
                auth,
                transport,
            } => {
                // 这里在后台线程执行（桌面端统一走 spawn_controller_command），
                // 不修改控制器状态；结果随事件返回，再由 Finish 命令落回 UI 标签页。
                let result = execute_http_request(
                    method,
                    &url,
                    &headers,
                    &body,
                    &user_agent,
                    &disabled_auto_headers,
                    auth.as_ref(),
                    transport,
                );
                AppEvent::HttpRequestFinished { tab_id, result }
            }
            AppCommand::UpdateHttpResponseStream { tab_id, response } => {
                // 流式响应只更新正文快照；发送状态与历史记录在 Finished 时统一收尾。
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::HttpRequest(request) = &mut tab.kind
                {
                    request.response = Some(response);
                    request.error = None;
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "HTTP 请求标签页不存在"))
                }
            }
            AppCommand::FinishHttpRequest { tab_id, outcome } => {
                if let Some(tab) = self.find_tab_mut(tab_id)
                    && let TabKind::HttpRequest(request) = &mut tab.kind
                {
                    request.sending = false;
                    match outcome {
                        Ok(response) => {
                            request.response = Some(response);
                            request.error = None;
                        }
                        Err(error) => {
                            request.error = Some(error);
                        }
                    }
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "HTTP 请求标签页不存在"))
                }
            }
            AppCommand::OpenQueryEditorInDatabase {
                connection_id,
                database,
                schema,
            } => self.open_query_editor(connection_id, database, schema),
            AppCommand::OpenRedisWorkbench {
                connection_id,
                database,
            } => self.open_redis_workbench(connection_id, database),
            AppCommand::OpenRedisCli {
                connection_id,
                database,
            } => self.open_redis_cli(connection_id, database),
            AppCommand::OpenRedisPubSub {
                connection_id,
                database,
            } => self.open_redis_pubsub(connection_id, database),
            AppCommand::CloseTab(tab_id) => {
                if self
                    .state
                    .tabs
                    .iter()
                    .any(|tab| tab.id == tab_id && tab.dirty)
                {
                    self.state.pending_dirty_tab_close = Some(tab_id);
                    return AppEvent::TabCloseRequested(tab_id);
                }

                let closed_group = self
                    .state
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .map(|tab| tab_home_group(&tab.kind));
                self.release_tab_query_sessions(&[tab_id]);
                self.state.tabs.retain(|tab| tab.id != tab_id);
                if self.state.pending_dirty_tab_close == Some(tab_id) {
                    self.state.pending_dirty_tab_close = None;
                }
                if self.state.active_tab == Some(tab_id) {
                    self.state.active_tab =
                        next_active_after_close(&self.state.tabs, closed_group);
                }
                AppEvent::TabClosed(tab_id)
            }
            AppCommand::CloseTabs(tab_ids) => {
                let tab_ids = tab_ids.into_iter().collect::<BTreeSet<_>>();
                let closed = self
                    .state
                    .tabs
                    .iter()
                    .find(|tab| tab_ids.contains(&tab.id))
                    .map(|tab| tab.id);
                let active_group = self
                    .state
                    .active_tab
                    .and_then(|tab_id| self.state.tabs.iter().find(|tab| tab.id == tab_id))
                    .map(|tab| tab_home_group(&tab.kind));
                let closed_ids = tab_ids.iter().copied().collect::<Vec<_>>();
                self.release_tab_query_sessions(&closed_ids);
                self.state.tabs.retain(|tab| !tab_ids.contains(&tab.id));
                if self
                    .state
                    .active_tab
                    .is_some_and(|tab_id| !self.state.tabs.iter().any(|tab| tab.id == tab_id))
                {
                    self.state.active_tab =
                        next_active_after_close(&self.state.tabs, active_group);
                }
                if self
                    .state
                    .pending_dirty_tab_close
                    .is_some_and(|tab_id| !self.state.tabs.iter().any(|tab| tab.id == tab_id))
                {
                    self.state.pending_dirty_tab_close = None;
                }
                closed
                    .map(AppEvent::TabClosed)
                    .unwrap_or(AppEvent::TabActivated(TabId(0)))
            }
            AppCommand::ConfirmCloseDirtyTab(tab_id) => {
                if self.state.pending_dirty_tab_close != Some(tab_id) {
                    return self.fail(Error::new(ErrorKind::Internal, "没有待关闭的标签页"));
                }

                let closed_group = self
                    .state
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .map(|tab| tab_home_group(&tab.kind));
                self.release_tab_query_sessions(&[tab_id]);
                self.state.tabs.retain(|tab| tab.id != tab_id);
                self.state.pending_dirty_tab_close = None;
                if self.state.active_tab == Some(tab_id) {
                    self.state.active_tab =
                        next_active_after_close(&self.state.tabs, closed_group);
                }
                AppEvent::TabClosed(tab_id)
            }
            AppCommand::CancelCloseDirtyTab(tab_id) => {
                if self.state.pending_dirty_tab_close == Some(tab_id) {
                    self.state.pending_dirty_tab_close = None;
                }
                AppEvent::TabCloseCancelled(tab_id)
            }
            AppCommand::ActivateTab(tab_id) => {
                if self.state.tabs.iter().any(|tab| tab.id == tab_id) {
                    self.state.active_tab = Some(tab_id);
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "标签页不存在"))
                }
            }
            // 回首页：仅取消激活当前标签（active_tab 置空），已打开的标签保留在标签栏不关闭。
            // 事件用 TabActivated(TabId(0)) 空态约定（与 CloseTabs 一致），供桌面清理局部状态。
            AppCommand::DeactivateTab => {
                self.state.active_tab = None;
                AppEvent::TabActivated(TabId(0))
            }
            AppCommand::PinTab(tab_id) => {
                if let Some(index) = self.state.tabs.iter().position(|tab| tab.id == tab_id) {
                    let tab = self.state.tabs.remove(index);
                    self.state.tabs.insert(0, tab);
                    self.state.active_tab = Some(tab_id);
                    AppEvent::TabActivated(tab_id)
                } else {
                    self.fail(Error::new(ErrorKind::Internal, "标签页不存在"))
                }
            }
            AppCommand::SetTabDirty { tab_id, dirty } => {
                if let Some(tab) = self.state.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                    tab.dirty = dirty;
                }
                AppEvent::SettingsSaved
            }
            // 私有入口仅由 dispatch 的对应变体分组调用。
            _ => unreachable!("仅标签创建、激活与关闭操作命令进入此分发器"),
        }
    }
}

/// 关闭标签后的落点分组：数据库类工作区、API、设置、AI。
///
/// 只用于「关掉最后一个标签后去哪」：同类还有标签就留在同类，
/// 同类已空则回首页（`active_tab = None`），不跨工作区抢焦点。
#[derive(Clone, Copy, Eq, PartialEq)]
enum TabHomeGroup {
    Database,
    Http,
    Settings,
    AiChat,
    Knowledge,
}

fn tab_home_group(kind: &TabKind) -> TabHomeGroup {
    match kind {
        TabKind::HttpRequest(_) => TabHomeGroup::Http,
        TabKind::Settings(_) => TabHomeGroup::Settings,
        TabKind::AiChat { .. } => TabHomeGroup::AiChat,
        TabKind::Knowledge(_) => TabHomeGroup::Knowledge,
        _ => TabHomeGroup::Database,
    }
}

fn next_active_after_close(
    tabs: &[TabState],
    closed_group: Option<TabHomeGroup>,
) -> Option<TabId> {
    let group = closed_group?;
    tabs.iter()
        .rev()
        .find(|tab| tab_home_group(&tab.kind) == group)
        .map(|tab| tab.id)
}
