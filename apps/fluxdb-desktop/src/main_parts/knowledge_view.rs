// 个人知识库界面：侧边栏、输入实体与后台任务接线。
//
// 业务状态全部在 AppState.knowledge；这里只维护 GPUI 输入实体并把编辑事件
// 转成 AppCommand。文档编辑与 SAG 检索视图分别在 knowledge_document_view.rs
// 和 knowledge_search_view.rs；Notebook 正文按 Markdown + ```sql 代码块编辑，
// SQL 块在后台执行，结果通过 FinishKnowledgeCell 回写。

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum KnowledgeDocViewMode {
    Source,
    Preview,
    #[default]
    Split,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KnowledgeFolderChoice {
    Root,
    Folder(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum KnowledgeSavePromptNext {
    OpenDocument(String),
    NewDocument {
        kind: KnowledgeDocumentKind,
        folder_id: Option<String>,
    },
}

#[derive(Clone)]
struct KnowledgeFolderMenu {
    position: gpui::Point<gpui::Pixels>,
    folder_id: String,
    submenu_open: bool,
}

#[derive(Clone)]
struct KnowledgeNewDocumentDraft {
    kind: KnowledgeDocumentKind,
    title_input: Entity<InputState>,
    folder_id: Option<String>,
    connection_id: Option<fluxdb_core::ConnectionId>,
}

#[derive(Clone)]
struct KnowledgeMoveFolderDraft {
    folder_id: String,
    target: Option<KnowledgeFolderChoice>,
}

#[derive(Clone, Debug, Default)]
struct KnowledgeSaveFolderPrompt {
    choice: Option<KnowledgeFolderChoice>,
    /// 首次保存完成后继续执行的界面动作。
    next: Option<KnowledgeSavePromptNext>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum KnowledgeSidebarView {
    #[default]
    All,
    BuiltinManual,
    Recent,
    Favorites,
    Sag,
    Search,
    Folder(String),
}

/// 编辑器停止输入后延迟刷新 Markdown 预览，避免每次按键触发整篇重解析。
const KNOWLEDGE_PREVIEW_DEBOUNCE: Duration = Duration::from_millis(120);

/// Markdown 预览缓存：持有源 `Arc<str>` 比较身份，正文未变时复用同一个 `SharedString`，
/// 让 TextView 跳过全文比较与重新解析。
struct MarkdownPreviewCache {
    source: Arc<str>,
    preview: SharedString,
}

/// Notebook 预览块：Markdown 与 SQL 正文一次转换后复用，避免每帧解析与分配。
enum KnowledgePreviewBlock {
    Markdown(SharedString),
    Sql {
        sql_index: usize,
        source: SharedString,
        fenced: SharedString,
    },
}

struct KnowledgePreviewBlocksCache {
    source: Arc<str>,
    blocks: Rc<Vec<KnowledgePreviewBlock>>,
}

struct KnowledgeContentStatsCache {
    source: Arc<str>,
    chars: usize,
    lines: usize,
}

/// 知识库正文派生数据缓存：全部按 `Arc<str>` 身份失效，避免每次重绘重新解析与分配。
struct KnowledgeContentCache {
    markdown_preview: Option<MarkdownPreviewCache>,
    notebook_preview_blocks: Option<KnowledgePreviewBlocksCache>,
    content_stats: Option<KnowledgeContentStatsCache>,
    /// Notebook 预览虚拟列表状态，正文变化时保留滚动锚点并重新测量改动块。
    notebook_list: ListState,
    /// 上次同步到虚拟列表的单元格状态版本；运行/结果变化后需重新测量 SQL 卡片高度。
    notebook_cells_revision: u64,
}

impl Default for KnowledgeContentCache {
    fn default() -> Self {
        Self {
            markdown_preview: None,
            notebook_preview_blocks: None,
            content_stats: None,
            notebook_list: ListState::new(0, ListAlignment::Top, px(400.)),
            notebook_cells_revision: 0,
        }
    }
}

impl KnowledgeContentCache {
    fn set_markdown_preview(&mut self, content: &Arc<str>) {
        self.markdown_preview = Some(MarkdownPreviewCache {
            source: content.clone(),
            preview: SharedString::from(content.clone()),
        });
    }

    /// 取用于渲染的预览源；`allow_refresh` 为 false（防抖等待中）时保留上一份内容。
    fn markdown_preview_source(&mut self, content: &Arc<str>, allow_refresh: bool) -> SharedString {
        let stale = self
            .markdown_preview
            .as_ref()
            .is_none_or(|cache| !Arc::ptr_eq(&cache.source, content));
        if stale && (self.markdown_preview.is_none() || allow_refresh) {
            self.set_markdown_preview(content);
        }
        self.markdown_preview
            .as_ref()
            .map(|cache| cache.preview.clone())
            .unwrap_or_default()
    }

    fn notebook_preview_blocks(
        &mut self,
        content: &Arc<str>,
        cells_revision: u64,
    ) -> Rc<Vec<KnowledgePreviewBlock>> {
        if let Some(cache) = &self.notebook_preview_blocks
            && Arc::ptr_eq(&cache.source, content)
        {
            if self.notebook_cells_revision != cells_revision {
                self.notebook_cells_revision = cells_revision;
                let count = self.notebook_list.item_count();
                if count > 0 {
                    self.notebook_list.remeasure_items(0..count);
                }
            }
            return cache.blocks.clone();
        }
        let mut sql_index = 0usize;
        let blocks = fluxdb_core::parse_knowledge_content_blocks(content)
            .into_iter()
            .map(|block| match block {
                fluxdb_core::KnowledgeContentBlock::Markdown(text) => {
                    KnowledgePreviewBlock::Markdown(SharedString::from(text))
                }
                fluxdb_core::KnowledgeContentBlock::Sql(source) => {
                    let fenced = knowledge_sql_code_fence(&source);
                    let index = sql_index;
                    sql_index += 1;
                    KnowledgePreviewBlock::Sql {
                        sql_index: index,
                        source: SharedString::from(source),
                        fenced: SharedString::from(fenced),
                    }
                }
            })
            .collect::<Vec<_>>();
        let blocks = Rc::new(blocks);
        self.notebook_cells_revision = cells_revision;
        let old_count = self.notebook_list.item_count();
        let new_count = blocks.len();
        if old_count == new_count {
            if new_count > 0 {
                self.notebook_list.remeasure_items(0..new_count);
            }
        } else {
            let anchor = self.notebook_list.logical_scroll_top();
            self.notebook_list.splice(0..old_count, new_count);
            if old_count > 0 && anchor.item_ix > 0 && new_count > 0 {
                let mut anchor = anchor;
                if anchor.item_ix >= new_count {
                    anchor.item_ix = new_count - 1;
                    anchor.offset_in_item = px(0.);
                }
                self.notebook_list.scroll_to(anchor);
            }
        }
        self.notebook_preview_blocks = Some(KnowledgePreviewBlocksCache {
            source: content.clone(),
            blocks: blocks.clone(),
        });
        blocks
    }

    fn content_stats(&mut self, content: &Arc<str>) -> (usize, usize) {
        if let Some(cache) = &self.content_stats
            && Arc::ptr_eq(&cache.source, content)
        {
            return (cache.chars, cache.lines);
        }
        let chars = content.chars().count();
        let lines = content.lines().count();
        self.content_stats = Some(KnowledgeContentStatsCache {
            source: content.clone(),
            chars,
            lines,
        });
        (chars, lines)
    }
}

type KnowledgeSearchDocsSizes = (usize, Rc<Vec<Size<Pixels>>>);

struct KnowledgeUi {
    title_input: Entity<InputState>,
    editor: Entity<TextareaState>,
    search_input: Entity<InputState>,
    sidebar_filter_input: Entity<InputState>,
    sidebar_filter: String,
    sidebar_view: KnowledgeSidebarView,
    /// 为 true 时主区显示文档列表；打开/新建文档后切回编辑器。
    show_list: bool,
    /// 已打开的文档页签（按打开顺序），文档正文仍只在 AppState 中保存一份。
    open_documents: Vec<String>,
    hovered_tab: Option<String>,
    tab_scroll: ScrollHandle,
    tab_scroll_active: Option<String>,
    /// 文档属性侧栏默认收起，由工具栏按钮切换。
    show_document_aside: bool,
    pending_delete: Option<String>,
    save_folder_prompt: Option<KnowledgeSaveFolderPrompt>,
    folder_menu: Option<KnowledgeFolderMenu>,
    new_document_modal: Option<KnowledgeNewDocumentDraft>,
    renaming_folder: Option<String>,
    move_folder_modal: Option<KnowledgeMoveFolderDraft>,
    pending_folder_delete: Option<String>,
    collapsed_folders: BTreeSet<String>,
    /// 当前拖拽悬停目标与落点位置（节点 id + Before/Inside/After）。
    drag_hover: Option<(String, KnowledgeDropPosition)>,
    creating_folder: bool,
    creating_folder_parent: Option<String>,
    folder_name: String,
    folder_name_input: Entity<InputState>,
    rename_folder_input: Entity<InputState>,
    doc_view_mode: KnowledgeDocViewMode,
    content_cache: KnowledgeContentCache,
    /// 知识库派生索引与筛选/侧栏行缓存，按 Arc 指针失效，避免每帧全表扫描。
    knowledge_index_cache: std::cell::RefCell<Option<KnowledgeIndexCache>>,
    knowledge_documents_cache: std::cell::RefCell<Option<KnowledgeDocumentListCache>>,
    knowledge_sidebar_rows_cache: std::cell::RefCell<Option<KnowledgeSidebarRowsCache>>,
    knowledge_sidebar_scroll: VirtualListScrollHandle,
    knowledge_list_scroll: VirtualListScrollHandle,
    knowledge_search_docs_scroll: VirtualListScrollHandle,
    knowledge_search_docs_sizes: std::cell::RefCell<Option<KnowledgeSearchDocsSizes>>,
    /// 后台导入进度弹框与任务状态；关闭弹框后任务仍在运行。
    import_run: Option<KnowledgeImportRunState>,
    import_dialog_open: bool,
    import_task: Option<Task<()>>,
    /// 每次知识库状态变化递增，用于让 Notebook 虚拟列表重测单元格卡片高度。
    notebook_cells_revision: u64,
    markdown_preview_debounce: Option<Task<()>>,
    markdown_preview_debounce_until: Option<Instant>,
    _title_subscription: Subscription,
    _editor_subscription: Subscription,
    _search_subscription: Subscription,
    _filter_subscription: Subscription,
    _folder_name_subscription: Subscription,
    _rename_folder_subscription: Subscription,
}

impl KnowledgeUi {
    fn new(window: &mut Window, cx: &mut Context<NavicatMain>) -> Self {
        let title_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.knowledge.title_placeholder"))
        });
        let title_subscription = cx.subscribe_in(
            &title_input,
            window,
            |this: &mut NavicatMain, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().to_string();
                    if this.controller.state().knowledge.draft_title != value {
                        this.dispatch(AppCommand::SetKnowledgeTitle { title: value }, cx);
                    }
                    cx.notify();
                }
            },
        );
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(20)
                .placeholder(tr("app.knowledge.content_placeholder"))
        });
        let editor_subscription = cx.subscribe_in(
            &editor,
            window,
            |this: &mut NavicatMain, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value();
                    if this.controller.state().knowledge.draft_content.as_ref() != value.as_str() {
                        this.dispatch(
                            AppCommand::SetKnowledgeContent {
                                content: value.into(),
                            },
                            cx,
                        );
                        this.schedule_knowledge_preview_refresh(cx);
                    }
                    cx.notify();
                }
            },
        );
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.knowledge.search_placeholder"))
        });
        let search_subscription = cx.subscribe_in(
            &search_input,
            window,
            |this: &mut NavicatMain, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().to_string();
                    if this.controller.state().knowledge.search_query != value {
                        this.dispatch(
                            AppCommand::SetKnowledgeMode {
                                mode: KnowledgeMode::Search,
                            },
                            cx,
                        );
                        this.dispatch(AppCommand::SetKnowledgeSearchQuery { query: value }, cx);
                    }
                    cx.notify();
                } else if matches!(event, InputEvent::PressEnter { .. }) {
                    this.start_knowledge_deep_search(cx);
                }
            },
        );
        let sidebar_filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.knowledge.sidebar.filter_placeholder"))
        });
        let filter_subscription = cx.subscribe_in(
            &sidebar_filter_input,
            window,
            |this: &mut NavicatMain, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.knowledge_ui.sidebar_filter = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        );
        let folder_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("app.knowledge.sidebar.new_folder_placeholder"))
        });
        let folder_name_subscription = cx.subscribe_in(
            &folder_name_input,
            window,
            |this: &mut NavicatMain, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.knowledge_ui.folder_name = input.read(cx).value().to_string();
                    cx.notify();
                } else if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_knowledge_folder(window, cx);
                }
            },
        );
        let rename_folder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("app.knowledge.folder.rename_placeholder"))
        });
        let rename_folder_subscription = cx.subscribe_in(
            &rename_folder_input,
            window,
            |this: &mut NavicatMain, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.confirm_knowledge_folder_rename(cx);
                    cx.notify();
                } else if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        );
        Self {
            title_input,
            editor,
            search_input,
            sidebar_filter_input,
            sidebar_filter: String::new(),
            sidebar_view: KnowledgeSidebarView::All,
            show_list: true,
            open_documents: Vec::new(),
            hovered_tab: None,
            tab_scroll: ScrollHandle::new(),
            tab_scroll_active: None,
            show_document_aside: false,
            pending_delete: None,
            save_folder_prompt: None,
            folder_menu: None,
            new_document_modal: None,
            renaming_folder: None,
            move_folder_modal: None,
            pending_folder_delete: None,
            collapsed_folders: BTreeSet::new(),
            drag_hover: None,
            creating_folder: false,
            creating_folder_parent: None,
            folder_name: String::new(),
            folder_name_input,
            rename_folder_input,
            doc_view_mode: KnowledgeDocViewMode::Split,
            content_cache: KnowledgeContentCache::default(),
            knowledge_index_cache: std::cell::RefCell::new(None),
            knowledge_documents_cache: std::cell::RefCell::new(None),
            knowledge_sidebar_rows_cache: std::cell::RefCell::new(None),
            knowledge_sidebar_scroll: VirtualListScrollHandle::new(),
            knowledge_list_scroll: VirtualListScrollHandle::new(),
            knowledge_search_docs_scroll: VirtualListScrollHandle::new(),
            knowledge_search_docs_sizes: std::cell::RefCell::new(None),
            import_run: None,
            import_dialog_open: false,
            import_task: None,
            notebook_cells_revision: 0,
            markdown_preview_debounce: None,
            markdown_preview_debounce_until: None,
            _title_subscription: title_subscription,
            _editor_subscription: editor_subscription,
            _search_subscription: search_subscription,
            _filter_subscription: filter_subscription,
            _folder_name_subscription: folder_name_subscription,
            _rename_folder_subscription: rename_folder_subscription,
        }
    }

    fn set_markdown_preview(&mut self, content: &Arc<str>) {
        self.content_cache.set_markdown_preview(content);
    }

    /// 取当前用于渲染的预览源；有防抖等待或源未变化时保留上一份 `SharedString`。
    fn markdown_preview_source(&mut self, content: &Arc<str>) -> SharedString {
        self.content_cache
            .markdown_preview_source(content, self.markdown_preview_debounce_until.is_none())
    }

    fn notebook_preview_blocks(
        &mut self,
        content: &Arc<str>,
        cells_revision: u64,
    ) -> Rc<Vec<KnowledgePreviewBlock>> {
        self.content_cache
            .notebook_preview_blocks(content, cells_revision)
    }

    fn notebook_preview_list(&self) -> ListState {
        self.content_cache.notebook_list.clone()
    }

    fn content_stats(&mut self, content: &Arc<str>) -> (usize, usize) {
        self.content_cache.content_stats(content)
    }
}

