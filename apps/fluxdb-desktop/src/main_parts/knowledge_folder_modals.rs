// 知识库文件夹操作弹框：新建文档（类型/文件名/保存路径）、重命名、移动、删除确认。
//
// 弹框只修改 KnowledgeUi 的挂起草稿，确认后通过 NavicatMain 方法下发 AppCommand。

fn knowledge_modal_panel_style(panel: Div, focus_handle: &FocusHandle, colors: UiColors) -> Div {
    panel
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .shadow(vec![box_shadow(
            px(0.),
            px(18.),
            px(42.),
            px(0.),
            hsla(0., 0., 0., if colors.is_dark { 0.42 } else { 0.18 }),
        )])
        .overflow_hidden()
        .text_color(colors.text)
        .track_focus(focus_handle)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn knowledge_modal_title_row(
    title: SharedString,
    close_selector: &'static str,
    close: impl Fn(&mut NavicatMain, &mut Context<NavicatMain>) + 'static,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let close_key = agent_surface::register_surface_button(
        close_selector,
        tr("app.common.close"),
        true,
        move |this, _window, cx| close(this, cx),
        cx,
    );
    div()
        .px_5()
        .pt_4()
        .pb_3()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(ui_text_size(17.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .id(close_selector)
                .debug_selector(move || close_selector.to_string())
                .size(px(28.))
                .rounded(colors.radius)
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .hover(move |style| style.bg(colors.hover))
                .child(app_icon(AppIcon::Close, 15., colors.muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.run_surface_handler(&close_key, &serde_json::Value::Null, window, cx);
                        cx.stop_propagation();
                    }),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn knowledge_modal_footer(
    cancel_selector: &'static str,
    confirm_selector: &'static str,
    confirm_label: SharedString,
    confirm_primary: bool,
    can_confirm: bool,
    cancel: impl Fn(&mut NavicatMain, &mut Context<NavicatMain>) + 'static,
    confirm: impl Fn(&mut NavicatMain, &mut Window, &mut Context<NavicatMain>) + 'static,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let confirm_button = Button::new(confirm_selector)
        .debug_selector(move || confirm_selector.to_string())
        .label(confirm_label)
        .when(confirm_primary, |button| button.primary())
        .when(!confirm_primary, |button| button.danger())
        .disabled(!can_confirm)
        .w(px(96.))
        .on_click(cx.listener(move |this, _, window, cx| {
            confirm(this, window, cx);
            cx.stop_propagation();
        }));
    div()
        .h(px(58.))
        .px_5()
        .border_t_1()
        .border_color(colors.border_soft)
        .flex()
        .items_center()
        .justify_end()
        .gap_2()
        .child(
            agent_surface::surface_button(
                cancel_selector,
                tr("app.common.cancel"),
                move |this, _window, cx| cancel(this, cx),
                cx,
            )
            .debug_selector(move || cancel_selector.to_string())
            .w(px(78.)),
        )
        .child(confirm_button)
}

fn knowledge_modal_folder_rows(
    folders: &[fluxdb_core::KnowledgeFolder],
    selected: Option<&KnowledgeFolderChoice>,
    exclude: Option<&BTreeSet<String>>,
    prefix: &'static str,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
    on_select: impl Fn(&mut NavicatMain, KnowledgeFolderChoice) + Clone + 'static,
) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    rows.push(
        knowledge_modal_folder_row(
            format!("{prefix}-root"),
            tr("app.knowledge.folder.root"),
            0.,
            AppIcon::List,
            matches!(selected, Some(KnowledgeFolderChoice::Root)),
            colors,
            cx,
            KnowledgeFolderChoice::Root,
            on_select.clone(),
        )
        .into_any_element(),
    );
    for folder in folders {
        if exclude.is_some_and(|ids| ids.contains(&folder.id)) {
            continue;
        }
        let depth = knowledge_folder_depth(folders, &folder.id);
        rows.push(
            knowledge_modal_folder_row(
                format!("{prefix}-{}", folder.id),
                SharedString::from(folder.name.clone()),
                depth as f32 * 14.,
                AppIcon::Folder,
                matches!(
                    selected,
                    Some(KnowledgeFolderChoice::Folder(id)) if id == &folder.id
                ),
                colors,
                cx,
                KnowledgeFolderChoice::Folder(folder.id.clone()),
                on_select.clone(),
            )
            .into_any_element(),
        );
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn knowledge_modal_folder_row(
    id: String,
    label: impl Into<SharedString>,
    indent: f32,
    icon: AppIcon,
    selected: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
    choice: KnowledgeFolderChoice,
    on_select: impl Fn(&mut NavicatMain, KnowledgeFolderChoice) + 'static,
) -> Stateful<Div> {
    let debug_id = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || debug_id.clone())
        .h(px(30.))
        .pl(px(8. + indent))
        .pr_2()
        .rounded(colors.radius)
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .when(selected, |this| this.bg(colors.tree_selected))
        .hover(move |style| style.bg(colors.hover))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_select(this, choice.clone());
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(
            div()
                .w(px(16.))
                .flex_none()
                .flex()
                .justify_center()
                .child(app_icon(
                    icon,
                    13.,
                    if selected { colors.warning } else { colors.muted },
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(12.5))
                .text_color(colors.text)
                .child(label.into()),
        )
        .when(selected, |this| {
            this.child(app_icon(AppIcon::Check, 13., colors.warning))
        })
}

fn knowledge_new_document_modal(
    state: &AppState,
    draft: KnowledgeNewDocumentDraft,
    focus_handle: FocusHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let selected_folder = draft.folder_id.as_deref();
    let selected_choice = Some(match selected_folder {
        Some(id) => KnowledgeFolderChoice::Folder(id.to_string()),
        None => KnowledgeFolderChoice::Root,
    });
    let kind_button = |kind: KnowledgeDocumentKind,
                       label: SharedString,
                       selector: &'static str,
                       selected: bool,
                       colors: UiColors,
                       cx: &mut Context<NavicatMain>| {
        div()
            .id(selector)
            .debug_selector(move || selector.to_string())
            .flex_1()
            .h(px(32.))
            .rounded(colors.radius)
            .border_1()
            .border_color(if selected { colors.warning } else { colors.border })
            .bg(if selected {
                colors.warning.opacity(0.12)
            } else {
                colors.panel_alt
            })
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .cursor_pointer()
            .text_size(ui_text_size(12.5))
            .text_color(if selected { colors.text } else { colors.muted })
            .hover(move |style| style.bg(colors.hover))
            .child(app_icon(
                knowledge_icon_for_document_kind(kind),
                14.,
                if selected { colors.warning } else { colors.muted },
            ))
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.set_knowledge_new_document_kind(kind, window, cx);
                    cx.stop_propagation();
                }),
            )
    };
    let mut rows = div()
        .id("knowledge-new-document-path-list")
        .max_h(px(200.))
        .overflow_y_scroll()
        .p(px(4.))
        .flex()
        .flex_col()
        .gap(px(2.));
    for row in knowledge_modal_folder_rows(
        &state.knowledge.folders,
        selected_choice.as_ref(),
        None,
        "knowledge-new-document-path",
        colors,
        cx,
        |this, choice| {
            if let Some(draft) = this.knowledge_ui.new_document_modal.as_mut() {
                draft.folder_id = match choice {
                    KnowledgeFolderChoice::Root => None,
                    KnowledgeFolderChoice::Folder(id) => Some(id),
                };
            }
        },
    ) {
        rows = rows.child(row);
    }
    let is_notebook = draft.kind == KnowledgeDocumentKind::Notebook;
    let selected_connection = draft.connection_id;
    let mut connection_rows = div()
        .id("knowledge-new-document-connection-list")
        .max_h(px(140.))
        .overflow_y_scroll()
        .p(px(4.))
        .flex()
        .flex_col()
        .gap(px(2.));
    if state.connections.is_empty() {
        connection_rows = connection_rows.child(
            div()
                .px_2()
                .py_2()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.knowledge.notebook.no_connection")),
        );
    } else {
        for connection in &state.connections {
            let connection_id = connection.config.id;
            let selected = selected_connection == Some(connection_id);
            let debug_id = connection_id;
            connection_rows = connection_rows.child(
                div()
                    .id(SharedString::from(format!(
                        "knowledge-new-document-connection-{}",
                        connection_id.0
                    )))
                    .debug_selector(move || {
                        format!("knowledge-new-document-connection-{}", debug_id.0)
                    })
                    .h(px(30.))
                    .px_2()
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .when(selected, |this| this.bg(colors.tree_selected))
                    .hover(move |style| style.bg(colors.hover))
                    .child(app_icon(
                        AppIcon::Database,
                        13.,
                        if selected { colors.warning } else { colors.muted },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(ui_text_size(12.5))
                            .text_color(colors.text)
                            .child(connection.config.name.clone()),
                    )
                    .when(selected, |this| {
                        this.child(app_icon(AppIcon::Check, 13., colors.warning))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(draft) = this.knowledge_ui.new_document_modal.as_mut() {
                                draft.connection_id = Some(connection_id);
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            );
        }
    }
    let can_confirm = !is_notebook || selected_connection.is_some();
    let title_field = agent_surface::surface_input(
        "knowledge-new-document-title-input",
        tr("app.knowledge.new_document.name"),
        draft.title_input.clone(),
        true,
        512,
        |_this, _text, _window, cx| cx.notify(),
        cx,
    );
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(knowledge_modal_backdrop(colors))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.cancel_knowledge_new_document(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            knowledge_modal_panel_style(div().w(px(460.)), &focus_handle, colors)
                .key_context("KnowledgeNewDocumentModal")
                .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
                    this.cancel_knowledge_new_document(cx);
                    cx.stop_propagation();
                }))
                .on_action(cx.listener(|this, _: &DeleteConnectionShortcut, window, cx| {
                    this.confirm_knowledge_new_document(window, cx);
                    cx.stop_propagation();
                }))
                .child(knowledge_modal_title_row(
                    tr("app.knowledge.new_document.title"),
                    "knowledge-new-document-close",
                    |this, cx| this.cancel_knowledge_new_document(cx),
                    colors,
                    cx,
                ))
                .child(
                    div()
                        .px_5()
                        .pb_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.muted)
                                        .child(tr("app.knowledge.new_document.type")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(kind_button(
                                            KnowledgeDocumentKind::Markdown,
                                            tr("app.knowledge.kind.markdown"),
                                            "knowledge-new-document-type-markdown",
                                            draft.kind == KnowledgeDocumentKind::Markdown,
                                            colors,
                                            cx,
                                        ))
                                        .child(kind_button(
                                            KnowledgeDocumentKind::Notebook,
                                            tr("app.knowledge.new_document.type_notebook"),
                                            "knowledge-new-document-type-notebook",
                                            draft.kind == KnowledgeDocumentKind::Notebook,
                                            colors,
                                            cx,
                                        )),
                                ),
                        )
                        .when(is_notebook, |this| {
                            this.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_size(ui_text_size(12.))
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(colors.muted)
                                                    .child(
                                                        tr("app.knowledge.new_document.connection"),
                                                    ),
                                            )
                                            .when(
                                                selected_connection.is_none()
                                                    && !state.connections.is_empty(),
                                                |this| {
                                                    this.child(
                                                        div()
                                                            .text_size(ui_text_size(11.))
                                                            .text_color(colors.warning)
                                                            .child(
                                                                tr("app.knowledge.new_document.connection_hint"),
                                                            ),
                                                    )
                                                },
                                            ),
                                    )
                                    .child(
                                        div()
                                            .rounded(colors.radius_lg)
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.content_bg)
                                            .overflow_hidden()
                                            .child(connection_rows),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.muted)
                                        .child(tr("app.knowledge.new_document.name")),
                                )
                                .child(
                                    div()
                                        .h(px(34.))
                                        .px_3()
                                        .rounded(colors.radius_lg)
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.input_bg)
                                        .flex()
                                        .items_center()
                                        .child(
                                            title_field
                                                .appearance(false)
                                                .focus_bordered(false)
                                                .w_full()
                                                .h_full()
                                                .text_size(ui_text_size(13.)),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.muted)
                                        .child(tr("app.knowledge.new_document.path")),
                                )
                                .child(
                                    div()
                                        .rounded(colors.radius_lg)
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.content_bg)
                                        .overflow_hidden()
                                        .child(rows),
                                ),
                        ),
                )
                .child(knowledge_modal_footer(
                    "knowledge-new-document-cancel",
                    "knowledge-new-document-confirm",
                    tr("app.knowledge.new_document.confirm"),
                    true,
                    can_confirm,
                    |this, cx| this.cancel_knowledge_new_document(cx),
                    |this, window, cx| this.confirm_knowledge_new_document(window, cx),
                    colors,
                    cx,
                )),
        )
}

