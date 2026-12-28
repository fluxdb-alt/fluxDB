// WebSocket 工作台：连接草稿、状态与消息流。
//
// 连接在后台线程运行，UI 只经命令通道发送文本、经事件通道接收状态与消息；
// 消息正文仅存在内存，不写日志或存储。本文件经 include! 汇入 crate-root，
// 顶层不导入短名（与其它 include! 文件重名）。

/// 在途连接：命令通道、取消标记与事件泵任务。
struct WebSocketUiSession {
    commands: tokio::sync::mpsc::UnboundedSender<fluxdb_app::WebSocketCommand>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    pump: Option<Task<()>>,
}

fn websocket_convert_scheme(url: &str) -> String {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("ws://") || lower.starts_with("wss://") {
        return url.to_string();
    }
    if lower.starts_with("https://") {
        return format!("wss://{}", &url["https://".len()..]);
    }
    if lower.starts_with("http://") {
        return format!("ws://{}", &url["http://".len()..]);
    }
    url.to_string()
}

/// 解析 `{{变量}}` 后把地址转成 ws/wss；相对路径按当前环境 base URL 拼接。
fn websocket_resolve_url(raw: &str, base: &str, vars: &BTreeMap<String, String>) -> Option<String> {
    let resolved = resolve_http_env_template_lossy(raw, vars);
    let resolved = resolved.trim();
    if resolved.is_empty() {
        return None;
    }
    let absolute = if resolved.contains("://") {
        resolved.to_string()
    } else {
        let base = resolve_http_env_template_lossy(base, vars);
        let base = base.trim();
        if base.is_empty() {
            return None;
        }
        http_join_host_path(base, resolved)
    };
    let url = websocket_convert_scheme(&absolute);
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("ws://") || lower.starts_with("wss://")).then_some(url)
}

fn websocket_status_label(status: fluxdb_app::WebSocketStatus) -> SharedString {
    match status {
        fluxdb_app::WebSocketStatus::Disconnected => tr("app.http.ws_disconnected"),
        fluxdb_app::WebSocketStatus::Connecting => tr("app.http.ws_connecting"),
        fluxdb_app::WebSocketStatus::Connected => tr("app.http.ws_connected"),
        fluxdb_app::WebSocketStatus::Closed => tr("app.http.ws_closed"),
    }
}

fn websocket_status_color(status: fluxdb_app::WebSocketStatus, colors: UiColors) -> gpui::Rgba {
    match status {
        fluxdb_app::WebSocketStatus::Connected => colors.success,
        fluxdb_app::WebSocketStatus::Connecting => colors.warning,
        fluxdb_app::WebSocketStatus::Disconnected | fluxdb_app::WebSocketStatus::Closed => {
            colors.muted
        }
    }
}

/// 后台错误只带底层细节，展示文案在这里按语言映射。
fn websocket_error_message(error: fluxdb_app::WebSocketError) -> fluxdb_core::UserFacingError {
    use fluxdb_app::WebSocketError as E;
    let (title, detail) = match error {
        E::InvalidScheme | E::InvalidUrl => (tr("app.http.ws_invalid_url"), None),
        E::InvalidHeaderName | E::InvalidHeaderValue => (tr("app.http.ws_invalid_header"), None),
        E::RuntimeStart(detail) | E::ConnectFailed(detail) => {
            (tr("app.http.ws_connect_failed"), Some(detail))
        }
        E::ConnectTimeout => (tr("app.http.ws_connect_timeout"), None),
        E::InvalidProxy => (tr("app.http.ws_invalid_proxy"), None),
        E::ProxyUnsupported => (tr("app.http.ws_proxy_unsupported"), None),
        E::ProxyConnectFailed(detail) => {
            (tr("app.http.ws_proxy_connect_failed"), Some(detail))
        }
        E::TlsConfig(detail) => (tr("app.http.ws_tls_config"), Some(detail)),
        E::SendFailed(detail) => (tr("app.http.ws_send_failed"), Some(detail)),
        E::ConnectionLost(detail) => (tr("app.http.ws_connection_lost"), Some(detail)),
    };
    fluxdb_core::UserFacingError {
        title: title.to_string(),
        message: String::new(),
        detail,
        retryable: false,
    }
}

