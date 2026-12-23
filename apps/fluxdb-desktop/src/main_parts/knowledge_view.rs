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
    Recent,
    Favorites,
    Sag,
    Search,
    Folder(String),
}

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
                    let value = input.read(cx).value().to_string();
                    if this.controller.state().knowledge.draft_content != value {
                        this.dispatch(AppCommand::SetKnowledgeContent { content: value }, cx);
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
            _title_subscription: title_subscription,
            _editor_subscription: editor_subscription,
            _search_subscription: search_subscription,
            _filter_subscription: filter_subscription,
            _folder_name_subscription: folder_name_subscription,
            _rename_folder_subscription: rename_folder_subscription,
        }
    }
}

impl NavicatMain {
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
        let knowledge = self.controller.state().knowledge.clone();
        let valid_ids = knowledge
            .documents
            .iter()
            .map(|document| document.id.as_str())
            .chain(knowledge.selected_id.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        self.knowledge_ui
            .open_documents
            .retain(|id| valid_ids.contains(id.as_str()));
        if knowledge.mode == KnowledgeMode::Document
            && !self.knowledge_ui.show_list
            && let Some(id) = knowledge.selected_id.clone()
        {
            self.track_knowledge_document_tab(&id);
        }
        let title = knowledge.draft_title.clone();
        if self.knowledge_ui.title_input.read(cx).value() != title {
            self.knowledge_ui
                .title_input
                .update(cx, |input, cx| input.set_value(title, window, cx));
        }
        let content = knowledge.draft_content.clone();
        if self.knowledge_ui.editor.read(cx).value() != content {
            self.knowledge_ui
                .editor
                .update(cx, |editor, cx| editor.set_value(content, window, cx));
        }
        let search = knowledge.search_query.clone();
        if self.knowledge_ui.search_input.read(cx).value() != search {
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