impl NavicatMain {
    /// 编辑停顿后再刷新预览；旧计时器由 `until` 校验丢弃。
    fn schedule_knowledge_preview_refresh(&mut self, cx: &mut Context<Self>) {
        let until = Instant::now() + KNOWLEDGE_PREVIEW_DEBOUNCE;
        self.knowledge_ui.markdown_preview_debounce_until = Some(until);
        self.knowledge_ui.markdown_preview_debounce = Some(cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(KNOWLEDGE_PREVIEW_DEBOUNCE)
                .await;
            let _ = view.update(cx, |this, cx| {
                if this.knowledge_ui.markdown_preview_debounce_until != Some(until) {
                    return;
                }
                this.knowledge_ui.markdown_preview_debounce_until = None;
                this.knowledge_ui.markdown_preview_debounce = None;
                let content = this.controller.state().knowledge.draft_content.clone();
                this.knowledge_ui.set_markdown_preview(&content);
                cx.notify();
            });
        }));
    }

    fn open_knowledge_module(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_connection_browser = true;
        self.home_sidebar_visible = false;
        self.home_sidebar_is_http = false;
        self.dispatch(AppCommand::OpenKnowledge, cx);
        self.sync_knowledge_inputs(window, cx);
        cx.notify();
    }

    /// 打开知识库并选中指定文档（工作台最近使用与检索命中共用）。
    fn open_knowledge_document(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 新文档尚未保存且未归属文件夹时，切换前先让用户选择保存位置，避免静默存到根级。
        let knowledge = &self.controller.state().knowledge;
        if knowledge.is_new
            && !knowledge.draft_folder_explicit
            && knowledge.selected_id.as_deref() != Some(id)
            && knowledge
                .document
                .as_ref()
                .is_some_and(|document| document.folder_id.is_none())
        {
            self.knowledge_ui.save_folder_prompt = Some(KnowledgeSaveFolderPrompt {
                choice: None,
                next: Some(KnowledgeSavePromptNext::OpenDocument(id.to_string())),
            });
            cx.notify();
            return;
        }
        let knowledge_active = matches!(
            self.controller.state().active_tab().map(|tab| &tab.kind),
            Some(TabKind::Knowledge(_))
        );
        if !knowledge_active {
            self.open_knowledge_module(window, cx);
        }
        self.dispatch(
            AppCommand::SelectKnowledgeDocument { id: id.to_string() },
            cx,
        );
        self.knowledge_ui.show_list = false;
        self.dispatch(
            AppCommand::SetKnowledgeMode {
                mode: KnowledgeMode::Document,
            },
            cx,
        );
        self.sync_knowledge_inputs(window, cx);
        cx.notify();
    }

    fn track_knowledge_document_tab(&mut self, id: &str) {
        if !self.knowledge_ui.open_documents.iter().any(|open| open == id) {
            self.knowledge_ui.open_documents.push(id.to_string());
        }
    }

    /// 移除文档页签并返回相邻页签，供关闭/删除后切换。
    fn remove_knowledge_document_tab(&mut self, id: &str) -> Option<String> {
        let index = self
            .knowledge_ui
            .open_documents
            .iter()
            .position(|open| open == id)?;
        self.knowledge_ui.open_documents.remove(index);
        if self.knowledge_ui.hovered_tab.as_deref() == Some(id) {
            self.knowledge_ui.hovered_tab = None;
        }
        self.knowledge_ui
            .open_documents
            .get(index)
            .or_else(|| {
                index
                    .checked_sub(1)
                    .and_then(|previous| self.knowledge_ui.open_documents.get(previous))
            })
            .cloned()
    }

    fn close_knowledge_document_tab(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let knowledge = &self.controller.state().knowledge;
        let active = knowledge.mode == KnowledgeMode::Document
            && !self.knowledge_ui.show_list
            && knowledge.selected_id.as_deref() == Some(id);
        let closing_new_draft =
            knowledge.is_new && knowledge.selected_id.as_deref() == Some(id);
        let next = self.remove_knowledge_document_tab(id);
        if closing_new_draft {
            self.dispatch(AppCommand::DiscardKnowledgeDraft, cx);
            if active {
                if let Some(next) = next {
                    self.open_knowledge_document(&next, window, cx);
                } else {
                    if matches!(self.knowledge_ui.sidebar_view, KnowledgeSidebarView::Search) {
                        self.knowledge_ui.sidebar_view = KnowledgeSidebarView::All;
                    }
                    self.knowledge_ui.show_list = true;
                    self.dispatch(
                        AppCommand::SetKnowledgeMode {
                            mode: KnowledgeMode::Document,
                        },
                        cx,
                    );
                    cx.notify();
                }
            } else {
                cx.notify();
            }
            return;
        }
        if !active {
            cx.notify();
            return;
        }
        if let Some(next) = next {
            self.open_knowledge_document(&next, window, cx);
            return;
        }
        if matches!(
            self.knowledge_ui.sidebar_view,
            KnowledgeSidebarView::Search
        ) {
            self.knowledge_ui.sidebar_view = KnowledgeSidebarView::All;
        }
        self.knowledge_ui.show_list = true;
        self.dispatch(
            AppCommand::SetKnowledgeMode {
                mode: KnowledgeMode::Document,
            },
            cx,
        );
        cx.notify();
    }

    fn request_save_knowledge_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let knowledge = &self.controller.state().knowledge;
        // 内置使用手册只读，不响应保存快捷键或命令。
        if knowledge.selected_id.as_deref() == Some(fluxdb_core::BUILTIN_USER_GUIDE_ID) {
            return;
        }
        let needs_folder = knowledge.is_new
            && !knowledge.draft_folder_explicit
            && knowledge.document.is_some()
            && knowledge
                .document
                .as_ref()
                .is_some_and(|document| document.folder_id.is_none());
        if needs_folder {
            self.knowledge_ui.save_folder_prompt = Some(KnowledgeSaveFolderPrompt::default());
            cx.notify();
            return;
        }
        self.save_knowledge_document(None, window, cx);
    }

    fn save_knowledge_document(
        &mut self,
        folder_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let event = self.dispatch(
            AppCommand::SaveKnowledgeDocument { folder_id },
            cx,
        );
        let saved = !matches!(event, AppEvent::Failed(_));
        if saved {
            self.show_message(
                tr("app.knowledge.message.saved").as_ref(),
                AppMessageKind::Success,
                cx,
            );
        } else {
            self.show_message(
                tr("app.knowledge.message.save_failed").as_ref(),
                AppMessageKind::Error,
                cx,
            );
        }
        self.sync_knowledge_inputs(window, cx);
        cx.notify();
        saved
    }

    fn cancel_knowledge_save_folder(&mut self, cx: &mut Context<Self>) {
        self.knowledge_ui.save_folder_prompt = None;
        cx.notify();
    }

    fn confirm_knowledge_save_folder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.knowledge_ui.save_folder_prompt.clone() else {
            return;
        };
        let Some(choice) = prompt.choice.clone() else {
            return;
        };
        let folder_id = match choice {
            KnowledgeFolderChoice::Root => None,
            KnowledgeFolderChoice::Folder(id) => Some(id),
        };
        if self.save_knowledge_document(folder_id, window, cx) {
            self.knowledge_ui.save_folder_prompt = None;
            match prompt.next {
                Some(KnowledgeSavePromptNext::OpenDocument(target)) => {
                    self.open_knowledge_document(&target, window, cx);
                }
                Some(KnowledgeSavePromptNext::NewDocument { kind, folder_id }) => {
                    self.open_knowledge_new_document_modal(kind, folder_id, window, cx);
                }
                None => {}
            }
        } else {
            self.knowledge_ui.save_folder_prompt = Some(prompt);
            cx.notify();
        }
    }

    fn request_knowledge_delete(&mut self, id: String, cx: &mut Context<Self>) {
        self.knowledge_ui.pending_delete = Some(id);
        cx.notify();
    }

    fn cancel_knowledge_delete(&mut self, cx: &mut Context<Self>) {
        self.knowledge_ui.pending_delete = None;
        cx.notify();
    }

    fn confirm_knowledge_delete(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.knowledge_ui.pending_delete.take() else {
            return;
        };
        let event = self.dispatch(
            AppCommand::DeleteKnowledgeDocument { id: id.clone() },
            cx,
        );
        if matches!(event, AppEvent::Failed(_)) {
            self.show_message(
                tr("app.knowledge.message.delete_failed").as_ref(),
                AppMessageKind::Error,
                cx,
            );
        } else {
            let next_tab = self.remove_knowledge_document_tab(&id);
            if let Some(next) = next_tab {
                self.open_knowledge_document(&next, window, cx);
            } else if self.controller.state().knowledge.selected_id.is_none() {
                if matches!(self.knowledge_ui.sidebar_view, KnowledgeSidebarView::Search) {
                    self.knowledge_ui.sidebar_view = KnowledgeSidebarView::All;
                }
                self.knowledge_ui.show_list = true;
                self.dispatch(
                    AppCommand::SetKnowledgeMode {
                        mode: KnowledgeMode::Document,
                    },
                    cx,
                );
            }
        }
        self.sync_knowledge_inputs(window, cx);
        cx.notify();
    }

    /// 把 AppState 中的草稿同步到输入实体；Markdown 与 Notebook 共用同一个源码编辑器。
    fn sync_knowledge_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (valid_ids, mode, selected_id, title, content, search) = {
            let knowledge = &self.controller.state().knowledge;
            let valid_ids = knowledge
                .documents
                .iter()
                .map(|document| document.id.as_str())
                .chain(knowledge.selected_id.iter().map(String::as_str))
                .chain(std::iter::once(fluxdb_core::BUILTIN_USER_GUIDE_ID))
                .collect::<BTreeSet<_>>();
            (
                valid_ids,
                knowledge.mode,
                knowledge.selected_id.clone(),
                knowledge.draft_title.clone(),
                knowledge.draft_content.clone(),
                knowledge.search_query.clone(),
            )
        };
        self.knowledge_ui
            .open_documents
            .retain(|id| valid_ids.contains(id.as_str()));
        let show_list = self.knowledge_ui.show_list;
        if mode == KnowledgeMode::Document
            && !show_list
            && let Some(id) = selected_id
        {
            self.track_knowledge_document_tab(&id);
        }
        if self.knowledge_ui.title_input.read(cx).value().as_ref() != title.as_str() {
            self.knowledge_ui
                .title_input
                .update(cx, |input, cx| input.set_value(title, window, cx));
        }
        if self.knowledge_ui.editor.read(cx).value().as_ref() != content.as_ref() {
            self.knowledge_ui.editor.update(cx, |editor, cx| {
                editor.set_value(content.clone(), window, cx)
            });
        }
        // 切换文档、保存等非逐键路径立即刷新预览，同时丢弃未触发的防抖计时器。
        self.knowledge_ui.markdown_preview_debounce_until = None;
        self.knowledge_ui.markdown_preview_debounce = None;
        self.knowledge_ui.set_markdown_preview(&content);
        if self.knowledge_ui.search_input.read(cx).value().as_ref() != search.as_str() {
            self.knowledge_ui
                .search_input
                .update(cx, |input, cx| input.set_value(search, window, cx));
        }
    }

    fn start_knowledge_cell_run(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(cell_id) = self
            .controller
            .state()
            .knowledge
            .cells
            .get(index)
            .map(|cell| cell.id.clone())
        else {
            return;
        };
        self.dispatch(AppCommand::BeginKnowledgeCellRun { index }, cx);
        let running = self
            .controller
            .state()
            .knowledge
            .cells
            .get(index)
            .is_some_and(|cell| cell.running);
        if !running {
            return;
        }
        let mut controller = self.controller.clone();
        cx.spawn(async move |view, cx| {
            let run_cell_id = cell_id.clone();
            let event = cx
                .background_spawn(async move {
                    controller.dispatch(AppCommand::RunKnowledgeCell {
                        cell_id: run_cell_id,
                    })
                })
                .await;
            let result = match event {
                AppEvent::KnowledgeCellFinished { result, .. } => result,
                AppEvent::Failed(error) => Err(error),
                _ => Err(UserFacingError {
                    title: tr("app.knowledge.message.run_failed").to_string(),
                    message: tr("app.knowledge.message.no_result").to_string(),
                    detail: None,
                    retryable: true,
                }),
            };
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    let event = this.controller.dispatch(
                        AppCommand::FinishKnowledgeCell {
                            cell_id: cell_id.clone(),
                            result,
                        },
                    );
                    this.apply_app_event(&event, cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// 触发带决策模型评分的深度检索；无可用模型时控制器同步回退本地 BM25。
    fn start_knowledge_deep_search(&mut self, cx: &mut Context<Self>) {
        self.dispatch(AppCommand::BeginKnowledgeSearch, cx);
        let knowledge = &self.controller.state().knowledge;
        if !knowledge.searching {
            cx.notify();
            return;
        }
        let generation = knowledge.search_generation;
        let query = knowledge.search_query.clone();
        let mut controller = self.controller.clone();
        cx.spawn(async move |view, cx| {
            let event = cx
                .background_spawn(async move {
                    controller.dispatch(AppCommand::RunKnowledgeSearch { query, generation })
                })
                .await;
            let result = match event {
                AppEvent::KnowledgeSearchFinished { generation: g, result } if g == generation => {
                    result
                }
                AppEvent::Failed(error) => Err(error),
                _ => Err(UserFacingError {
                    title: tr("app.knowledge.search.failed").to_string(),
                    message: tr("app.knowledge.message.no_result").to_string(),
                    detail: None,
                    retryable: true,
                }),
            };
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    let event = this.controller.dispatch(
                        AppCommand::FinishKnowledgeSearch {
                            generation,
                            result,
                        },
                    );
                    this.apply_app_event(&event, cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

fn knowledge_icon_for_document_kind(kind: KnowledgeDocumentKind) -> AppIcon {
    match kind {
        KnowledgeDocumentKind::Markdown => AppIcon::Text,
        KnowledgeDocumentKind::Notebook => AppIcon::FileSql,
    }
}

fn knowledge_kind_label(kind: KnowledgeDocumentKind) -> SharedString {
    match kind {
        KnowledgeDocumentKind::Markdown => tr("app.knowledge.kind.markdown"),
        KnowledgeDocumentKind::Notebook => tr("app.knowledge.kind.notebook"),
    }
}

fn knowledge_status_chip(
    label: impl Into<SharedString>,
    color: gpui::Rgba,
    colors: UiColors,
) -> Div {
    div()
        .h(px(19.))
        .px(px(6.))
        .rounded(px(4.))
        .border_1()
        .border_color(colors.border_soft)
        .bg(colors.panel_alt)
        .flex()
        .items_center()
        .gap(px(5.))
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(
            div()
                .text_size(ui_text_size(10.5))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(color)
                .child(label.into()),
        )
}

fn knowledge_aside_shell(
    title: impl Into<SharedString>,
    icon: AppIcon,
    colors: UiColors,
    body: Div,
) -> Div {
    div()
        .w(px(260.))
        .flex_none()
        .min_h(px(0.))
        .bg(colors.panel_bg)
        .border_l_1()
        .border_color(colors.border)
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(42.))
                .flex_none()
                .px(px(14.))
                .border_b_1()
                .border_color(colors.border_soft)
                .flex()
                .items_center()
                .gap_2()
                .child(app_icon(icon, 13., colors.warning))
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(title.into()),
                ),
        )
        .child(
            div()
                .id("knowledge-aside-body")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .p_3()
                .flex()
                .flex_col()
                .gap_3()
                .child(body),
        )
}

fn knowledge_aside_card(
    title: impl Into<SharedString>,
    icon: AppIcon,
    colors: UiColors,
    body: Div,
) -> Div {
    div()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.content_bg)
        .p(px(10.))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .mb_1()
                .child(app_icon(icon, 12., colors.muted))
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(title.into()),
                ),
        )
        .child(body)
}

fn knowledge_prop_row(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    colors: UiColors,
) -> Div {
    div()
        .py(px(3.))
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .flex_none()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(label.into()),
        )
        .child(
            div()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(12.))
                .text_color(colors.text)
                .child(value.into()),
        )
}

