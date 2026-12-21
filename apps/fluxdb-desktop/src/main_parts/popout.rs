/// 弹出窗口需要随标签迁移的界面局部状态。
///
/// 控制器状态（标签、文本、结果、改动集）由 `fork_tab_for_popout` 整体复制；这里只补
/// `NavicatMain` 自己持有的按标签 / 按分屏界面状态，避免筛选、排序、输出页签和面板开关丢失。
struct PopoutUiSeed {
    tab_id: TabId,
    auto_commit: bool,
    query_save_target: Option<QuerySaveTarget>,
    query_output_tabs: BTreeMap<QueryPaneKey, QueryOutputTab>,
    query_pane_compact: BTreeMap<QueryPaneKey, bool>,
    query_plan_selected_nodes: BTreeMap<QueryPaneKey, usize>,
    query_plan_view_modes: BTreeMap<QueryPaneKey, QueryPlanViewMode>,
    collapsed_query_outputs: BTreeSet<QueryPaneKey>,
    query_output_heights: BTreeMap<QueryPaneKey, f32>,
    query_output_widths: BTreeMap<QueryPaneKey, f32>,
    query_result_sort_rules: BTreeMap<QueryResultSortKey, Vec<DataSortRule>>,
    query_result_cell_detail: BTreeMap<QueryPaneKey, QueryResultCellDetail>,
    large_value_windows: BTreeMap<QueryPaneKey, LargeValueWindows>,
    cell_view_modes: BTreeMap<QueryPaneKey, CellViewSelection>,
    data_filter_panel: bool,
    data_filter_rules: BTreeMap<TabId, Vec<DataFilterRule>>,
    data_relation_panel: bool,
    data_relation_edges: BTreeMap<TabId, Vec<fluxdb_core::ErForeignKeyEdge>>,
    data_logical_relationships: BTreeMap<TabId, Vec<fluxdb_core::ErRelationship>>,
    data_relation_expanded: BTreeSet<(TabId, String)>,
    data_relation_previews: BTreeMap<(TabId, String), RelationPreviewState>,
    data_view_modes: BTreeMap<TabId, DataViewMode>,
    data_relation_panel_widths: BTreeMap<TabId, f32>,
    data_sort_rules: BTreeMap<TabId, Vec<DataSortRule>>,
    data_filter_draft_rules: BTreeMap<TabId, Vec<DataFilterRule>>,
    data_sort_draft_rules: BTreeMap<TabId, Vec<DataSortRule>>,
    data_sort_clear_undo: BTreeMap<TabId, Vec<DataSortRule>>,
    data_filter_grouped_tabs: BTreeSet<TabId>,
    data_filter_modes: BTreeMap<TabId, DataFilterMode>,
    data_filter_texts: BTreeMap<TabId, String>,
    data_sort_texts: BTreeMap<TabId, String>,
    data_filter_panel_heights: BTreeMap<TabId, f32>,
    cell_detail_drawer_heights: BTreeMap<TabId, f32>,
    local_table_filters: BTreeMap<TabId, BTreeMap<String, BTreeSet<String>>>,
    data_total_rows: BTreeMap<TabId, u64>,
    data_search_panel: bool,
    data_search_query: Option<String>,
    data_search_active_match: Option<DataSearchMatch>,
    data_search_highlight_all: bool,
}

fn popout_titlebar_options(title: String) -> TitlebarOptions {
    TitlebarOptions {
        title: Some(SharedString::from(title)),
        appears_transparent: true,
        #[cfg(target_os = "macos")]
        traffic_light_position: Some(point(px(17.), px(12.))),
        #[cfg(not(target_os = "macos"))]
        traffic_light_position: None,
    }
}

/// 弹出窗口不能新建标签或进入设置/全局配置流程；这些操作留在主窗口。
fn is_popout_blocked_command(command: &AppCommand) -> bool {
    matches!(
        command,
        AppCommand::OpenObjectList(..)
            | AppCommand::OpenDataEditor(..)
            | AppCommand::OpenBackupList(..)
            | AppCommand::OpenErDiagram(..)
            | AppCommand::OpenQueryEditor(..)
            | AppCommand::OpenUserAdmin(..)
            | AppCommand::OpenServerPanel(..)
            | AppCommand::OpenRedisServerPanel(..)
            | AppCommand::OpenMongoServerPanel(..)
            | AppCommand::OpenSettings
            | AppCommand::OpenAiChatTab
            | AppCommand::OpenQueryEditorInDatabase { .. }
            | AppCommand::OpenRedisWorkbench { .. }
            | AppCommand::OpenRedisCli { .. }
            | AppCommand::OpenRedisPubSub { .. }
            | AppCommand::OpenMongoCollection { .. }
            | AppCommand::OpenMongoCli { .. }
            | AppCommand::OpenMongoWorkbench { .. }
            | AppCommand::OpenCreateTable { .. }
            | AppCommand::OpenDesignTable(..)
            | AppCommand::FinishOpenDesignTable { .. }
            | AppCommand::OpenSqlServerSecurityForm { .. }
    )
}

