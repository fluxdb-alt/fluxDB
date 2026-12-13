// 工作区恢复：退出时记录标签，启动时重新打开。
//
// 快照只包含可恢复标签；查询 SQL 与 API 草稿由存储层加密落盘。
// 恢复不自动建立数据库连接；表页数据在激活时按既有流程按需加载。

/// 完全空白的 HTTP 草稿没有可恢复内容；写入快照只会在下次启动留下空标签。
fn http_request_is_blank(request: &HttpRequestState) -> bool {
    request
        .name
        .as_deref()
        .is_none_or(|name| name.trim().is_empty())
        && request.url.trim().is_empty()
        && request
            .host_override
            .as_deref()
            .is_none_or(|host| host.trim().is_empty())
        && request.headers.trim().is_empty()
        && request.body.trim().is_empty()
}

impl NavicatMain {
    /// 收集当前工作区快照；不支持恢复的标签（设置、ER、备份等）跳过。
    fn workspace_snapshot(&self) -> fluxdb_core::WorkspaceSnapshot {
        use fluxdb_core::{ObjectPathIdentity, WorkspaceSnapshot, WorkspaceTab};

        let state = self.controller.state();
        let mut tabs = Vec::new();
        let mut active = None;
        for tab in &state.tabs {
            let entry = match &tab.kind {
                TabKind::QueryEditor(editor) => WorkspaceTab::Query {
                    connection_id: editor.connection_id.0,
                    database: editor.database.clone(),
                    schema: editor.schema.clone(),
                    text: editor.active().text.clone(),
                    title: tab.title.clone(),
                },
                TabKind::DataEditor(editor) => WorkspaceTab::DataEditor {
                    object: ObjectPathIdentity {
                        connection_id: editor.object.connection_id.0,
                        database: editor.object.database.clone(),
                        schema: editor.object.schema.clone(),
                        name: editor.object.name.clone(),
                        kind: editor.object.kind,
                    },
                    title: tab.title.clone(),
                },
                TabKind::HttpRequest(request) if http_request_is_blank(request) => continue,
                TabKind::HttpRequest(request) => WorkspaceTab::Http {
                    title: tab.title.clone(),
                    name: request.name.clone(),
                    saved_request_id: self.http_tab_saved_id.get(&tab.id).cloned(),
                    method: request.method.as_str().to_string(),
                    url: request.url.clone(),
                    host_override: request.host_override.clone(),
                    headers: request.headers.clone(),
                    body: request.body.clone(),
                    transport: request.transport.clone(),
                },
                _ => continue,
            };
            if state.active_tab == Some(tab.id) {
                active = Some(tabs.len());
            }
            tabs.push(entry);
        }
        WorkspaceSnapshot { tabs, active }
    }

    fn save_workspace_snapshot(&self) {
        let snapshot = self.workspace_snapshot();
        if let Err(error) = self.storage.save_workspace_snapshot(&snapshot) {
            tracing::warn!(error = %error, "工作区快照保存失败");
        }
    }

    /// 启动时恢复上次退出前的标签；读取失败按空工作区启动。
    fn restore_workspace_snapshot(&mut self, cx: &mut Context<Self>) {
        match self.storage.load_workspace_snapshot() {
            Ok(Some(snapshot)) if !snapshot.tabs.is_empty() => {
                // 已保存接口 id 只存在桌面端映射里；按恢复后的标签顺序回填，
                // 否则侧边栏点击找不到原标签，会重复打开同一接口。
                let saved_links: Vec<Option<String>> = snapshot
                    .tabs
                    .iter()
                    .filter(|tab| !matches!(tab, fluxdb_core::WorkspaceTab::HttpHome))
                    .map(|tab| match tab {
                        fluxdb_core::WorkspaceTab::Http {
                            saved_request_id, ..
                        } => saved_request_id.clone(),
                        _ => None,
                    })
                    .collect();
                self.dispatch(AppCommand::RestoreWorkspace { snapshot }, cx);
                // 旧快照可能在请求回填前写入：空标签仍绑着已保存接口 id。
                // 先用加密存储里的记录补齐，避免启动后显示空的「API 请求」标签。
                let mut blank_http_links = Vec::new();
                for (tab, saved_id) in self.controller.state().tabs.iter().zip(saved_links) {
                    if let Some(saved_id) = saved_id {
                        let blank = matches!(
                            &tab.kind,
                            TabKind::HttpRequest(request) if http_request_is_blank(request)
                        );
                        if blank {
                            blank_http_links.push((tab.id, saved_id.clone()));
                        }
                        self.http_tab_saved_id.insert(tab.id, saved_id.clone());
                        // 快照不记录脚本库引用；按加密记录补回，避免恢复后脚本分区为空。
                        if let Some(saved) = self
                            .http_saved_requests
                            .iter()
                            .find(|request| request.id == *saved_id)
                        {
                            let mut pre_scripts = saved.pre_request_scripts.clone();
                            let mut post_scripts = saved.post_response_scripts.clone();
                            normalize_http_script_selections(
                                &mut pre_scripts,
                                &saved.pre_request_source,
                            );
                            normalize_http_script_selections(
                                &mut post_scripts,
                                &saved.post_response_source,
                            );
                            self.http_pre_script_selections.insert(tab.id, pre_scripts);
                            self.http_post_script_selections.insert(tab.id, post_scripts);
                        }
                    }
                }
                for (tab_id, saved_id) in blank_http_links {
                    if let Some(saved) = self
                        .http_saved_requests
                        .iter()
                        .find(|request| request.id == saved_id)
                        .cloned()
                    {
                        self.fill_blank_http_tab_from_saved(tab_id, &saved, cx);
                    }
                }
                // 旧快照里还可能残留既没绑定已保存接口、也没有任何内容的空标签；
                // 它们没有可恢复的数据，直接关闭，避免启动后出现多个「API 请求」。
                let stale_blank_tabs = self
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .filter(|tab| {
                        matches!(
                            &tab.kind,
                            TabKind::HttpRequest(request) if http_request_is_blank(request)
                        )
                    })
                    .map(|tab| tab.id)
                    .collect::<Vec<_>>();
                if !stale_blank_tabs.is_empty() {
                    self.dispatch(AppCommand::CloseTabs(stale_blank_tabs), cx);
                }
                // 只收到活动标签的 TabOpened，其余标签不会进 tab_order；
                // 按快照顺序补齐，否则新开标签会插到活动标签后面而不是末尾。
                self.tab_order = self
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .map(|tab| tab.id)
                    .collect();
                self.save_workspace_snapshot();
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(error = %error, "工作区快照读取失败，按空工作区启动"),
        }
    }
}
