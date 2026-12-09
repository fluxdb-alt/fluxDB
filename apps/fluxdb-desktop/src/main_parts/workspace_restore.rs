// 工作区恢复：退出时记录标签，启动时重新打开。
//
// 快照只包含可恢复标签；查询 SQL 与 API 草稿由存储层加密落盘。
// 恢复不自动建立数据库连接；表页数据在激活时按既有流程按需加载。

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
                TabKind::HttpRequest(request) => WorkspaceTab::Http {
                    title: tab.title.clone(),
                    name: request.name.clone(),
                    method: request.method.as_str().to_string(),
                    url: request.url.clone(),
                    host_override: request.host_override.clone(),
                    headers: request.headers.clone(),
                    body: request.body.clone(),
                    transport: request.transport,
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
                self.dispatch(AppCommand::RestoreWorkspace { snapshot }, cx);
                // 只收到活动标签的 TabOpened，其余标签不会进 tab_order；
                // 按快照顺序补齐，否则新开标签会插到活动标签后面而不是末尾。
                self.tab_order = self
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .map(|tab| tab.id)
                    .collect();
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(error = %error, "工作区快照读取失败，按空工作区启动"),
        }
    }
}