impl NavicatMain {
    /// 弹出前检查：查询运行、数据加载/提交、筛选应用期间迁移会改变状态归属，先等结束。
    fn tab_has_running_work(&self, tab: &TabState) -> bool {
        match &tab.kind {
            TabKind::DataEditor(editor) => {
                editor.loading
                    || editor.submitting
                    || self.data_change_apply_in_flight(tab.id)
                    || self.data_filter_applying_tabs.contains(&tab.id)
            }
            TabKind::QueryEditor(editor) => {
                editor.panes.iter().any(|pane| {
                    pane.running
                        || pane
                            .result_editors
                            .values()
                            .any(|editor| editor.loading || editor.submitting)
                }) || self.data_change_apply_in_flight(tab.id)
                    || self.data_filter_applying_tabs.contains(&tab.id)
            }
            _ => false,
        }
    }

    fn build_popout_ui_seed(&self, tab_id: TabId) -> PopoutUiSeed {
        let pane_matches = |key: &QueryPaneKey| key.tab_id == tab_id;
        let data_entry = |key: &TabId| *key == tab_id;
        PopoutUiSeed {
            tab_id,
            auto_commit: self.auto_commit_data_tabs.contains(&tab_id),
            query_save_target: self.query_save_targets.get(&tab_id).cloned(),
            query_output_tabs: self
                .query_output_tabs
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            query_pane_compact: self
                .query_pane_compact
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            query_plan_selected_nodes: self
                .query_plan_selected_nodes
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            query_plan_view_modes: self
                .query_plan_view_modes
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            collapsed_query_outputs: self
                .collapsed_query_outputs
                .iter()
                .filter(|key| pane_matches(key))
                .copied()
                .collect(),
            query_output_heights: self
                .query_output_heights
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            query_output_widths: self
                .query_output_widths
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            query_result_sort_rules: self
                .query_result_sort_rules
                .iter()
                .filter(|(key, _)| key.tab_id == tab_id)
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            query_result_cell_detail: self
                .query_result_cell_detail
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            large_value_windows: self
                .large_value_windows
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            cell_view_modes: self
                .cell_view_modes
                .iter()
                .filter(|(key, _)| pane_matches(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            data_filter_panel: self.data_filter_panels.contains(&tab_id),
            data_filter_rules: self
                .data_filter_rules
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_relation_panel: self.data_relation_panels.contains(&tab_id),
            data_relation_edges: self
                .data_relation_edges
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_logical_relationships: self
                .data_logical_relationships
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_relation_expanded: self
                .data_relation_expanded
                .iter()
                .filter(|(key, _)| key.0 == tab_id.0)
                .cloned()
                .collect(),
            data_relation_previews: self
                .data_relation_previews
                .iter()
                .filter(|(key, _)| key.0 == tab_id)
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            data_view_modes: self
                .data_view_modes
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            data_relation_panel_widths: self
                .data_relation_panel_widths
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            data_sort_rules: self
                .data_sort_rules
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_filter_draft_rules: self
                .data_filter_draft_rules
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_sort_draft_rules: self
                .data_sort_draft_rules
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_sort_clear_undo: self
                .data_sort_clear_undo
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_filter_grouped_tabs: self
                .data_filter_grouped_tabs
                .iter()
                .filter(|key| data_entry(key))
                .copied()
                .collect(),
            data_filter_modes: self
                .data_filter_modes
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            data_filter_texts: self
                .data_filter_texts
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_sort_texts: self
                .data_sort_texts
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_filter_panel_heights: self
                .data_filter_panel_heights
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            cell_detail_drawer_heights: self
                .cell_detail_drawer_heights
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            local_table_filters: self
                .local_table_filters
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, value.clone()))
                .collect(),
            data_total_rows: self
                .data_total_rows
                .iter()
                .filter(|(key, _)| data_entry(key))
                .map(|(key, value)| (*key, *value))
                .collect(),
            data_search_panel: self.data_search_panels.contains(&tab_id),
            data_search_query: self.data_search_queries.get(&tab_id).cloned(),
            data_search_active_match: self.data_search_active_matches.get(&tab_id).cloned(),
            data_search_highlight_all: self.data_search_highlight_all_tabs.contains(&tab_id),
        }
    }