fn knowledge_move_folder_modal(
    state: &AppState,
    draft: KnowledgeMoveFolderDraft,
    focus_handle: FocusHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let descendants = knowledge_folder_descendants(&state.knowledge.folders, &draft.folder_id);
    let mut rows = div()
        .id("knowledge-move-folder-list")
        .max_h(px(240.))
        .overflow_y_scroll()
        .p(px(4.))
        .flex()
        .flex_col()
        .gap(px(2.));
    for row in knowledge_modal_folder_rows(
        &state.knowledge.folders,
        draft.target.as_ref(),
        Some(&descendants),
        "knowledge-move-folder",
        colors,
        cx,
        |this, choice| {
            if let Some(draft) = this.knowledge_ui.move_folder_modal.as_mut() {
                draft.target = Some(choice);
            }
        },
    ) {
        rows = rows.child(row);
    }
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(knowledge_modal_backdrop(colors))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.cancel_knowledge_move_folder(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            knowledge_modal_panel_style(div().w(px(460.)), &focus_handle, colors)
                .key_context("KnowledgeMoveFolderModal")
                .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
                    this.cancel_knowledge_move_folder(cx);
                    cx.stop_propagation();
                }))
                .on_action(cx.listener(|this, _: &DeleteConnectionShortcut, _, cx| {
                    this.confirm_knowledge_move_folder(cx);
                    cx.stop_propagation();
                }))
                .child(knowledge_modal_title_row(
                    tr("app.knowledge.folder.move_title"),
                    "knowledge-move-folder-close",
                    |this, cx| this.cancel_knowledge_move_folder(cx),
                    colors,
                    cx,
                ))
                .child(
                    div()
                        .px_5()
                        .pb_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(ui_text_size(12.5))
                                .text_color(colors.muted)
                                .child(tr("app.knowledge.folder.move_description")),
                        )
                        .child(
                            div()
                                .rounded(colors.radius_lg)
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.content_bg)
                                .overflow_hidden()
                                .child(rows),
                        ),
                )
                .child(knowledge_modal_footer(
                    "knowledge-move-folder-cancel",
                    "knowledge-move-folder-confirm",
                    tr("app.knowledge.folder.move_confirm"),
                    true,
                    draft.target.is_some(),
                    |this, cx| this.cancel_knowledge_move_folder(cx),
                    |this, _, cx| this.confirm_knowledge_move_folder(cx),
                    colors,
                    cx,
                )),
        )
}

