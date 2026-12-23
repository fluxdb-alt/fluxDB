// 知识库文件夹菜单与操作弹框：新建文档、子文件夹、重命名、移动、删除、导入导出入口。
//
// 菜单与弹框只维护 KnowledgeUi 的界面状态，持久化操作统一通过 AppCommand 交给控制器。

fn knowledge_folder_menu_row(
    id: &'static str,
    icon: AppIcon,
    label: impl Into<SharedString>,
    danger: bool,
    colors: UiColors,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .h(px(26.))
        .rounded(colors.radius)
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .text_size(ui_text_size(12.))
        .text_color(if danger { colors.danger } else { colors.text })
        .hover(move |style| style.bg(colors.hover))
        .child(app_icon_box(icon, 18., 13., colors.muted))
        .child(label.into())
}

fn knowledge_folder_context_menu(
    menu: KnowledgeFolderMenu,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let folder_id = menu.folder_id.clone();
    let mut panel = div()
        .debug_selector(|| "knowledge-folder-menu".into())
        .absolute()
        .top(menu.position.y)
        .left(menu.position.x)
        .w(px(204.))
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .occlude()
        .shadow(vec![box_shadow(
            px(0.),
            px(14.),
            px(30.),
            px(0.),
            hsla(0., 0., 0., 0.18),
        )])
        .p_1()
        .text_color(colors.text)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

    panel = panel.child(
        knowledge_folder_menu_row(
            "knowledge-folder-menu-new-document",
            AppIcon::Plus,
            tr("app.knowledge.folder_menu.new_document"),
            false,
            colors,
        )
        .child(div().flex_1())
        .child(div().text_color(colors.muted).child("›"))
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.knowledge_ui.folder_menu.as_mut()
                && !menu.submenu_open
            {
                menu.submenu_open = true;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                if let Some(menu) = this.knowledge_ui.folder_menu.as_mut() {
                    menu.submenu_open = true;
                }
                cx.stop_propagation();
                cx.notify();
            }),
        ),
    );

    let subfolder_id = folder_id.clone();
    panel = panel.child(
        knowledge_folder_menu_row(
            "knowledge-folder-menu-new-subfolder",
            AppIcon::FolderInput,
            tr("app.knowledge.folder_menu.new_subfolder"),
            false,
            colors,
        )
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.knowledge_ui.folder_menu.as_mut()
                && menu.submenu_open
            {
                menu.submenu_open = false;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.knowledge_ui.folder_menu = None;
                this.begin_knowledge_folder_create_in(Some(subfolder_id.clone()), window, cx);
                cx.stop_propagation();
            }),
        ),
    );

    let rename_id = folder_id.clone();
    panel = panel.child(
        knowledge_folder_menu_row(
            "knowledge-folder-menu-rename",
            AppIcon::Edit,
            tr("app.knowledge.folder_menu.rename"),
            false,
            colors,
        )
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.knowledge_ui.folder_menu.as_mut()
                && menu.submenu_open
            {
                menu.submenu_open = false;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.knowledge_ui.folder_menu = None;
                this.begin_knowledge_folder_rename(rename_id.clone(), window, cx);
                cx.stop_propagation();
            }),
        ),
    );

    let move_id = folder_id.clone();
    panel = panel.child(
        knowledge_folder_menu_row(
            "knowledge-folder-menu-move",
            AppIcon::FolderInput,
            tr("app.knowledge.folder_menu.move"),
            false,
            colors,
        )
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.knowledge_ui.folder_menu.as_mut()
                && menu.submenu_open
            {
                menu.submenu_open = false;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.knowledge_ui.folder_menu = None;
                this.open_knowledge_move_folder(move_id.clone(), cx);
                cx.stop_propagation();
            }),
        ),
    );

    let import_id = folder_id.clone();
    panel = panel.child(
        knowledge_folder_menu_row(
            "knowledge-folder-menu-import",
            AppIcon::FolderInput,
            tr("app.knowledge.folder_menu.import"),
            false,
            colors,
        )
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.knowledge_ui.folder_menu.as_mut()
                && menu.submenu_open
            {
                menu.submenu_open = false;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.knowledge_ui.folder_menu = None;
                this.import_knowledge_folder(Some(import_id.clone()), cx);
                cx.stop_propagation();
            }),
        ),
    );

    let export_id = folder_id.clone();
    panel = panel.child(
        knowledge_folder_menu_row(
            "knowledge-folder-menu-export",
            AppIcon::Save,
            tr("app.knowledge.folder_menu.export"),
            false,
            colors,
        )
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.knowledge_ui.folder_menu.as_mut()
                && menu.submenu_open
            {
                menu.submenu_open = false;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.knowledge_ui.folder_menu = None;
                this.export_knowledge_folder(export_id.clone(), cx);
                cx.stop_propagation();
            }),
        ),
    );

    panel = panel.child(div().h(px(1.)).mx_1().my_1().bg(colors.border_soft));

    panel = panel.child(
        knowledge_folder_menu_row(
            "knowledge-folder-menu-delete",
            AppIcon::Trash,
            tr("app.knowledge.folder_menu.delete"),
            true,
            colors,
        )
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.knowledge_ui.folder_menu.as_mut()
                && menu.submenu_open
            {
                menu.submenu_open = false;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.knowledge_ui.folder_menu = None;
                this.request_knowledge_folder_delete(folder_id.clone(), cx);
                cx.stop_propagation();
            }),
        ),
    );

    if menu.submenu_open {
        let markdown_folder = menu.folder_id.clone();
        let notebook_folder = menu.folder_id.clone();
        panel = panel.child(
            div()
                .debug_selector(|| "knowledge-folder-menu-new-document-submenu".into())
                .absolute()
                .left(px(204.))
                .top(px(4.))
                .w(px(176.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .occlude()
                .shadow(vec![box_shadow(
                    px(0.),
                    px(14.),
                    px(30.),
                    px(0.),
                    hsla(0., 0., 0., 0.18),
                )])
                .p_1()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    knowledge_folder_menu_row(
                        "knowledge-folder-menu-new-markdown",
                        AppIcon::BookOpen,
                        tr("app.knowledge.folder_menu.new_markdown"),
                        false,
                        colors,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.knowledge_ui.folder_menu = None;
                            this.open_knowledge_new_document_modal(
                                KnowledgeDocumentKind::Markdown,
                                Some(markdown_folder.clone()),
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    ),
                )
                .child(
                    knowledge_folder_menu_row(
                        "knowledge-folder-menu-new-notebook",
                        AppIcon::FileSql,
                        tr("app.knowledge.folder_menu.new_notebook"),
                        false,
                        colors,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.knowledge_ui.folder_menu = None;
                            this.open_knowledge_new_document_modal(
                                KnowledgeDocumentKind::Notebook,
                                Some(notebook_folder.clone()),
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    ),
                ),
        );
    }

    panel
}

impl NavicatMain {
    fn current_knowledge_folder_id(&self) -> Option<String> {
        match &self.knowledge_ui.sidebar_view {
            KnowledgeSidebarView::Folder(folder_id) => Some(folder_id.clone()),
            _ => None,
        }
    }

    /// 打开新建文档弹框：选择文件类型、名称与保存路径。
    fn open_knowledge_new_document_modal(
        &mut self,
        kind: KnowledgeDocumentKind,
        folder_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let knowledge = &self.controller.state().knowledge;
        if knowledge.is_new
            && !knowledge.draft_folder_explicit
            && knowledge
                .document
                .as_ref()
                .is_some_and(|document| document.folder_id.is_none())
        {
            self.knowledge_ui.save_folder_prompt = Some(KnowledgeSaveFolderPrompt {
                choice: None,
                next: Some(KnowledgeSavePromptNext::NewDocument { kind, folder_id }),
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
        let folder_id = folder_id.or_else(|| self.current_knowledge_folder_id());
        let default_title = Self::knowledge_default_document_title(kind);
        let title_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("app.knowledge.new_document.name_placeholder"))
        });
        title_input.update(cx, |input, cx| {
            input.set_value(default_title, window, cx);
        });
        title_input.update(cx, |input, cx| input.focus(window, cx));
        self.knowledge_ui.new_document_modal = Some(KnowledgeNewDocumentDraft {
            kind,
            title_input,
            folder_id,
            connection_id: None,
        });
        cx.notify();
    }

    fn knowledge_default_document_title(kind: KnowledgeDocumentKind) -> SharedString {
        match kind {
            KnowledgeDocumentKind::Markdown => tr("app.knowledge.new_document.default_markdown"),
            KnowledgeDocumentKind::Notebook => tr("app.knowledge.new_document.default_notebook"),
        }
    }

    fn set_knowledge_new_document_kind(
        &mut self,
        kind: KnowledgeDocumentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.knowledge_ui.new_document_modal.as_mut() else {
            return;
        };
        if draft.kind == kind {
            return;
        }
        let old_default = Self::knowledge_default_document_title(draft.kind).to_string();
        let new_default = Self::knowledge_default_document_title(kind);
        let current = draft.title_input.read(cx).value().to_string();
        draft.kind = kind;
        if current.trim().is_empty() || current == old_default {
            draft.title_input.update(cx, |input, cx| {
                input.set_value(new_default, window, cx);
            });
        }
        cx.notify();
    }

    fn cancel_knowledge_new_document(&mut self, cx: &mut Context<Self>) {
        self.knowledge_ui.new_document_modal = None;
        cx.notify();
    }

    fn confirm_knowledge_new_document(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.knowledge_ui.new_document_modal.take() else {
            return;
        };
        if draft.kind == KnowledgeDocumentKind::Notebook && draft.connection_id.is_none() {
            self.knowledge_ui.new_document_modal = Some(draft);
            return;
        }
        let title = draft.title_input.read(cx).value().trim().to_string();
        let title = (!title.is_empty()).then_some(title);
        self.create_knowledge_document_with(
            draft.kind,
            title,
            draft.folder_id,
            draft.connection_id,
            window,
            cx,
        );
    }

    /// 统一的新建入口：打开弹框选择文件类型、名称与保存路径。
    fn create_knowledge_document(
        &mut self,
        kind: KnowledgeDocumentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_knowledge_new_document_modal(kind, None, window, cx);
    }

    /// 实际创建内存草稿；新建弹框确认后调用。
    fn create_knowledge_document_with(
        &mut self,
        kind: KnowledgeDocumentKind,
        title: Option<String>,
        folder_id: Option<String>,
        connection_id: Option<fluxdb_core::ConnectionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let knowledge_active = matches!(
            self.controller.state().active_tab().map(|tab| &tab.kind),
            Some(TabKind::Knowledge(_))
        );
        if !knowledge_active {
            self.open_knowledge_module(window, cx);
        }
        let event = self.dispatch(
            AppCommand::CreateKnowledgeDocument {
                kind,
                folder_id,
                title,
            },
            cx,
        );
        if kind == KnowledgeDocumentKind::Notebook
            && !matches!(event, AppEvent::Failed(_))
            && let Some(connection_id) = connection_id
        {
            self.dispatch(
                AppCommand::SetKnowledgeNotebookConnection {
                    connection_id: Some(connection_id),
                },
                cx,
            );
        }
        self.knowledge_ui.show_list = false;
        self.sync_knowledge_inputs(window, cx);
        cx.notify();
    }

    fn begin_knowledge_folder_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.current_knowledge_folder_id();
        self.begin_knowledge_folder_create_in(parent, window, cx);
    }

    fn begin_knowledge_folder_create_in(
        &mut self,
        parent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(parent) = &parent {
            self.knowledge_ui.collapsed_folders.remove(parent);
        }
        self.knowledge_ui.creating_folder = true;
        self.knowledge_ui.creating_folder_parent = parent;
        self.knowledge_ui.sidebar_filter.clear();
        self.knowledge_ui
            .sidebar_filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.knowledge_ui.folder_name.clear();
        self.knowledge_ui
            .folder_name_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.knowledge_ui
            .folder_name_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn cancel_knowledge_folder_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.knowledge_ui.creating_folder = false;
        self.knowledge_ui.creating_folder_parent = None;
        self.knowledge_ui.folder_name.clear();
        self.knowledge_ui
            .folder_name_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn submit_knowledge_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.knowledge_ui.creating_folder {
            return;
        }
        let name = self.knowledge_ui.folder_name.trim().to_string();
        let name = if name.is_empty() {
            tr("app.knowledge.sidebar.new_folder_default").to_string()
        } else {
            name
        };
        let parent_id = self.knowledge_ui.creating_folder_parent.clone();
        self.dispatch(
            AppCommand::CreateKnowledgeFolder { parent_id, name },
            cx,
        );
        self.cancel_knowledge_folder_create(window, cx);
    }

    fn begin_knowledge_folder_rename(
        &mut self,
        folder_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self
            .controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.id == folder_id)
            .cloned()
        else {
            return;
        };
        if self.knowledge_ui.creating_folder {
            self.cancel_knowledge_folder_create(window, cx);
        }
        self.knowledge_ui.sidebar_filter.clear();
        self.knowledge_ui
            .sidebar_filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.knowledge_ui.renaming_folder = Some(folder_id);
        self.knowledge_ui.rename_folder_input.update(cx, |input, cx| {
            input.set_value(folder.name, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_knowledge_folder_rename(&mut self, cx: &mut Context<Self>) {
        self.knowledge_ui.renaming_folder = None;
        cx.notify();
    }

    /// 提交内联重命名；空名或未改动视为取消。
    fn confirm_knowledge_folder_rename(&mut self, cx: &mut Context<Self>) {
        let Some(folder_id) = self.knowledge_ui.renaming_folder.clone() else {
            return;
        };
        let Some(folder) = self
            .controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.id == folder_id)
            .cloned()
        else {
            self.knowledge_ui.renaming_folder = None;
            cx.notify();
            return;
        };
        let name = self
            .knowledge_ui
            .rename_folder_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if name.is_empty() || name == folder.name {
            self.knowledge_ui.renaming_folder = None;
            cx.notify();
            return;
        }
        let event = self.dispatch(
            AppCommand::RenameKnowledgeFolder {
                id: folder_id,
                name,
            },
            cx,
        );
        if matches!(event, AppEvent::Failed(_)) {
            self.show_message(
                tr("app.knowledge.message.folder_rename_failed").as_ref(),
                AppMessageKind::Error,
                cx,
            );
            cx.notify();
            return;
        }
        self.knowledge_ui.renaming_folder = None;
        cx.notify();
    }

    fn open_knowledge_move_folder(&mut self, folder_id: String, cx: &mut Context<Self>) {
        let Some(folder) = self
            .controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.id == folder_id)
            .cloned()
        else {
            return;
        };
        let target = Some(match folder.parent_id {
            Some(parent_id) => KnowledgeFolderChoice::Folder(parent_id),
            None => KnowledgeFolderChoice::Root,
        });
        self.knowledge_ui.move_folder_modal = Some(KnowledgeMoveFolderDraft {
            folder_id,
            target,
        });
        cx.notify();
    }

    fn cancel_knowledge_move_folder(&mut self, cx: &mut Context<Self>) {
        self.knowledge_ui.move_folder_modal = None;
        cx.notify();
    }

    fn confirm_knowledge_move_folder(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.knowledge_ui.move_folder_modal.clone() else {
            return;
        };
        let Some(choice) = draft.target.clone() else {
            return;
        };
        let parent_id = match choice {
            KnowledgeFolderChoice::Root => None,
            KnowledgeFolderChoice::Folder(id) => Some(id),
        };
        let event = self.dispatch(
            AppCommand::MoveKnowledgeFolder {
                id: draft.folder_id,
                parent_id,
            },
            cx,
        );
        if matches!(event, AppEvent::Failed(_)) {
            self.show_message(
                tr("app.knowledge.message.folder_move_failed").as_ref(),
                AppMessageKind::Error,
                cx,
            );
        } else {
            self.knowledge_ui.move_folder_modal = None;
        }
        cx.notify();
    }

    fn request_knowledge_folder_delete(&mut self, folder_id: String, cx: &mut Context<Self>) {
        self.knowledge_ui.pending_folder_delete = Some(folder_id);
        cx.notify();
    }

    fn cancel_knowledge_folder_delete(&mut self, cx: &mut Context<Self>) {
        self.knowledge_ui.pending_folder_delete = None;
        cx.notify();
    }

    fn confirm_knowledge_folder_delete(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.knowledge_ui.pending_folder_delete.take() else {
            return;
        };
        let event = self.dispatch(AppCommand::DeleteKnowledgeFolder { id }, cx);
        if matches!(event, AppEvent::Failed(_)) {
            self.show_message(
                tr("app.knowledge.message.folder_delete_failed").as_ref(),
                AppMessageKind::Error,
                cx,
            );
        } else {
            if let KnowledgeSidebarView::Folder(folder_id) = &self.knowledge_ui.sidebar_view
                && !self
                    .controller
                    .state()
                    .knowledge
                    .folders
                    .iter()
                    .any(|folder| &folder.id == folder_id)
            {
                self.knowledge_ui.sidebar_view = KnowledgeSidebarView::All;
            }
            if self.controller.state().knowledge.document.is_none() {
                self.knowledge_ui.show_list = true;
                self.dispatch(
                    AppCommand::SetKnowledgeMode {
                        mode: KnowledgeMode::Document,
                    },
                    cx,
                );
            }
            self.sync_knowledge_inputs(window, cx);
        }
        cx.notify();
    }

    fn import_knowledge_folder(
        &mut self,
        folder_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr("app.knowledge.import.choose_files")),
        });
        self._file_picker_task = Some(cx.spawn(async move |view, cx| {
            let result = receiver.await;
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| match result {
                    Ok(Ok(Some(paths))) if !paths.is_empty() => {
                        let paths = paths
                            .into_iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>();
                        let before = this.controller.state().knowledge.documents.len();
                        let event = this.dispatch(
                            AppCommand::ImportKnowledgeDocuments { folder_id, paths },
                            cx,
                        );
                        if let AppEvent::Failed(error) = event {
                            this.show_message(
                                tr("app.knowledge.import.failed")
                                    .replace("%{error}", &error.message),
                                AppMessageKind::Error,
                                cx,
                            );
                        } else if this.controller.state().knowledge.documents.len() <= before {
                            this.show_message(
                                tr("app.knowledge.import.empty").as_ref(),
                                AppMessageKind::Warning,
                                cx,
                            );
                        } else {
                            this.show_message(
                                tr("app.knowledge.message.imported").as_ref(),
                                AppMessageKind::Success,
                                cx,
                            );
                        }
                        cx.notify();
                    }
                    Ok(Ok(None)) | Ok(Ok(Some(_))) => {}
                    Ok(Err(error)) => {
                        this.show_message(
                            tr("app.knowledge.import.failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.show_message(
                            tr("app.knowledge.import.failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                });
            });
        }));
    }

    fn export_knowledge_folder(&mut self, folder_id: String, cx: &mut Context<Self>) {
        let name = self
            .controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.id == folder_id)
            .map(|folder| folder.name.clone())
            .unwrap_or_else(|| "knowledge".to_string());
        let suggested = format!("{}.zip", safe_data_export_filename_segment(&name));
        let receiver =
            cx.prompt_for_new_path(&default_data_export_directory(), Some(&suggested));
        self._file_picker_task = Some(cx.spawn(async move |view, cx| {
            let result = receiver.await;
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| match result {
                    Ok(Ok(Some(path))) => {
                        let event = this.dispatch(
                            AppCommand::ExportKnowledgeFolder {
                                folder_id,
                                path: path.display().to_string(),
                            },
                            cx,
                        );
                        match event {
                            AppEvent::Failed(error) => {
                                this.show_message(
                                    tr("app.knowledge.export.failed")
                                        .replace("%{error}", &error.message),
                                    AppMessageKind::Error,
                                    cx,
                                );
                            }
                            _ => {
                                this.show_message(
                                    tr("app.knowledge.export.exported")
                                        .replace("%{path}", &path.display().to_string()),
                                    AppMessageKind::Success,
                                    cx,
                                );
                            }
                        }
                        cx.notify();
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => {
                        this.show_message(
                            tr("app.knowledge.export.failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.show_message(
                            tr("app.knowledge.export.failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                });
            });
        }));
    }

}