    fn apply_popout_ui_seed(&mut self, seed: PopoutUiSeed) {
        let tab_id = seed.tab_id;
        if seed.auto_commit {
            self.auto_commit_data_tabs.insert(tab_id);
        }
        if let Some(target) = seed.query_save_target {
            self.query_save_targets.insert(tab_id, target);
        }
        self.query_output_tabs = seed.query_output_tabs;
        self.query_pane_compact = seed.query_pane_compact;
        self.query_plan_selected_nodes = seed.query_plan_selected_nodes;
        self.query_plan_view_modes = seed.query_plan_view_modes;
        self.collapsed_query_outputs = seed.collapsed_query_outputs;
        self.query_output_heights = seed.query_output_heights;
        self.query_output_widths = seed.query_output_widths;
        self.query_result_sort_rules = seed.query_result_sort_rules;
        self.query_result_cell_detail = seed.query_result_cell_detail;
        self.large_value_windows = seed.large_value_windows;
        self.cell_view_modes = seed.cell_view_modes;
        if seed.data_filter_panel {
            self.data_filter_panels.insert(tab_id);
        }
        self.data_filter_rules = seed.data_filter_rules;
        if seed.data_relation_panel {
            self.data_relation_panels.insert(tab_id);
        }
        self.data_relation_edges = seed.data_relation_edges;
        self.data_logical_relationships = seed.data_logical_relationships;
        self.data_relation_expanded = seed.data_relation_expanded;
        self.data_relation_previews = seed.data_relation_previews;
        self.data_view_modes = seed.data_view_modes;
        self.data_relation_panel_widths = seed.data_relation_panel_widths;
        self.data_sort_rules = seed.data_sort_rules;
        self.data_filter_draft_rules = seed.data_filter_draft_rules;
        self.data_sort_draft_rules = seed.data_sort_draft_rules;
        self.data_sort_clear_undo = seed.data_sort_clear_undo;
        self.data_filter_grouped_tabs = seed.data_filter_grouped_tabs;
        self.data_filter_modes = seed.data_filter_modes;
        self.data_filter_texts = seed.data_filter_texts;
        self.data_sort_texts = seed.data_sort_texts;
        self.data_filter_panel_heights = seed.data_filter_panel_heights;
        self.cell_detail_drawer_heights = seed.cell_detail_drawer_heights;
        self.local_table_filters = seed.local_table_filters;
        self.data_total_rows = seed.data_total_rows;
        if seed.data_search_panel {
            self.data_search_panels.insert(tab_id);
        }
        if let Some(query) = seed.data_search_query {
            self.data_search_queries.insert(tab_id, query);
        }
        if let Some(active) = seed.data_search_active_match {
            self.data_search_active_matches.insert(tab_id, active);
        }
        if seed.data_search_highlight_all {
            self.data_search_highlight_all_tabs.insert(tab_id);
        }
    }