fn knowledge_boundary_note(text: impl Into<SharedString>, colors: UiColors) -> Div {
    div()
        .flex()
        .items_start()
        .gap_2()
        .text_size(ui_text_size(11.))
        .line_height(ui_text_size(16.))
        .text_color(colors.muted)
        .child(
            div()
                .flex_none()
                .pt(px(1.))
                .child(app_icon(AppIcon::Info, 12., colors.muted)),
        )
        .child(div().min_w(px(0.)).child(text.into()))
}

fn knowledge_content(
    state: &AppState,
    this: &mut NavicatMain,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> AnyElement {
    let tabs_row = knowledge_second_tabs(state, this, colors, cx);
    let body = if state.knowledge.mode == KnowledgeMode::Search {
        knowledge_search_view(state, this, colors, cx).into_any_element()
    } else {
        knowledge_document_view(state, this, window, colors, cx)
    };

    let mut root = div()
        .debug_selector(|| "knowledge-content".into())
        .size_full()
        .min_h(px(0.))
        .bg(colors.content_bg)
        .flex()
        .flex_col();
    if let Some(tabs_row) = tabs_row {
        root = root.child(tabs_row);
    }
    root.child(body).into_any_element()
}


#[cfg(test)]
mod knowledge_preview_cache_tests {
    use super::*;

    #[test]
    fn debounce_keeps_previous_markdown_preview_until_allowed() {
        let first: Arc<str> = "first line\n".repeat(8).into();
        let second: Arc<str> = "second line\n".repeat(8).into();
        let mut cache = KnowledgeContentCache::default();

        assert_eq!(cache.markdown_preview_source(&first, true).as_ref(), &*first);
        // 防抖等待中正文已变，仍返回上一份预览，TextView 不会逐键重解析。
        assert_eq!(
            cache.markdown_preview_source(&second, false).as_ref(),
            &*first
        );
        assert_eq!(
            cache.markdown_preview_source(&second, true).as_ref(),
            &*second
        );
    }

    #[test]
    fn notebook_blocks_and_stats_reuse_unchanged_content() {
        let first: Arc<str> = "note\n\n```sql\nselect 1\n```".into();
        let second: Arc<str> = "note\n\n```sql\nselect 2\n```".into();
        let mut cache = KnowledgeContentCache::default();

        let blocks = cache.notebook_preview_blocks(&first, 0);
        assert_eq!(blocks.len(), 2);
        assert_eq!(cache.notebook_list.item_count(), 2);
        assert!(Rc::ptr_eq(
            &blocks,
            &cache.notebook_preview_blocks(&first, 1)
        ));
        assert_eq!(cache.content_stats(&first), (25, 5));
        assert_eq!(cache.content_stats(&first), (25, 5));

        let next = cache.notebook_preview_blocks(&second, 1);
        assert!(!Rc::ptr_eq(&blocks, &next));
        assert_eq!(cache.notebook_list.item_count(), 2);
        assert_eq!(cache.content_stats(&second), (25, 5));

        let single: Arc<str> = "note only".into();
        assert_eq!(cache.notebook_preview_blocks(&single, 1).len(), 1);
        assert_eq!(cache.notebook_list.item_count(), 1);
    }
}
