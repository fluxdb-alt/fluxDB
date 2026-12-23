// 面板控件复用 gpui-component Input/ResizablePanel。仅宿主 GUI 状态，业务在 app。
struct AiChatUi {
    open: bool,
    loading: bool,
    loaded: bool,
    tab_id: Option<TabId>,
    context_tab: Option<TabId>,
    mode_menu_open: bool,
    history: bool,
    dirty: bool,
    error: Option<String>,
    mode: fluxdb_storage::ai_platform::settings::PanelMode,
    drawer: f64,
    embedded: f64,
    input: Entity<TextareaState>,
    agent_select: Entity<SelectState<SearchableVec<AiChatModelOption>>>,
    agent_options: Vec<AiChatModelOption>,
    model_select: Entity<SelectState<SearchableVec<AiChatModelOption>>>,
    _model_subscription: Subscription,
    model_options: Vec<AiChatModelOption>,
    reference_open: bool,
    reference_index: usize,
    reference_scroll: gpui::ScrollHandle,
    reference_chips_scroll: gpui::ScrollHandle,
    composer_bounds: gpui::Bounds<gpui::Pixels>,
    panel_height: gpui::Pixels,
    reference_height: gpui::Pixels,
    input_max_rows: usize,
    reference_query: Option<String>,
    reference_options: Vec<fluxdb_app::AiContextReference>,
    reference_error: Option<String>,
    reference_loading: bool,
    attachment_loading: bool,
    reference_epoch: u64,
    reference_task: Option<Task<()>>,
    reference_errors: BTreeMap<String, String>,
    /// 本次 `@query` 没有匹配到任何候选（与"检索失败"区分）。
    reference_no_match: bool,
    _input_subscription: Subscription,
    scroll: gpui::ScrollHandle,
    /// 流式助手正文的 Markdown 实体：只持有"已揭示"文本，末条助手消息流式期由它渲染。
    /// 惰性创建——只有真正开始流式时才建，避免每个窗口都挂一个后台解析任务。
    stream_view: Option<Entity<gpui_component::text::TextViewState>>,
    /// 未揭示增量与揭示进度（内存态，不落盘）。
    stream: AiChatStream,
    /// 16ms 平滑揭示任务句柄；仅在有待揭示文本时存活。
    stream_reveal: Option<Task<()>>,
    pending: std::collections::VecDeque<fluxdb_app::AiConversationCommand>,
    _io: Option<Task<()>>,
    deciding_approval: bool,
    _pump: Option<Task<()>>,
    /// 本轮 AI 工具提交的宿主 UI 动作；只由当前任务持有，任务结束后丢弃。
    ui_actions: Option<fluxdb_app::UiActionReceiver>,
    running: Option<fluxdb_app::AiConversationJob>,
    cancel: Option<fluxdb_core::CancelFlag>,
    /// 正在执行工具的最新实时进度（按 `call_id`）；终态回执到达后清理。
    /// 只保留未完成调用，避免长会话无限累积。
    tool_progress: std::collections::BTreeMap<String, fluxdb_app::AiConversationToolProgress>,
    runtime: Option<fluxdb_app::AiRuntimeHandle>,
    _runtime_quit: Subscription,
    recovery_pending: bool,
    recovery_failed: bool,
    epoch: u64,
    /// 「用 AI 修复」在会话尚未加载时待填入并发送的提示词。
    pending_fix_prompt: Option<String>,
    pending_sql_edit: Option<fluxdb_app::SqlEditorEditGrant>,
    table_query_ran: bool,
    /// 本轮已打开表页的绑定；按 page_ref 保留，后续打开其他表不会让旧句柄失效。
    table_page_bindings: std::collections::BTreeMap<String, AiTablePageBinding>,
    table_page_task: Option<Task<()>>,
    /// 正在进行中的 AI 页面查询回桥；用户接管时立即结束等待，避免工具空等到超时。
    table_page_request: Option<std::sync::Arc<fluxdb_app::AiTablePageRequest>>,
    /// 正在执行中的 AI HTTP 面板动作（请求 + 发起标签），面板结果返回后完成回执。
    http_page_pending:
        Option<(std::sync::Arc<fluxdb_app::AiHttpPageRequest>, TabId)>,
    debug_open_pending: bool,
    follow_reply: bool,
    new_reply: bool,
    scripted_fixture: bool,
    scripted_stream_fixture: AiChatStreamFixture,
    #[cfg(test)]
    scripted_edit_sql: Option<String>,
    #[cfg(test)]
    scripted_table_query: Option<(ObjectPath, fluxdb_app::AiTableQuery)>,
}
impl AiChatUi {
    fn new(window: &mut Window, cx: &mut Context<NavicatMain>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 16)
                .placeholder(tr("app.ai.chat.composer.placeholder"))
        });
        let sub = cx.subscribe_in(
            &input,
            window,
            |this: &mut NavicatMain, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.ai_chat.dirty = true;
                    // 输入变化即时重算 `@` 候选：只有存在未闭合的 `@query` 才打开下拉。
                    this.refresh_ai_reference_menu(window, cx);
                    if this.ai_chat.input.read(cx).value().rfind('@').is_none() {
                        this.ai_chat.reference_open = false;
                    }
                    cx.notify();
                }
            },
        );
        let model_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(Vec::<AiChatModelOption>::new()),
                None,
                window,
                cx,
            )
        });
        let model_subscription = cx.subscribe_in(
            &model_select,
            window,
            |this: &mut NavicatMain,
             _,
             event: &SelectEvent<SearchableVec<AiChatModelOption>>,
             window,
             cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    let chat = &this.controller.state().ai_conversation;
                    this.ai_chat_request(
                        fluxdb_app::AiConversationCommand::SelectModel {
                            model_id: (!value.is_empty()).then(|| value.clone()),
                            expected_revision: chat.model_selection_revision,
                        },
                        window,
                        cx,
                    );
                }
            },
        );
        Self {
            open: false,
            loading: false,
            loaded: false,
            tab_id: None,
            context_tab: None,
            mode_menu_open: false,
            history: false,
            dirty: false,
            error: None,
            mode: fluxdb_storage::ai_platform::settings::PanelMode::Drawer,
            drawer: 460.,
            embedded: 420.,
            input,
            agent_select: cx.new(|cx| {
                SelectState::new(
                    SearchableVec::new(Vec::<AiChatModelOption>::new()),
                    None,
                    window,
                    cx,
                )
            }),
            agent_options: Vec::new(),
            model_select,
            _model_subscription: model_subscription,
            model_options: Vec::new(),
            reference_open: false,
            reference_index: 0,
            reference_scroll: gpui::ScrollHandle::new(),
            reference_chips_scroll: gpui::ScrollHandle::new(),
            composer_bounds: gpui::Bounds::default(),
            panel_height: px(0.),
            reference_height: px(0.),
            input_max_rows: 16,
            reference_query: None,
            reference_options: Vec::new(),
            reference_error: None,
            reference_loading: false,
            attachment_loading: false,
            reference_epoch: 0,
            reference_task: None,
            reference_errors: BTreeMap::new(),
            reference_no_match: false,
            _input_subscription: sub,
            scroll: gpui::ScrollHandle::new(),
            stream_view: None,
            stream: AiChatStream::default(),
            stream_reveal: None,
            pending: std::collections::VecDeque::new(),
            _io: None,
            deciding_approval: false,
            _pump: None,
            ui_actions: None,
            running: None,
            cancel: None,
            tool_progress: std::collections::BTreeMap::new(),
            runtime: None,
            _runtime_quit: cx.on_app_quit(|this, cx| {
                let runtime = this.ai_chat.runtime.take();
                if let Some(runtime) = &runtime {
                    runtime.request_shutdown();
                }
                cx.background_spawn(async move {
                    if let Some(mut runtime) = runtime {
                        if !runtime.shutdown(std::time::Duration::from_secs(2)) {
                            tracing::warn!("AI 任务未在退出期限内结束；重启时需恢复中断状态");
                        }
                    }
                })
            }),
            recovery_pending: true,
            recovery_failed: false,
            epoch: 0,
            pending_fix_prompt: None,
            pending_sql_edit: None,
            table_query_ran: false,
            table_page_bindings: std::collections::BTreeMap::new(),
            table_page_task: None,
            table_page_request: None,
            http_page_pending: None,
            #[cfg(test)]
            scripted_edit_sql: None,
            #[cfg(test)]
            scripted_table_query: None,
            follow_reply: true,
            new_reply: false,
            scripted_fixture: cfg!(debug_assertions)
                && std::env::var("FLUXDB_AI_E2E_SCRIPTED").is_ok_and(|v| v == "1"),
            scripted_stream_fixture: if cfg!(debug_assertions) {
                match std::env::var("FLUXDB_AI_E2E_STREAM").as_deref() {
                    Ok("fast") => AiChatStreamFixture::Fast,
                    Ok("burst") => AiChatStreamFixture::Burst,
                    Ok("error") => AiChatStreamFixture::Error,
                    _ => AiChatStreamFixture::Default,
                }
            } else {
                AiChatStreamFixture::Default
            },
            debug_open_pending: cfg!(debug_assertions)
                && std::env::var("FLUXDB_DEBUG_AI_CHAT").is_ok_and(|v| v == "1"),
        }
    }
    fn desired_width(&self) -> f64 {
        if self.mode == fluxdb_storage::ai_platform::settings::PanelMode::Drawer {
            self.drawer
        } else {
            self.embedded
        }
    }
    /// 当前展示会话是否在生成：UI 判忙只看本会话，不接受其它会话串扰。
    fn session_running(&self, session_id: Option<&str>) -> bool {
        self.running
            .as_ref()
            .is_some_and(|job| session_id == Some(job.session_id.as_str()))
    }
}