    /// 把数据页 / SQL 编辑器标签弹出为独立窗口。
    ///
    /// 先以分叉控制器建窗，成功后再从主窗口摘除标签；建窗失败时主窗口保持原样，
    /// 不会丢失标签页。摘除时不释放查询会话，弹出窗口关闭时由正常 CloseTab 释放。
    fn open_tab_in_new_window(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.popout_window {
            self.show_message(
                tr("app.popout.single_tab_only").as_ref(),
                AppMessageKind::Info,
                cx,
            );
            return;
        }
        let Some(tab) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .cloned()
        else {
            return;
        };
        if !matches!(
            tab.kind,
            TabKind::DataEditor(_) | TabKind::QueryEditor(_)
        ) {
            return;
        }
        if self.tab_has_running_work(&tab) {
            self.show_message(
                tr("app.popout.busy_blocked").as_ref(),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }
        let Some(forked) = self.controller.fork_tab_for_popout(tab_id) else {
            return;
        };
        let seed = self.build_popout_ui_seed(tab_id);
        let storage = self.storage.clone();
        let theme_mode = self.theme_mode;
        let title = tab_title(&tab, false);
        let current = window.bounds();
        let popout_bounds = Bounds {
            origin: point(current.origin.x + px(28.), current.origin.y + px(28.)),
            size: size(
                current.size.width.max(px(720.)),
                current.size.height.max(px(480.)),
            ),
        };
        let opened = cx.open_window(
            WindowOptions {
                focus: true,
                is_resizable: true,
                titlebar: Some(popout_titlebar_options(title)),
                #[cfg(target_os = "linux")]
                app_id: Some("com.shining3d.fluxdb".to_string()),
                #[cfg(target_os = "linux")]
                window_decorations: Some(gpui::WindowDecorations::Client),
                window_bounds: Some(WindowBounds::Windowed(popout_bounds)),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| {
                    let mut main = navicat_main_new(window, cx, forked, storage, theme_mode);
                    main.popout_window = true;
                    main.popout_tab_id = Some(tab_id);
                    main.show_connection_browser = false;
                    main.ai_chat.open = false;
                    main.ai_chat.recovery_pending = false;
                    main.ai_chat.debug_open_pending = false;
                    main.persisted_history_loaded = true;
                    main.apply_popout_ui_seed(seed);
                    main
                });
                let view_for_close = view.clone();
                window.on_window_should_close(cx, move |_window, cx| {
                    // 关闭回调内不同步改视图状态；交到下一轮主线程任务再走 CloseTab。
                    let view = view_for_close.clone();
                    cx.spawn(async move |cx| {
                        view.update(cx, |this, cx| {
                            this.request_close_popout_window(cx);
                        });
                    })
                    .detach();
                    false
                });
                cx.new(|cx| Root::new(view, window, cx))
            },
        );
        match opened {
            Ok(_) => {
                let previous_tabs = self
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .map(|tab| tab.id)
                    .collect::<Vec<_>>();
                if self.controller.detach_tab_for_popout(tab_id) {
                    self.apply_closed_tabs(previous_tabs, cx);
                    cx.notify();
                }
            }
            Err(error) => {
                self.show_message(
                    tr("app.popout.open_failed").replace("%{error}", &error.to_string()),
                    AppMessageKind::Error,
                    cx,
                );
            }
        }
    }

    /// 关闭弹出窗口：走正常 CloseTab，未保存内容弹确认框，确认后由渲染期移除窗口。
    fn request_close_popout_window(&mut self, cx: &mut Context<Self>) {
        if !self.popout_window || self.popout_close_scheduled {
            return;
        }
        let tab_id = self
            .controller
            .state()
            .tabs
            .first()
            .map(|tab| tab.id)
            .or(self.popout_tab_id);
        if let Some(tab_id) = tab_id {
            self.dispatch(AppCommand::CloseTab(tab_id), cx);
        } else {
            cx.notify();
        }
    }
}

/// 关闭已清空标签的弹出窗口。
///
/// macOS 不能直接 `remove_window()`：GPUI 的 `MacWindow::drop` 会异步调用原生 `close`，
/// 触发已注册的 `on_close` 回调再次更新窗口；此时窗口已从 `App` 移除，会记录
/// `window not found`。改为在 `update_window` 返回后调用原生 `NSWindow.close()`，
/// 让回调在窗口仍注册时完成清理。其他平台仍直接移除。
fn close_popout_window(window_handle: gpui::AnyWindowHandle, cx: &mut gpui::AsyncApp) {
    #[cfg(target_os = "macos")]
    {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let ns_window = cx
            .update_window(window_handle, |_, window, _| {
                let handle = HasWindowHandle::window_handle(window).ok()?;
                let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                    return None;
                };
                let view = handle.ns_view.as_ptr().cast::<AnyObject>();
                let ns_window: *mut AnyObject = unsafe { msg_send![view, window] };
                (!ns_window.is_null()).then_some(ns_window as usize)
            })
            .ok()
            .flatten();
        if let Some(ns_window) = ns_window {
            let ns_window = ns_window as *mut AnyObject;
            unsafe {
                let _: () = msg_send![ns_window, close];
            }
            return;
        }
    }
    let _ = cx.update_window(window_handle, |_, window, _| window.remove_window());
}

/// 当前进程所有窗口是否存在未保存工作（主窗口与弹出窗口合并判断）。
fn windows_have_unsaved_work(cx: &App) -> bool {
    cx.windows().into_iter().any(|handle| {
        let Some(root) = handle.downcast::<Root>() else {
            return false;
        };
        root.read_with(cx, |root, cx| {
            navicat_main_from_root(root)
                .map(|main| main.read(cx).has_unsaved_work())
                .unwrap_or(false)
        })
        .unwrap_or(false)
    })
}