fn knowledge_delete_folder_modal(
    state: &AppState,
    folder_id: &str,
    focus_handle: FocusHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let name = state
        .knowledge
        .folders
        .iter()
        .find(|folder| folder.id == folder_id)
        .map(|folder| folder.name.clone())
        .unwrap_or_else(|| tr("app.knowledge.sidebar.title").to_string());
    let message = tr("app.knowledge.folder.delete_message").replace("%{name}", &name);
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(knowledge_modal_backdrop(colors))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.cancel_knowledge_folder_delete(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            knowledge_modal_panel_style(div().w(px(420.)), &focus_handle, colors)
                .key_context("KnowledgeDeleteFolderModal")
                .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
                    this.cancel_knowledge_folder_delete(cx);
                    cx.stop_propagation();
                }))
                .on_action(cx.listener(|this, _: &DeleteConnectionShortcut, window, cx| {
                    this.confirm_knowledge_folder_delete(window, cx);
                    cx.stop_propagation();
                }))
                .child(knowledge_modal_title_row(
                    tr("app.knowledge.folder.delete_title"),
                    "knowledge-delete-folder-close",
                    |this, cx| this.cancel_knowledge_folder_delete(cx),
                    colors,
                    cx,
                ))
                .child(
                    div()
                        .px_5()
                        .pb_4()
                        .text_size(ui_text_size(13.))
                        .text_color(colors.muted)
                        .child(SharedString::from(message)),
                )
                .child(knowledge_modal_footer(
                    "knowledge-delete-folder-cancel",
                    "knowledge-delete-folder-confirm",
                    tr("app.knowledge.folder.delete_confirm"),
                    false,
                    true,
                    |this, cx| this.cancel_knowledge_folder_delete(cx),
                    |this, window, cx| this.confirm_knowledge_folder_delete(window, cx),
                    colors,
                    cx,
                )),
        )
}
