// 知识库弹框：删除确认与首次保存选择文件夹。
//
// 弹框只操作 KnowledgeUi 的挂起状态；删除/保存仍通过 AppCommand 交给控制器。

fn knowledge_document_display_title(state: &AppState, id: &str) -> String {
    let knowledge = &state.knowledge;
    if knowledge
        .document
        .as_ref()
        .is_some_and(|document| document.id == id)
    {
        let draft = knowledge.draft_title.trim();
        if !draft.is_empty() {
            return draft.to_string();
        }
    }
    knowledge
        .documents
        .iter()
        .find(|document| document.id == id)
        .map(|document| document.title.clone())
        .or_else(|| {
            knowledge
                .document
                .as_ref()
                .filter(|document| document.id == id)
                .map(|document| document.title.clone())
        })
        .unwrap_or_else(|| tr("app.knowledge.sidebar.title").to_string())
}

fn knowledge_modal_backdrop(colors: UiColors) -> gpui::Hsla {
    if colors.is_dark {
        hsla(220. / 360., 0.12, 0.08, 0.54)
    } else {
        hsla(210. / 360., 0.20, 0.20, 0.16)
    }
}

fn knowledge_delete_modal(
    state: &AppState,
    id: &str,
    focus_handle: FocusHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let title = knowledge_document_display_title(state, id);
    let message = tr("app.knowledge.delete.message").replace("%{title}", &title);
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
                this.cancel_knowledge_delete(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(420.))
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
                .track_focus(&focus_handle)
                .key_context("KnowledgeDeleteModal")
                .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
                    this.cancel_knowledge_delete(cx);
                    cx.stop_propagation();
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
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
                                .child(tr("app.knowledge.delete.title")),
                        )
                        .child({
                            let close_key = agent_surface::register_surface_button(
                                "knowledge-delete-close",
                                tr("app.common.close"),
                                true,
                                |this, _window, cx| this.cancel_knowledge_delete(cx),
                                cx,
                            );
                            div()
                                .id("knowledge-delete-close")
                                .debug_selector(|| "knowledge-delete-close".into())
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
                                        this.run_surface_handler(
                                            &close_key,
                                            &serde_json::Value::Null,
                                            window,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                )
                        }),
                )
                .child(
                    div()
                        .px_5()
                        .pb_4()
                        .text_size(ui_text_size(13.))
                        .text_color(colors.muted)
                        .child(SharedString::from(message)),
                )
                .child(div().h(px(1.)).bg(colors.border_soft))
                .child(
                    div()
                        .h(px(58.))
                        .px_5()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            agent_surface::surface_button(
                                "knowledge-delete-cancel",
                                tr("app.common.cancel"),
                                |this, _window, cx| this.cancel_knowledge_delete(cx),
                                cx,
                            )
                            .debug_selector(|| "knowledge-delete-cancel".into())
                            .w(px(78.)),
                        )
                        .child(
                            Button::new("knowledge-delete-confirm")
                                .debug_selector(|| "knowledge-delete-confirm".into())
                                .label(tr("app.knowledge.delete.confirm"))
                                .danger()
                                .w(px(96.))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_knowledge_delete(window, cx);
                                    cx.stop_propagation();
                                })),
                        ),
                ),
        )
}

fn knowledge_save_folder_modal(
    state: &AppState,
    prompt: &KnowledgeSaveFolderPrompt,
    focus_handle: FocusHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let mut rows = div()
        .id("knowledge-save-folder-list")
        .debug_selector(|| "knowledge-save-folder-list".into())
        .max_h(px(260.))
        .overflow_y_scroll()
        .p(px(4.))
        .flex()
        .flex_col()
        .gap(px(2.));
    let root_selected = matches!(prompt.choice, Some(KnowledgeFolderChoice::Root));
    rows = rows.child(knowledge_save_folder_row(
        "knowledge-save-folder-root",
        tr("app.knowledge.document.folder_none"),
        0.,
        AppIcon::List,
        root_selected,
        colors,
        cx,
        KnowledgeFolderChoice::Root,
    ));
    for folder in &state.knowledge.folders {
        let depth = knowledge_folder_depth(&state.knowledge.folders, &folder.id);
        let selected = matches!(
            &prompt.choice,
            Some(KnowledgeFolderChoice::Folder(id)) if id == &folder.id
        );
        rows = rows.child(knowledge_save_folder_row(
            &format!("knowledge-save-folder-{}", folder.id),
            SharedString::from(folder.name.clone()),
            depth as f32 * 14.,
            AppIcon::Folder,
            selected,
            colors,
            cx,
            KnowledgeFolderChoice::Folder(folder.id.clone()),
        ));
    }
    let can_confirm = prompt.choice.is_some();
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
                this.cancel_knowledge_save_folder(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(420.))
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
                .track_focus(&focus_handle)
                .key_context("KnowledgeSaveFolderModal")
                .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
                    this.cancel_knowledge_save_folder(cx);
                    cx.stop_propagation();
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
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
                                .child(tr("app.knowledge.save_folder.title")),
                        )
                        .child({
                            let close_key = agent_surface::register_surface_button(
                                "knowledge-save-folder-close",
                                tr("app.common.close"),
                                true,
                                |this, _window, cx| this.cancel_knowledge_save_folder(cx),
                                cx,
                            );
                            div()
                                .id("knowledge-save-folder-close")
                                .debug_selector(|| "knowledge-save-folder-close".into())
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
                                        this.run_surface_handler(
                                            &close_key,
                                            &serde_json::Value::Null,
                                            window,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                )
                        }),
                )
                .child(
                    div()
                        .px_5()
                        .pb_3()
                        .text_size(ui_text_size(13.))
                        .text_color(colors.muted)
                        .child(tr("app.knowledge.save_folder.description")),
                )
                .child(
                    div()
                        .mx_5()
                        .mb_4()
                        .rounded(colors.radius_lg)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.content_bg)
                        .overflow_hidden()
                        .child(rows),
                )
                .child(div().h(px(1.)).bg(colors.border_soft))
                .child(
                    div()
                        .h(px(58.))
                        .px_5()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .child(
                            agent_surface::surface_button(
                                "knowledge-save-folder-cancel",
                                tr("app.common.cancel"),
                                |this, _window, cx| this.cancel_knowledge_save_folder(cx),
                                cx,
                            )
                            .debug_selector(|| "knowledge-save-folder-cancel".into())
                            .w(px(78.)),
                        )
                        .child(
                            Button::new("knowledge-save-folder-confirm")
                                .debug_selector(|| "knowledge-save-folder-confirm".into())
                                .label(tr("app.knowledge.save_folder.confirm"))
                                .primary()
                                .disabled(!can_confirm)
                                .w(px(96.))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_knowledge_save_folder(window, cx);
                                    cx.stop_propagation();
                                })),
                        ),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn knowledge_save_folder_row(
    selector: &str,
    label: impl Into<SharedString>,
    indent: f32,
    icon: AppIcon,
    selected: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
    choice: KnowledgeFolderChoice,
) -> Stateful<Div> {
    let selector_id = selector.to_string();
    let selector_debug = selector.to_string();
    let label = label.into();
    div()
        .id(SharedString::from(selector_id))
        .debug_selector(move || selector_debug.clone())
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
                if let Some(prompt) = this.knowledge_ui.save_folder_prompt.as_mut() {
                    prompt.choice = Some(choice.clone());
                }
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
                .child(label),
        )
        .when(selected, |this| {
            this.child(app_icon(AppIcon::Check, 13., colors.warning))
        })
}