fn websocket_message_time(at_ms: u64) -> String {
    Local
        .timestamp_millis_opt(at_ms as i64)
        .single()
        .map(|time| time.format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

fn websocket_message_row(
    index: usize,
    message: &fluxdb_app::WebSocketMessage,
    colors: UiColors,
) -> impl IntoElement {
    let sent = matches!(message.direction, fluxdb_app::WebSocketDirection::Sent);
    let direction = if sent {
        tr("app.http.ws_sent")
    } else {
        tr("app.http.ws_received")
    };
    let mut header = div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(11.))
        .text_color(if sent { colors.info } else { colors.muted })
        .child(direction);
    if message.binary {
        header = header.child(
            div()
                .px_1()
                .rounded(colors.radius)
                .bg(colors.panel_alt)
                .text_color(colors.muted)
                .child(tr("app.http.ws_binary")),
        );
    }
    header = header.child(
        div()
            .text_color(colors.muted)
            .child(websocket_message_time(message.at_ms)),
    );
    div()
        .id(("websocket-message", index))
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded(colors.radius)
        .border_1()
        .border_color(colors.border_soft)
        .bg(if sent { colors.panel_alt } else { colors.input_bg })
        .child(header)
        .child(
            div()
                .min_w(px(0.))
                .text_size(ui_text_size(12.))
                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                .text_color(colors.text)
                .child(message.text.clone()),
        )
}

impl NavicatMain {
    fn websocket_inputs(
        &mut self,
        tab_id: TabId,
        state: &fluxdb_app::WebSocketState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (
        Entity<InputState>,
        Entity<TextareaState>,
        Entity<InputState>,
    ) {
        let url = self
            .websocket_url_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(tr("app.http.ws_url_placeholder"))
                        .default_value(state.url.clone())
                })
            })
            .clone();
        let headers = self
            .websocket_headers_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(3)
                        .placeholder(tr("app.http.ws_headers_placeholder"))
                        .default_value(state.headers.clone())
                })
            })
            .clone();
        let message = self
            .websocket_message_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx).placeholder(tr("app.http.ws_message_placeholder"))
                })
            })
            .clone();
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.websocket_url_subscriptions.entry(tab_id)
        {
            let headers = headers.clone();
            let subscription = cx.subscribe_in(
                &url,
                window,
                move |this: &mut NavicatMain, input, event: &InputEvent, _window, cx| {
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let event = this.dispatch(
                        AppCommand::UpdateWebSocketDraft {
                            tab_id,
                            url: input.read(cx).value().to_string(),
                            headers: headers.read(cx).value().to_string(),
                        },
                        cx,
                    );
                    this.apply_app_event(&event, cx);
                    cx.notify();
                },
            );
            entry.insert(subscription);
        }
        // 请求头此前不参与草稿同步；补上变更订阅以便保存前标记脏状态。
        if let std::collections::btree_map::Entry::Vacant(entry) =
            self.websocket_headers_subscriptions.entry(tab_id)
        {
            let url = url.clone();
            let subscription = cx.subscribe_in(
                &headers,
                window,
                move |this: &mut NavicatMain, input, event: &InputEvent, _window, cx| {
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let event = this.dispatch(
                        AppCommand::UpdateWebSocketDraft {
                            tab_id,
                            url: url.read(cx).value().to_string(),
                            headers: input.read(cx).value().to_string(),
                        },
                        cx,
                    );
                    this.apply_app_event(&event, cx);
                    cx.notify();
                },
            );
            entry.insert(subscription);
        }
        (url, headers, message)
    }

    /// 建立连接：先解析草稿与环境变量，再启动后台线程与事件泵。
    fn websocket_connect(
        &mut self,
        tab_id: TabId,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        cx: &mut Context<Self>,
    ) {
        let status = self.websocket_current_status(tab_id);
        if matches!(
            status,
            fluxdb_app::WebSocketStatus::Connecting | fluxdb_app::WebSocketStatus::Connected
        ) && self.websocket_sessions.contains_key(&tab_id)
        {
            return;
        }
        // 上次连接已终止但事件泵句柄仍在：先清理，避免阻止重连。
        if self.websocket_sessions.contains_key(&tab_id) {
            self.websocket_disconnect(tab_id, cx);
        }
        let raw_url = url.read(cx).value().to_string();
        let raw_headers = headers.read(cx).value().to_string();
        let event = self.dispatch(
            AppCommand::UpdateWebSocketDraft {
                tab_id,
                url: raw_url.clone(),
                headers: raw_headers.clone(),
            },
            cx,
        );
        self.apply_app_event(&event, cx);

        let env_vars = match self.http_active_environment.clone() {
            Some(id) => self.http_env_values_for_send(&id),
            None => BTreeMap::new(),
        };
        let vars = self.http_variable_values_for_send(tab_id, env_vars, &BTreeMap::new());
        let base = self.http_env_base_url(self.http_active_environment.as_deref());
        let Some(url) = websocket_resolve_url(&raw_url, &base, &vars) else {
            let event = self.dispatch(
                AppCommand::SetWebSocketStatus {
                    tab_id,
                    status: fluxdb_app::WebSocketStatus::Disconnected,
                    error: Some(fluxdb_core::UserFacingError {
                        title: tr("app.http.ws_invalid_url").to_string(),
                        message: String::new(),
                        detail: None,
                        retryable: false,
                    }),
                },
                cx,
            );
            self.apply_app_event(&event, cx);
            cx.notify();
            return;
        };
        let headers: Vec<(String, String)> = parse_http_header_lines(&raw_headers)
            .into_iter()
            .map(|(name, value)| {
                (
                    resolve_http_env_template_lossy(&name, &vars),
                    resolve_http_env_template_lossy(&value, &vars),
                )
            })
            .collect();

        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_cancel = cancel.clone();
        // WebSocket 没有单请求传输设置，直接沿用全局网络配置。
        let transport = self.controller.state().settings.http_network.clone();
        let spawned = std::thread::Builder::new()
            .name("websocket-client".into())
            .spawn(move || {
                fluxdb_app::run_websocket_client(
                    &url,
                    &headers,
                    &transport,
                    event_tx,
                    command_rx,
                    thread_cancel,
                );
            });
        if let Err(error) = spawned {
            let event = self.dispatch(
                AppCommand::SetWebSocketStatus {
                    tab_id,
                    status: fluxdb_app::WebSocketStatus::Disconnected,
                    error: Some(websocket_error_message(
                        fluxdb_app::WebSocketError::RuntimeStart(error.to_string()),
                    )),
                },
                cx,
            );
            self.apply_app_event(&event, cx);
            cx.notify();
            return;
        }
        let event = self.dispatch(
            AppCommand::SetWebSocketStatus {
                tab_id,
                status: fluxdb_app::WebSocketStatus::Connecting,
                error: None,
            },
            cx,
        );
        self.apply_app_event(&event, cx);

        let pump = cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(80))
                    .await;
                let mut events = Vec::new();
                while let Ok(event) = event_rx.try_recv() {
                    events.push(event);
                }
                if events.is_empty() {
                    continue;
                }
                let mut terminal = false;
                cx.update(|cx| {
                    let Some(view) = view.upgrade() else {
                        return;
                    };
                    view.update(cx, |this, cx| {
                        let current = this.websocket_current_status(tab_id);
                        for event in events {
                            match event {
                                fluxdb_app::WebSocketEvent::Connected => {
                                    let event = this.dispatch(
                                        AppCommand::SetWebSocketStatus {
                                            tab_id,
                                            status: fluxdb_app::WebSocketStatus::Connected,
                                            error: None,
                                        },
                                        cx,
                                    );
                                    this.apply_app_event(&event, cx);
                                }
                                fluxdb_app::WebSocketEvent::Text(text) => {
                                    this.websocket_push_message(tab_id, false, text, cx);
                                }
                                fluxdb_app::WebSocketEvent::Binary(text) => {
                                    this.websocket_push_message(tab_id, true, text, cx);
                                }
                                fluxdb_app::WebSocketEvent::Closed(_) => {
                                    // 用户主动断开时状态已是 Disconnected，迟到事件不再覆盖。
                                    if current != fluxdb_app::WebSocketStatus::Disconnected {
                                        let event = this.dispatch(
                                            AppCommand::SetWebSocketStatus {
                                                tab_id,
                                                status: fluxdb_app::WebSocketStatus::Closed,
                                                error: None,
                                            },
                                            cx,
                                        );
                                        this.apply_app_event(&event, cx);
                                    }
                                    terminal = true;
                                }
                                fluxdb_app::WebSocketEvent::Error(error) => {
                                    if current != fluxdb_app::WebSocketStatus::Disconnected {
                                        let event = this.dispatch(
                                            AppCommand::SetWebSocketStatus {
                                                tab_id,
                                                status: fluxdb_app::WebSocketStatus::Closed,
                                                error: Some(websocket_error_message(error)),
                                            },
                                            cx,
                                        );
                                        this.apply_app_event(&event, cx);
                                    }
                                    terminal = true;
                                }
                            }
                        }
                        cx.notify();
                    });
                });
                if terminal {
                    break;
                }
            }
        });
        self.websocket_sessions.insert(
            tab_id,
            WebSocketUiSession {
                commands: command_tx,
                cancel,
                pump: Some(pump),
            },
        );
        cx.notify();
    }

    /// 保存当前 WebSocket 连接；已保存过的标签覆盖原记录，否则新建到集合最外层。
    fn websocket_save_request(
        &mut self,
        tab_id: TabId,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        cx: &mut Context<Self>,
    ) {
        let url_text = url.read(cx).value().trim().to_string();
        let headers_text = headers.read(cx).value().to_string();
        let existing_id = self.websocket_tab_saved_id.get(&tab_id).cloned();
        let existing = existing_id.as_ref().and_then(|id| {
            self.http_saved_requests
                .iter()
                .find(|item| &item.id == id)
                .cloned()
        });
        let id = existing_id.unwrap_or_else(|| http_new_id("http-saved"));
        // 首次保存沿用创建时选定的文件夹；覆盖保存保留原文件夹与顺序。
        let folder_id = existing
            .as_ref()
            .and_then(|item| item.folder_id.clone())
            .or_else(|| self.http_pending_folders.get(&tab_id).cloned().flatten());
        let sort_order = existing
            .as_ref()
            .map(|item| item.sort_order)
            .unwrap_or_else(|| self.http_next_sibling_order(folder_id.as_deref()));
        let name = existing
            .as_ref()
            .map(|item| item.name.clone())
            .unwrap_or_else(|| {
                if url_text.is_empty() {
                    tr("app.http.untitled_request").to_string()
                } else {
                    url_text.chars().take(80).collect()
                }
            });
        let saved = fluxdb_core::SavedHttpRequest {
            id: id.clone(),
            name: name.clone(),
            kind: "websocket".into(),
            method: "WS".into(),
            url: url_text,
            host_override: None,
            headers: headers_text,
            body: String::new(),
            body_kind: "none".into(),
            body_language: String::new(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: self.http_active_environment.clone(),
            collection: String::new(),
            folder_id: folder_id.clone(),
            sort_order,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: String::new(),
            post_response_source: String::new(),
            auth_kind: String::new(),
            auth_fields: BTreeMap::new(),
            transport: Default::default(),
        };
        if let Err(error) = self.storage.save_http_saved_request(&saved) {
            self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
            tracing::warn!(error = %error, "保存 WebSocket 请求失败");
            return;
        }
        if let Some(position) = self
            .http_saved_requests
            .iter()
            .position(|item| item.id == id)
        {
            self.http_saved_requests[position] = saved;
        } else {
            self.http_saved_requests.push(saved);
        }
        self.websocket_tab_saved_id.insert(tab_id, id);
        let event = self.dispatch(
            AppCommand::SetWebSocketName {
                tab_id,
                name: Some(name),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        self.http_pending_folders.remove(&tab_id);
        self.http_collections_open = true;
        if let Some(folder) = folder_id {
            self.http_folder_collapsed.remove(&folder);
            let name = http_folder_by_id(&self.http_folders, &folder)
                .map(|folder| folder.name.clone())
                .unwrap_or_default();
            self.http_focus_folder = Some(folder);
            self.show_message(
                format!("{} {}", tr("app.http.saved_to"), name),
                AppMessageKind::Info,
                cx,
            );
        } else {
            self.http_focus_folder = None;
            self.show_message(tr("app.http.saved_root"), AppMessageKind::Info, cx);
        }
        self.http_clear_dirty(tab_id, cx);
        cx.notify();
    }

    /// 打开已保存的 WebSocket 记录：已有标签则激活，否则新建并回填地址与请求头。
    fn open_websocket_saved_request(
        &mut self,
        saved: &fluxdb_core::SavedHttpRequest,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab_id) = self
            .websocket_tab_saved_id
            .iter()
            .find(|(_, id)| id.as_str() == saved.id)
            .map(|(tab_id, _)| *tab_id)
        {
            self.dispatch(AppCommand::ActivateTab(tab_id), cx);
            self.http_focus_folder = saved.folder_id.clone();
            self.show_connection_browser = true;
            cx.notify();
            return;
        }
        let event = self.dispatch(AppCommand::OpenWebSocket, cx);
        self.apply_app_event(&event, cx);
        let AppEvent::TabOpened(tab_id) = event else {
            return;
        };
        let event = self.dispatch(
            AppCommand::UpdateWebSocketDraft {
                tab_id,
                url: saved.url.clone(),
                headers: saved.headers.clone(),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        let event = self.dispatch(
            AppCommand::SetWebSocketName {
                tab_id,
                name: Some(saved.name.clone()),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        self.websocket_tab_saved_id.insert(tab_id, saved.id.clone());
        self.http_focus_folder = saved.folder_id.clone();
        // 环境是全局选择：打开已保存 WebSocket 不改当前环境。
        self.http_clear_dirty(tab_id, cx);
        self.show_connection_browser = true;
        cx.notify();
    }

    fn websocket_current_status(&self, tab_id: TabId) -> fluxdb_app::WebSocketStatus {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::WebSocket(state) => Some(state.status),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn websocket_push_message(
        &mut self,
        tab_id: TabId,
        binary: bool,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let event = self.dispatch(
            AppCommand::AppendWebSocketMessage {
                tab_id,
                message: fluxdb_app::WebSocketMessage {
                    direction: fluxdb_app::WebSocketDirection::Received,
                    binary,
                    text,
                    at_ms: http_now_ms(),
                },
            },
            cx,
        );
        self.apply_app_event(&event, cx);
    }

    fn websocket_disconnect(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if let Some(session) = self.websocket_sessions.remove(&tab_id) {
            let _ = session.commands.send(fluxdb_app::WebSocketCommand::Close);
            session
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            // 事件泵随任务句柄释放；连接线程收到 Close 后自行退出。
            drop(session.pump);
        }
        let event = self.dispatch(
            AppCommand::SetWebSocketStatus {
                tab_id,
                status: fluxdb_app::WebSocketStatus::Disconnected,
                error: None,
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        cx.notify();
    }

    fn websocket_send_text(
        &mut self,
        tab_id: TabId,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = input.read(cx).value().to_string();
        if text.is_empty() {
            return;
        }
        let Some(session) = self.websocket_sessions.get(&tab_id) else {
            return;
        };
        if session
            .commands
            .send(fluxdb_app::WebSocketCommand::Text(text.clone()))
            .is_err()
        {
            return;
        }
        let event = self.dispatch(
            AppCommand::AppendWebSocketMessage {
                tab_id,
                message: fluxdb_app::WebSocketMessage {
                    direction: fluxdb_app::WebSocketDirection::Sent,
                    binary: false,
                    text,
                    at_ms: http_now_ms(),
                },
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        cx.notify();
    }
}

/// WebSocket 标签页内容：地址栏、状态、请求头、消息流与发送框。
fn websocket_request_content(
    tab_id: TabId,
    state: &fluxdb_app::WebSocketState,
    this: &mut NavicatMain,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let (url_input, headers_input, message_input) =
        this.websocket_inputs(tab_id, state, window, cx);
    let busy = matches!(
        state.status,
        fluxdb_app::WebSocketStatus::Connecting | fluxdb_app::WebSocketStatus::Connected
    );
    let connect_label = if busy {
        tr("app.http.ws_disconnect")
    } else {
        tr("app.http.ws_connect")
    };
    let has_messages = !state.messages.is_empty();
    let clear_key = agent_surface::register_surface_button_checked(
        "websocket-clear",
        tr("app.http.ws_clear"),
        has_messages && state.status != fluxdb_app::WebSocketStatus::Connecting,
        move |this, _window, cx| {
            agent_surface::reject_agent_change()?;
            if has_messages {
                let event = this.dispatch(AppCommand::ClearWebSocketMessages { tab_id }, cx);
                this.apply_app_event(&event, cx);
                cx.notify();
            }
            Ok(())
        },
        cx,
    );
    let disconnect_key = agent_surface::register_surface_button_checked(
        "websocket-disconnect",
        tr("app.http.ws_disconnect"),
        busy,
        move |this, _window, cx| {
            agent_surface::reject_agent_change()?;
            let status = this.websocket_current_status(tab_id);
            if matches!(
                status,
                fluxdb_app::WebSocketStatus::Connecting | fluxdb_app::WebSocketStatus::Connected
            ) || this.websocket_sessions.contains_key(&tab_id)
            {
                this.websocket_disconnect(tab_id, cx);
            }
            Ok(())
        },
        cx,
    );
    let connect_url = url_input.clone();
    let connect_headers = headers_input.clone();
    let connect_disconnect_key = disconnect_key.clone();
    let save_url = url_input.clone();
    let save_headers = headers_input.clone();
    let send_input = message_input.clone();
    // WebSocket 地址、请求头与消息可能携带鉴权信息，统一以 secret 区域标记。
    let (url_field, headers_field, message_field) =
        agent_surface::surface_region(cx, agent_surface::SemanticMarks::secret(), |cx| {
            let url_headers = headers_input.clone();
            let url_field = agent_surface::surface_input(
                "websocket-url-input",
                tr("app.http.ws_url"),
                url_input.clone(),
                true,
                4000,
                move |this, text, _window, cx| {
                    let headers = url_headers.read(cx).value().to_string();
                    let event = this.dispatch(
                        AppCommand::UpdateWebSocketDraft {
                            tab_id,
                            url: text.to_string(),
                            headers,
                        },
                        cx,
                    );
                    this.apply_app_event(&event, cx);
                    cx.notify();
                },
                cx,
            );
            let headers_url = url_input.clone();
            let headers_field = agent_surface::surface_textarea(
                "websocket-headers-input",
                tr("app.http.ws_headers"),
                headers_input.clone(),
                true,
                16000,
                move |this, text, _window, cx| {
                    let url = headers_url.read(cx).value().to_string();
                    let event = this.dispatch(
                        AppCommand::UpdateWebSocketDraft {
                            tab_id,
                            url,
                            headers: text.to_string(),
                        },
                        cx,
                    );
                    this.apply_app_event(&event, cx);
                    cx.notify();
                },
                cx,
            );
            let message_field = agent_surface::surface_input(
                "websocket-message-input",
                tr("app.http.ws_message_placeholder"),
                message_input.clone(),
                true,
                4000,
                |_, _, _, _| {},
                cx,
            );
            (url_field, headers_field, message_field)
        });

    let request_bar = div()
        .flex_none()
        .h(px(50.))
        .px_3()
        .flex()
        .items_center()
        .gap_2p5()
        .child(
            div()
                .h(px(30.))
                .px_2()
                .flex()
                .items_center()
                .rounded(colors.radius)
                .bg(colors.panel_alt)
                .text_size(ui_text_size(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.info)
                .child("WS"),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h(px(30.))
                .flex()
                .items_center()
                .px_1()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .child(url_field.h(px(28.)).border_0().bg(gpui::transparent_black())),
        )
        .child(
            Button::new(("websocket-save", tab_id.0))
                .debug_selector(move || format!("websocket-save:{}", tab_id.0))
                .label(tr("app.http.save"))
                .small()
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.websocket_save_request(tab_id, &save_url, &save_headers, cx);
                })),
        )
        .child(
            Button::new(("websocket-connect", tab_id.0))
                .debug_selector(move || format!("websocket-connect:{}", tab_id.0))
                .label(connect_label)
                .small()
                .primary()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.websocket_sessions.contains_key(&tab_id) {
                        this.run_surface_handler(
                            &connect_disconnect_key,
                            &serde_json::Value::Null,
                            window,
                            cx,
                        );
                    } else {
                        this.websocket_connect(tab_id, &connect_url, &connect_headers, cx);
                    }
                })),
        );

    let status = div()
        .flex_none()
        .h(px(28.))
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(11.))
        .child(
            div()
                .size(px(7.))
                .rounded_full()
                .bg(websocket_status_color(state.status, colors)),
        )
        .child(
            div()
                .text_color(colors.muted)
                .child(websocket_status_label(state.status)),
        )
        .when_some(state.error.as_ref(), |this, error| {
            this.child(
                div()
                    .min_w(px(0.))
                    .text_color(colors.danger)
                    .child(match error.detail.as_deref() {
                        Some(detail) if !detail.is_empty() => {
                            format!("{} · {detail}", error.title)
                        }
                        _ => error.title.clone(),
                    }),
            )
        });

    let headers_section = div()
        .flex_none()
        .px_3()
        .pb_2()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(tr("app.http.ws_headers")),
        )
        .child(
            div()
                .h(px(64.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .child(headers_field.h_full()),
        );

    let mut message_list = div()
        .id(("websocket-messages", tab_id.0))
        .flex_1()
        .min_h(px(0.))
        .mx_3()
        .flex()
        .flex_col()
        .gap_2()
        .overflow_y_scroll();
    if state.messages.is_empty() {
        message_list = message_list.child(
            div()
                .py_6()
                .flex()
                .justify_center()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.http.ws_empty")),
        );
    } else {
        // 最新消息置顶，无需跟随滚动。
        for (index, message) in state.messages.iter().rev().enumerate() {
            message_list = message_list.child(websocket_message_row(index, message, colors));
        }
    }

    let send_bar = div()
        .flex_none()
        .h(px(50.))
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h(px(30.))
                .flex()
                .items_center()
                .px_1()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .child(
                    message_field
                        .h(px(28.))
                        .border_0()
                        .bg(gpui::transparent_black()),
                ),
        )
        .child(
            Button::new(("websocket-send", tab_id.0))
                .debug_selector(move || format!("websocket-send:{}", tab_id.0))
                .label(tr("app.http.ws_send"))
                .small()
                .primary()
                .disabled(state.status != fluxdb_app::WebSocketStatus::Connected)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.websocket_send_text(tab_id, &send_input, window, cx);
                })),
        )
        .child(
            Button::new(("websocket-clear", tab_id.0))
                .debug_selector(move || format!("websocket-clear:{}", tab_id.0))
                .label(tr("app.http.ws_clear"))
                .small()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(
                        &clear_key,
                        &serde_json::Value::Null,
                        window,
                        cx,
                    );
                })),
        );

    div()
        .size_full()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(request_bar)
        .child(status)
        .child(headers_section)
        .child(message_list)
        .child(send_bar)
}
