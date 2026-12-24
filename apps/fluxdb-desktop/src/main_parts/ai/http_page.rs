// HTTP 面板动作（内部 Agent 与 MCP 共用）：在桌面端真实标签页里打开已保存请求、
// 切换环境、填表并可选发送。冲突默认拒绝，只有用户显式 `overwrite` 才覆盖未保存草稿。
impl NavicatMain {
    /// 启动 MCP 外部调用提交的宿主 UI 动作泵；与内部会话的逐轮动作队列分离。
    fn start_mcp_ui_action_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(receiver) = self.mcp_ui_actions.take() else {
            return;
        };
        self._mcp_ui_action_pump = Some(cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
                let mut actions = Vec::new();
                let mut disconnected = false;
                for _ in 0..8 {
                    match receiver.try_recv() {
                        Ok(action) => actions.push(action),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if !actions.is_empty()
                    && view
                        .update_in(cx, |this, window, cx| {
                            for action in actions {
                                this.apply_ai_ui_action(action, window, cx);
                            }
                        })
                        .is_err()
                {
                    break;
                }
                // 轻量探活：窗口销毁后退出任务，避免空转。
                if disconnected || view.update(cx, |_, _| {}).is_err() {
                    break;
                }
            }
        }));
    }

    fn fail_ai_http_page(
        &mut self,
        request: &std::sync::Arc<fluxdb_app::AiHttpPageRequest>,
        code: &'static str,
        cx: &mut Context<Self>,
    ) {
        if !request.active() {
            request.complete(Err(code));
            cx.notify();
            return;
        }
        request.complete(Err(code));
        self.show_message(
            localize_backend_error_text(code),
            AppMessageKind::Warning,
            cx,
        );
        cx.notify();
    }

    /// 取消当前等待中的内部会话 HTTP 面板动作；MCP 动作不随内部 Turn 结束取消。
    fn cancel_ai_http_page_pending(&mut self, code: &'static str) {
        if self
            .ai_chat
            .http_page_pending
            .as_ref()
            .is_some_and(|(request, _)| request.requires_active_turn)
            && let Some((request, _)) = self.ai_chat.http_page_pending.take()
        {
            request.complete(Err(code));
        }
    }

    /// 只取消属于指定标签的等待动作（关标签/取消请求时调用）。
    fn cancel_ai_http_page_for_tab(&mut self, tab_id: TabId, code: &'static str) {
        if self
            .ai_chat
            .http_page_pending
            .as_ref()
            .is_some_and(|(_, pending)| *pending == tab_id)
            && let Some((request, _)) = self.ai_chat.http_page_pending.take()
        {
            request.complete(Err(code));
        }
    }

    fn apply_ai_http_page(
        &mut self,
        request: std::sync::Arc<fluxdb_app::AiHttpPageRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !request.active()
            || (request.requires_active_turn
                && !self
                    .ai_chat
                    .running
                    .as_ref()
                    .is_some_and(|job| job.turn_id == request.turn_id))
        {
            self.fail_ai_http_page(&request, "http_page_cancelled", cx);
            return;
        }
        if self.ai_chat.http_page_pending.is_some() {
            self.fail_ai_http_page(&request, "http_page_busy", cx);
            return;
        }
        let requests = match self.storage.load_http_saved_requests() {
            Ok(requests) => requests,
            Err(_) => {
                self.fail_ai_http_page(&request, "http_page_unavailable", cx);
                return;
            }
        };
        self.http_saved_requests = requests.clone();
        let Some(saved) = requests
            .iter()
            .find(|saved| saved.id == request.saved_id)
            .cloned()
        else {
            self.fail_ai_http_page(&request, "request_not_found", cx);
            return;
        };
        if saved.is_websocket() || saved.kind.trim() == "websocket" {
            self.fail_ai_http_page(&request, "unsupported_request_kind", cx);
            return;
        }
        if HttpMethod::parse(&saved.method).is_none() {
            self.fail_ai_http_page(&request, "invalid_request_method", cx);
            return;
        }
        if let Some(env_id) = request.environment_id.as_deref()
            && !self
                .controller
                .state()
                .settings
                .http_environments
                .iter()
                .any(|env| env.id == env_id)
        {
            self.fail_ai_http_page(&request, "environment_not_found", cx);
            return;
        }
        // 路径变量名来自已保存 URL，提前校验，避免先污染标签再报错。
        let path_names = http_path_variable_names(&saved.url);
        if request
            .path_params
            .iter()
            .any(|(name, _)| !path_names.iter().any(|known| known == name))
        {
            self.fail_ai_http_page(&request, "http_page_invalid", cx);
            return;
        }
        let active_tab = self.controller.state().active_tab().map(|tab| tab.id);
        let existing_tab = self
            .http_tab_saved_id
            .iter()
            .filter(|(tab_id, id)| {
                id.as_str() == saved.id
                    && self
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .any(|tab| tab.id == **tab_id)
            })
            .map(|(tab_id, _)| *tab_id)
            .find(|tab_id| Some(*tab_id) == active_tab)
            .or_else(|| {
                self.http_tab_saved_id
                    .iter()
                    .find(|(tab_id, id)| {
                        id.as_str() == saved.id
                            && self
                                .controller
                                .state()
                                .tabs
                                .iter()
                                .any(|tab| tab.id == **tab_id)
                    })
                    .map(|(tab_id, _)| *tab_id)
            });
        if let Some(tab_id) = existing_tab {
            let (dirty, sending) = self
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .map(|tab| {
                    let sending = self.http_send_tasks.contains_key(&tab_id)
                        || matches!(
                            &tab.kind,
                            TabKind::HttpRequest(request) if request.sending
                        );
                    (tab.dirty, sending)
                })
                .unwrap_or((false, false));
            if sending {
                self.fail_ai_http_page(&request, "http_page_busy", cx);
                return;
            }
            // 冲突策略：目标标签有未保存草稿时默认拒绝，只有显式覆盖才继续。
            if dirty && !request.overwrite {
                self.fail_ai_http_page(&request, "http_page_conflict", cx);
                return;
            }
        }

        if let Some(env_id) = request.environment_id.clone() {
            self.set_http_active_environment(Some(env_id), window, cx);
        }
        let tab_id = if let Some(tab_id) = existing_tab {
            tab_id
        } else {
            let event = self.dispatch(AppCommand::OpenHttpRequest, cx);
            let AppEvent::TabOpened(tab_id) = event else {
                self.fail_ai_http_page(&request, "http_page_unavailable", cx);
                return;
            };
            tab_id
        };
        self.load_http_saved_request_into_tab(tab_id, &saved, window, cx);

        if let Err(code) = self.apply_ai_http_page_overrides(tab_id, &saved, &request, window, cx) {
            self.fail_ai_http_page(&request, code, cx);
            return;
        }
        let request_state = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.clone()),
                _ => None,
            })
            .unwrap_or_else(HttpRequestState::new);
        let (url_input, headers_input, body_input) =
            self.http_request_inputs(tab_id, &request_state, window, cx);
        let url = url_input.read(cx).value().to_string();
        let headers = headers_input.read(cx).value().to_string();
        let body = body_input.read(cx).value().to_string();
        let _ = self.dispatch(
            AppCommand::UpdateHttpRequest {
                tab_id,
                method: request_state.method,
                url: url.clone(),
                headers,
                body,
            },
            cx,
        );
        if request.has_draft_overrides() {
            self.http_mark_dirty(tab_id, cx);
        }
        self.dispatch(AppCommand::ActivateTab(tab_id), cx);
        self.http_focus_folder = saved.folder_id.clone();
        self.show_connection_browser = true;
        self.save_workspace_snapshot();
        cx.notify();

        let environment_id = self.http_active_environment.clone();
        if !request.execute {
            let summary = serde_json::json!({
                "status": "prefilled",
                "sent": false,
                "tab_id": tab_id.0,
                "request_id": saved.id,
                "request_name": saved.name,
                "method": saved.method,
                "url": fluxdb_app::http_tool_redact_url(&url),
                "environment_id": environment_id,
                "dirty": request.has_draft_overrides(),
            });
            request.complete(Ok(summary));
            self.show_message(
                tr("app.ai.http_page.prefilled").to_string(),
                AppMessageKind::Info,
                cx,
            );
            return;
        }
        self.ai_chat.http_page_pending = Some((request.clone(), tab_id));
        if let Err(code) = self.send_http_request(
            tab_id,
            &url_input,
            &headers_input,
            &body_input,
            window,
            cx,
        ) {
            let _ = self.ai_chat.http_page_pending.take();
            self.fail_ai_http_page(&request, code, cx);
        }
    }

    /// 叠加本次动作的临时覆盖到已载入的标签；不改写已保存记录。
    fn apply_ai_http_page_overrides(
        &mut self,
        tab_id: TabId,
        saved: &fluxdb_core::SavedHttpRequest,
        request: &fluxdb_app::AiHttpPageRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let request_state = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.clone()),
                _ => None,
            })
            .ok_or("http_page_unavailable")?;
        let (url_input, headers_input, body_input) =
            self.http_request_inputs(tab_id, &request_state, window, cx);

        if !request.path_params.is_empty() {
            let url = url_input.read(cx).value().to_string();
            let names = http_path_variable_names(&url);
            for (name, _) in &request.path_params {
                if !names.iter().any(|known| known == name) {
                    return Err("http_page_invalid");
                }
            }
            let _ = self.http_path_param_rows(tab_id, &names, window, cx);
            for (name, value) in &request.path_params {
                if let Some(param) = self
                    .http_path_param_values
                    .get_mut(&(tab_id, name.clone()))
                {
                    param.value = value.clone();
                }
                if let Some((input, _)) = self
                    .http_path_param_inputs
                    .get(&(tab_id, name.clone()))
                    .cloned()
                {
                    input.update(cx, |input, cx| input.set_value(value.clone(), window, cx));
                }
            }
        }
        if !request.query_params.is_empty() {
            let url = url_input.read(cx).value().to_string();
            let mut params = Self::http_parse_url_params(&url);
            for (name, value) in &request.query_params {
                if let Some(row) = params.iter_mut().find(|(key, _)| key == name) {
                    row.1 = value.clone();
                } else {
                    params.push((name.clone(), value.clone()));
                }
            }
            let url = http_merge_params_into_url(&url, params);
            url_input.update(cx, |input, cx| input.set_value(url, window, cx));
            self.http_reload_param_rows(tab_id, &url_input, window, cx);
        }
        if !request.headers.is_empty() {
            let text = headers_input.read(cx).value().to_string();
            let mut rows = Self::http_parse_header_rows(&text);
            for (name, value) in &request.headers {
                if let Some(row) = rows
                    .iter_mut()
                    .find(|(key, _, _)| key.eq_ignore_ascii_case(name))
                {
                    row.1 = value.clone();
                    row.2 = true;
                } else {
                    rows.push((name.clone(), value.clone(), true));
                }
            }
            let text = rows
                .iter()
                .map(|(name, value, enabled)| {
                    if *enabled {
                        format!("{name}: {value}")
                    } else {
                        format!("# {name}: {value}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            headers_input.update(cx, |input, cx| input.set_value(text, window, cx));
            self.http_header_row_counts.insert(tab_id, rows.len());
            let _ = self.http_header_rows(tab_id, &headers_input, window, cx);
            self.http_reload_header_rows(tab_id, &headers_input, window, cx);
        }
        if let Some(kind) = request.body_kind {
            self.http_body_kinds
                .insert(tab_id, HttpBodyKind::parse(kind));
        }
        if let Some(language) = request.body_language {
            let language = HttpRawLanguage::parse(language);
            self.http_body_languages.insert(tab_id, language);
            if let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() {
                editor.update(cx, |editor, cx| {
                    editor.set_highlighter(language.grammar(), cx);
                });
            }
        }
        if let Some(body) = &request.body {
            body_input.update(cx, |editor, cx| {
                editor.set_value(body.clone(), window, cx)
            });
        }
        if let Some(fields) = &request.body_fields {
            self.http_replace_body_rows(tab_id, fields, window, cx);
        }
        if request.body_kind.is_some()
            || request.body_language.is_some()
            || request.body.is_some()
            || request.body_fields.is_some()
        {
            self.http_validate_body_json(tab_id, cx);
        }
        if request.auth_kind.is_some() || !request.auth_fields.is_empty() {
            if let Some(kind) = request.auth_kind {
                self.http_auth_kind.insert(tab_id, kind);
            }
            let kind = self
                .http_auth_kind
                .get(&tab_id)
                .copied()
                .unwrap_or(HttpAuthKind::Inherit);
            self.http_oauth2_status.remove(&tab_id);
            for spec in http_auth_field_specs(kind) {
                let value = request
                    .auth_fields
                    .get(spec.key)
                    .cloned()
                    .or_else(|| saved.auth_fields.get(spec.key).cloned())
                    .unwrap_or_else(|| spec.default.to_string());
                let label = tr(spec.label);
                if spec.multiline {
                    let state =
                        self.http_auth_textarea(tab_id, spec.key, label, spec.default, window, cx);
                    state.update(cx, |state, cx| state.set_value(value, window, cx));
                } else {
                    let input =
                        self.http_auth_input(tab_id, spec.key, label, spec.default, window, cx);
                    input.update(cx, |input, cx| input.set_value(value, window, cx));
                }
            }
        }
        Ok(())
    }

    /// 收到 HTTP 请求终态时完成等待中的面板动作；摘要只含脱敏目标与响应元数据。
    fn complete_ai_http_page_result(
        &mut self,
        tab_id: TabId,
        result: &Result<HttpResponseState, UserFacingError>,
        cx: &mut Context<Self>,
    ) {
        if !self
            .ai_chat
            .http_page_pending
            .as_ref()
            .is_some_and(|(_, pending)| *pending == tab_id)
        {
            return;
        }
        let Some((request, _)) = self.ai_chat.http_page_pending.take() else {
            return;
        };
        match result {
            Ok(response) => {
                let sent = self.http_last_sent_requests.get(&tab_id);
                let request_state = self
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => Some(request.clone()),
                        _ => None,
                    });
                let raw_url = sent
                    .map(|sent| sent.url.clone())
                    .or_else(|| request_state.as_ref().map(|state| state.url.clone()))
                    .unwrap_or_default();
                let method = sent
                    .map(|sent| sent.method.clone())
                    .or_else(|| {
                        request_state
                            .as_ref()
                            .map(|state| state.method.as_str().to_string())
                    })
                    .unwrap_or_default();
                let summary = serde_json::json!({
                    "status": "sent",
                    "sent": true,
                    "tab_id": tab_id.0,
                    "request_id": request.saved_id,
                    "request_name": request_state
                        .as_ref()
                        .and_then(|state| state.name.clone())
                        .unwrap_or_default(),
                    "method": method,
                    "url": fluxdb_app::http_tool_redact_url(&raw_url),
                    "environment_id": self.http_active_environment.clone(),
                    "http_status": response.status,
                    "reason": response.reason,
                    "elapsed_ms": response.elapsed_ms,
                    "body_bytes": response.body_bytes,
                    "response_truncated": response.truncated,
                    "response_header_count": response.headers.len(),
                    "dirty": request.has_draft_overrides(),
                });
                request.complete(Ok(summary));
                if response.status >= 400 {
                    self.show_message(
                        tr("app.ai.http_page.sent_error").to_string(),
                        AppMessageKind::Warning,
                        cx,
                    );
                } else {
                    self.show_message(
                        tr("app.ai.http_page.sent").to_string(),
                        AppMessageKind::Info,
                        cx,
                    );
                }
            }
            Err(_) => {
                request.complete(Err("http_page_failed"));
                self.show_message(
                    localize_backend_error_text("http_page_failed"),
                    AppMessageKind::Warning,
                    cx,
                );
            }
        }
        cx.notify();
    }
}
