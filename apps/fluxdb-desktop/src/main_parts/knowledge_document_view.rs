// 个人知识库文档视图：Markdown 编辑/预览分栏、Notebook 单元格与文档属性侧栏。
//
// 视图只读 AppState.knowledge 并发送 AppCommand；正文不进入 AI 首条消息，
// 只在用户于知识库页面发起 AI 对话时登记授权，由只读工具按需读取。

fn knowledge_document_view(
    state: &AppState,
    this: &mut NavicatMain,
    _window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> AnyElement {
    let knowledge = &state.knowledge;
    if this.knowledge_ui.show_list {
        return knowledge_list_view(state, this, colors, cx).into_any_element();
    }
    if knowledge.document.is_none() {
        return knowledge_empty_state(colors, cx).into_any_element();
    }
    let kind = knowledge.document_kind();
    let selected_id = knowledge.selected_id.clone();
    let builtin_manual = selected_id.as_deref() == Some(fluxdb_core::BUILTIN_USER_GUIDE_ID);
    let accent = colors.warning;
    let status_color = if knowledge.dirty {
        colors.warning
    } else {
        colors.success
    };
    let status_label = if knowledge.dirty {
        tr("app.knowledge.toolbar.unsaved")
    } else {
        tr("app.knowledge.toolbar.saved")
    };
    let folder_path = knowledge
        .document
        .as_ref()
        .and_then(|document| document.folder_id.as_deref())
        .map(|id| knowledge_folder_path(&knowledge.folders, id))
        .unwrap_or_else(|| tr("app.knowledge.document.folder_none").to_string());

    let title_input = this.knowledge_ui.title_input.clone();
    let title_field = agent_surface::surface_input(
        "knowledge-title-input",
        tr("app.knowledge.title_placeholder"),
        title_input.clone(),
        !builtin_manual,
        200,
        move |this, text, _window, cx| {
            let title = text.to_string();
            if this.controller.state().knowledge.draft_title != title {
                this.dispatch(AppCommand::SetKnowledgeTitle { title }, cx);
                cx.notify();
            }
        },
        cx,
    );
    let mut toolbar = div()
        .h(px(40.))
        .flex_none()
        .px_3()
        .bg(colors.panel_alt)
        .border_b_1()
        .border_color(colors.border)
        .flex()
        .items_center()
        .gap_2()
        .child(app_icon(
            knowledge_icon_for_document_kind(kind),
            14.,
            accent,
        ))
        .child(
            div()
                .w(px(260.))
                .min_w(px(0.))
                .h(px(28.))
                .px_2()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .flex()
                .items_center()
                .child(
                    title_field
                        .appearance(false)
                        .focus_bordered(false)
                        .disabled(builtin_manual)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        );
    if !builtin_manual {
        toolbar = toolbar
            .child(knowledge_status_chip(status_label, status_color, colors))
            .child(
                div()
                    .min_w(px(0.))
                    .max_w(px(220.))
                    .flex_none()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(ui_text_size(12.))
                    .text_color(colors.muted)
                    .child(SharedString::from(folder_path)),
            );
    }
    toolbar = toolbar.child(div().flex_1());
    if !builtin_manual {
        toolbar = toolbar.child(knowledge_view_mode_seg(
            this.knowledge_ui.doc_view_mode,
            colors,
            cx,
        ));
    }
    if !builtin_manual
        && let Some(id) = selected_id.clone()
    {
        let favorite = knowledge
            .document
            .as_ref()
            .is_some_and(|document| document.favorite);
        toolbar = toolbar.child(
            knowledge_icon_action(
                "knowledge-favorite",
                AppIcon::Star,
                if favorite {
                    tr("app.knowledge.toolbar.remove_favorite")
                } else {
                    tr("app.knowledge.toolbar.add_favorite")
                },
                if favorite { accent } else { colors.muted },
                colors,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.dispatch(
                        AppCommand::ToggleKnowledgeFavorite { id: id.clone() },
                        cx,
                    );
                    cx.stop_propagation();
                    cx.notify();
                }),
            ),
        );
    }
    let aside_open = this.knowledge_ui.show_document_aside;
    toolbar = toolbar.child(knowledge_aside_toggle(aside_open, colors, cx));
    if !builtin_manual {
        toolbar = toolbar.child(
            knowledge_icon_action(
                "knowledge-save",
                AppIcon::Save,
                tr("app.knowledge.toolbar.save_tooltip"),
                accent,
                colors,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.request_save_knowledge_document(window, cx);
                    cx.stop_propagation();
                }),
            ),
        );
        let delete_key = agent_surface::register_surface_button(
            "knowledge-delete",
            tr("app.knowledge.toolbar.delete"),
            true,
            move |this, _window, cx| {
                if let Some(id) = selected_id.clone() {
                    this.request_knowledge_delete(id, cx);
                }
            },
            cx,
        );
        toolbar = toolbar.child(
            knowledge_icon_action(
                "knowledge-delete",
                AppIcon::Trash,
                tr("app.knowledge.toolbar.delete"),
                colors.muted,
                colors,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(
                        &delete_key,
                        &serde_json::Value::Null,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }),
            ),
        );
    }

    let main = if kind == KnowledgeDocumentKind::Markdown {
        knowledge_markdown_main(knowledge, this, colors, cx)
    } else {
        knowledge_notebook_main(state, this, colors, cx)
    };
    let aside =
        aside_open.then(|| knowledge_document_aside(state, knowledge, this, colors, cx));

    let mut body = div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(main),
        );
    if let Some(aside) = aside {
        body = body.child(aside);
    }

    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(toolbar)
        .child(body)
        .into_any_element()
}

fn knowledge_icon_action(
    id: &'static str,
    icon: AppIcon,
    tooltip: SharedString,
    icon_color: gpui::Rgba,
    colors: UiColors,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .aria_label(tooltip.clone())
        .size(px(30.))
        .flex_none()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(colors.hover))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(app_icon(icon, 15., icon_color))
}

fn knowledge_aside_toggle(
    active: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let tooltip = tr("app.knowledge.document.aside_title");
    let toggle_key = agent_surface::register_surface_button(
        "knowledge-toggle-aside",
        tooltip.clone(),
        true,
        |this, _window, cx| {
            this.knowledge_ui.show_document_aside =
                !this.knowledge_ui.show_document_aside;
            cx.notify();
        },
        cx,
    );
    div()
        .id("knowledge-toggle-aside")
        .debug_selector(|| "knowledge-toggle-aside".into())
        .aria_label(tooltip.clone())
        .size(px(30.))
        .flex_none()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(if active {
            colors.warning
        } else {
            colors.border
        })
        .bg(if active {
            colors.warning.opacity(0.12)
        } else {
            colors.panel_bg
        })
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(colors.hover))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.run_surface_handler(
                    &toggle_key,
                    &serde_json::Value::Null,
                    window,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
        .child(app_icon(
            AppIcon::PanelRight,
            15.,
            if active { colors.warning } else { colors.muted },
        ))
}

fn knowledge_view_mode_seg(
    active: KnowledgeDocViewMode,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let options = [
        (
            KnowledgeDocViewMode::Source,
            "knowledge-view-source",
            tr("app.knowledge.document.source"),
            AppIcon::FileSql,
        ),
        (
            KnowledgeDocViewMode::Preview,
            "knowledge-view-preview",
            tr("app.knowledge.document.preview"),
            AppIcon::Eye,
        ),
        (
            KnowledgeDocViewMode::Split,
            "knowledge-view-split",
            tr("app.knowledge.document.split"),
            AppIcon::Layout,
        ),
    ];
    let selected_index = match active {
        KnowledgeDocViewMode::Source => 0,
        KnowledgeDocViewMode::Preview => 1,
        KnowledgeDocViewMode::Split => 2,
    };
    let labels = options
        .iter()
        .map(|(_, _, label, _)| label.clone())
        .collect::<Vec<_>>();
    let keys = agent_surface::register_surface_tabs(
        "knowledge-view-mode",
        &labels,
        selected_index,
        true,
        |this, index, _window, cx| {
            this.knowledge_ui.doc_view_mode = match index {
                0 => KnowledgeDocViewMode::Source,
                1 => KnowledgeDocViewMode::Preview,
                _ => KnowledgeDocViewMode::Split,
            };
            cx.notify();
        },
        cx,
    );
    let mut seg = div()
        .h(px(26.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(colors.radius)
        .bg(colors.panel_alt)
        .border_1()
        .border_color(colors.border_soft);
    for (index, (value, id, label, icon)) in options.into_iter().enumerate() {
        let selected = value == active;
        let select_key = keys[index].clone();
        seg = seg.child(
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .h(px(22.))
                .px(px(9.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_size(ui_text_size(12.))
                .text_color(if selected { colors.text } else { colors.muted })
                .when(selected, move |this| this.bg(colors.panel_bg))
                .hover(move |style| style.text_color(colors.text))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.run_surface_handler(
                            &select_key,
                            &serde_json::Value::Null,
                            window,
                            cx,
                        );
                        cx.stop_propagation();
                    }),
                )
                .child(app_icon(
                    icon,
                    12.,
                    if selected { colors.text } else { colors.muted },
                ))
                .child(label),
        );
    }
    seg
}

fn knowledge_markdown_main(
    knowledge: &KnowledgeState,
    this: &mut NavicatMain,
    colors: UiColors,
    _cx: &mut Context<NavicatMain>,
) -> Div {
    let builtin_manual =
        knowledge.selected_id.as_deref() == Some(fluxdb_core::BUILTIN_USER_GUIDE_ID);
    // 使用手册只读展示，始终直接渲染预览，不保留源码/分栏入口。
    let mode = if builtin_manual {
        KnowledgeDocViewMode::Preview
    } else {
        this.knowledge_ui.doc_view_mode
    };
    let split = mode == KnowledgeDocViewMode::Split;
    let mut root = div().flex_1().min_h(px(0.)).flex();
    if mode != KnowledgeDocViewMode::Preview {
        root = root.child(knowledge_editor_pane(
            this,
            split,
            KnowledgeDocumentKind::Markdown,
            builtin_manual,
            colors,
        ));
    }
    if mode != KnowledgeDocViewMode::Source {
        let source = this.knowledge_ui.markdown_preview_source(&knowledge.draft_content);
        let manual_images_root =
            builtin_manual.then(|| fluxdb_app::builtin_manual_images_dir(&this.storage));
        root = root.child(knowledge_markdown_preview_pane(
            source,
            split,
            colors,
            manual_images_root,
        ));
    }
    root
}

fn knowledge_pane_head(
    icon: AppIcon,
    label: SharedString,
    meta: impl Into<SharedString>,
    colors: UiColors,
) -> Div {
    div()
        .h(px(30.))
        .flex_none()
        .px_3()
        .bg(colors.panel_alt)
        .border_b_1()
        .border_color(colors.border_soft)
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(11.))
        .text_color(colors.muted)
        .child(app_icon(icon, 12., colors.muted))
        .child(label)
        .child(div().flex_1())
        .child(meta.into())
}

fn knowledge_editor_pane(
    this: &mut NavicatMain,
    split: bool,
    kind: KnowledgeDocumentKind,
    readonly: bool,
    colors: UiColors,
) -> Div {
    let (icon, label, meta) = match kind {
        KnowledgeDocumentKind::Markdown => (
            AppIcon::FileSql,
            tr("app.knowledge.document.source_pane"),
            "UTF-8 · Markdown",
        ),
        KnowledgeDocumentKind::Notebook => (
            AppIcon::FileSql,
            tr("app.knowledge.notebook.source_pane"),
            "UTF-8 · Markdown + SQL",
        ),
    };
    div()
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .flex_col()
        .when(split, |this| {
            this.border_r_1().border_color(colors.border)
        })
        .child(knowledge_pane_head(icon, label, meta, colors))
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .bg(colors.content_bg)
                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                .child(
                    Textarea::new(&this.knowledge_ui.editor)
                        .readonly(readonly)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        )
}

fn manual_markdown_image_source(
    root: &std::path::Path,
    uri: &gpui::SharedUri,
) -> gpui::ImageSource {
    let raw: &str = uri.as_ref();
    if let Some(path) = fluxdb_app::builtin_manual_image_path(root, raw) {
        return path.into();
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return uri.clone().into();
    }
    // 非法或缺失的本地图片指向缓存目录内不存在的文件，避免相对路径触发网络请求。
    root.join(".missing-manual-image").into()
}

fn knowledge_markdown_preview_pane(
    source: SharedString,
    split: bool,
    colors: UiColors,
    manual_images_root: Option<std::path::PathBuf>,
) -> Stateful<Div> {
    div()
        .id("knowledge-markdown-preview")
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .flex_col()
        .when(split, |this| {
            this.border_l_1().border_color(colors.border)
        })
        .child(knowledge_pane_head(
            AppIcon::Eye,
            tr("app.knowledge.document.preview_pane"),
            tr("app.knowledge.document.preview_live"),
            colors,
        ))
        .child(
            div()
                .id("knowledge-markdown-preview-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .bg(colors.content_bg)
                .flex()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(780.))
                        .h_full()
                        .min_h(px(0.))
                        .px(px(32.))
                        .py(px(24.))
                        .child({
                            // TextView 自带滚动时按块虚拟化，长文档只布局并绘制可见块。
                            let mut markdown = github_markdown_view(
                                "knowledge-markdown-preview-text",
                                source,
                                colors,
                                14.,
                                22.,
                            )
                            .scrollable(true);
                            if let Some(root) = manual_images_root {
                                markdown = markdown.image_source(move |uri| {
                                    manual_markdown_image_source(&root, uri)
                                });
                            }
                            markdown
                        }),
                ),
        )
}

fn knowledge_notebook_main(
    state: &AppState,
    this: &mut NavicatMain,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let mode = this.knowledge_ui.doc_view_mode;
    let split = mode == KnowledgeDocViewMode::Split;
    let mut panes = div().flex_1().min_h(px(0.)).flex();
    if mode != KnowledgeDocViewMode::Preview {
        panes = panes.child(knowledge_editor_pane(
            this,
            split,
            KnowledgeDocumentKind::Notebook,
            false,
            colors,
        ));
    }
    if mode != KnowledgeDocViewMode::Source {
        let cells_revision = this.knowledge_ui.notebook_cells_revision;
        let blocks = this
            .knowledge_ui
            .notebook_preview_blocks(&state.knowledge.draft_content, cells_revision);
        let list = this.knowledge_ui.notebook_preview_list();
        panes = panes.child(knowledge_notebook_preview_pane(
            blocks, list, split, colors, cx,
        ));
    }
    panes
}

fn knowledge_sql_code_fence(source: &str) -> String {
    let max_run = source
        .split(|ch| ch != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat((max_run + 1).max(3));
    format!("{fence}sql\n{source}\n{fence}")
}

fn knowledge_notebook_preview_pane(
    blocks: Rc<Vec<KnowledgePreviewBlock>>,
    list_state: ListState,
    split: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let body = if blocks.is_empty() {
        div()
            .w_full()
            .max_w(px(920.))
            .px(px(24.))
            .py(px(20.))
            .text_size(ui_text_size(12.))
            .text_color(colors.muted)
            .child(tr("app.knowledge.notebook.empty_hint"))
            .into_any_element()
    } else {
        let block_count = blocks.len();
        let render_blocks = blocks;
        list(
            list_state.clone(),
            cx.processor(move |this, block_index: usize, _window, cx| {
                let (top, bottom) = if block_index == 0 {
                    (px(20.), px(10.))
                } else if block_index + 1 == block_count {
                    (px(10.), px(20.))
                } else {
                    (px(10.), px(10.))
                };
                let block = match &render_blocks[block_index] {
                    KnowledgePreviewBlock::Markdown(text) => github_markdown_view(
                        SharedString::from(format!("knowledge-notebook-markdown-{block_index}")),
                        text.clone(),
                        colors,
                        14.,
                        22.,
                    )
                    .into_any_element(),
                    KnowledgePreviewBlock::Sql {
                        sql_index,
                        source,
                        fenced,
                    } => {
                        let cell = this.controller.state().knowledge.cells.get(*sql_index);
                        knowledge_notebook_sql_card(
                            block_index,
                            *sql_index,
                            source.as_ref(),
                            fenced.clone(),
                            cell,
                            colors,
                            cx,
                        )
                        .into_any_element()
                    }
                };
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .px(px(24.))
                    .pt(top)
                    .pb(bottom)
                    .child(div().w_full().max_w(px(920.)).child(block))
                    .into_any_element()
            }),
        )
        .size_full()
        .into_any_element()
    };
    div()
        .id("knowledge-notebook-preview")
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .flex_col()
        .when(split, |this| {
            this.border_l_1().border_color(colors.border)
        })
        .child(knowledge_pane_head(
            AppIcon::Eye,
            tr("app.knowledge.notebook.preview_pane"),
            tr("app.knowledge.document.preview_live"),
            colors,
        ))
        .child(
            div()
                .id("knowledge-notebook-preview-scroll")
                .flex_1()
                .min_h(px(0.))
                .relative()
                .overflow_hidden()
                .bg(colors.content_bg)
                .child(body)
                .vertical_scrollbar(&list_state),
        )
}

fn knowledge_notebook_sql_card(
    block_index: usize,
    sql_index: usize,
    source: &str,
    fenced: SharedString,
    cell: Option<&KnowledgeCellState>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let running = cell.is_some_and(|cell| cell.running);
    let header = div()
        .h(px(36.))
        .flex_none()
        .px_3()
        .bg(colors.panel_alt)
        .border_b_1()
        .border_color(colors.border_soft)
        .flex()
        .items_center()
        .gap_2()
        .child(app_icon(AppIcon::FileSql, 12., colors.muted))
        .child(
            div()
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.muted)
                .child("SQL"),
        )
        .child(
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(format!("#{}", sql_index + 1)),
        )
        .child(div().flex_1())
        .child(
            agent_surface::surface_button_enabled_with_marks(
                format!("knowledge-cell-run-{block_index}"),
                if running {
                    tr("app.knowledge.notebook.running")
                } else {
                    tr("app.knowledge.notebook.run")
                },
                !running,
                agent_surface::SemanticMarks::confirm(
                    tr("app.knowledge.notebook.confirm_run").to_string(),
                ),
                move |this, _, cx| {
                    this.start_knowledge_cell_run(sql_index, cx);
                    cx.notify();
                },
                cx,
            )
            .small()
            .primary(),
        );
    let mut card = div()
        .id(SharedString::from(format!(
            "knowledge-notebook-sql-card-{block_index}"
        )))
        .flex_none()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .overflow_hidden()
        .child(header);
    let body = if source.trim().is_empty() {
        div()
            .px_3()
            .py_3()
            .bg(colors.input_bg)
            .text_size(ui_text_size(12.))
            .text_color(colors.muted)
            .child(tr("app.knowledge.notebook.sql_empty"))
    } else {
        div()
            .bg(colors.input_bg)
            .font_family(crate::PLATFORM_MONOSPACE_FONT)
            .px_2()
            .py_1()
            .child(
                TextView::markdown(
                    SharedString::from(format!("knowledge-notebook-sql-{block_index}")),
                    fenced,
                )
                .selectable(true)
                .text_size(ui_text_size(12.5))
                .text_color(colors.text),
            )
    };
    card = card.child(body);
    if let Some(cell) = cell {
        if let Some(error) = &cell.error {
            card = card.child(
                div()
                    .px_3()
                    .py_2()
                    .border_t_1()
                    .border_color(colors.border)
                    .text_size(ui_text_size(12.))
                    .text_color(colors.danger)
                    .child(error.message.clone()),
            );
        }
        if let Some(result) = &cell.result {
            card = card.child(knowledge_cell_result(result, block_index, colors));
        }
    }
    card
}

fn knowledge_document_aside(
    state: &AppState,
    knowledge: &KnowledgeState,
    this: &mut NavicatMain,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let kind = knowledge.document_kind();
    let status_label = if knowledge.dirty {
        tr("app.knowledge.document.unsaved")
    } else {
        tr("app.knowledge.document.saved")
    };
    let mut info = div()
        .flex()
        .flex_col()
        .child(knowledge_prop_row(
            tr("app.knowledge.document.format"),
            knowledge_kind_label(kind),
            colors,
        ))
        .child(knowledge_prop_row(
            tr("app.knowledge.document.status"),
            status_label,
            colors,
        ));
    if kind == KnowledgeDocumentKind::Markdown {
        let (chars, lines) = this.knowledge_ui.content_stats(&knowledge.draft_content);
        info = info
            .child(knowledge_prop_row(
                tr("app.knowledge.document.chars"),
                chars.to_string(),
                colors,
            ))
            .child(knowledge_prop_row(
                tr("app.knowledge.document.lines"),
                lines.to_string(),
                colors,
            ));
    } else {
        let cells_revision = this.knowledge_ui.notebook_cells_revision;
        let blocks = this
            .knowledge_ui
            .notebook_preview_blocks(&knowledge.draft_content, cells_revision);
        info = info
            .child(knowledge_prop_row(
                tr("app.knowledge.document.cells"),
                blocks.len().to_string(),
                colors,
            ))
            .child(knowledge_prop_row(
                tr("app.knowledge.document.sql_cells"),
                knowledge.cells.len().to_string(),
                colors,
            ));
    }
    let sag_enabled = knowledge
        .selected_id
        .as_deref()
        .and_then(|id| {
            knowledge
                .documents
                .iter()
                .find(|document| document.id == id)
                .map(|document| document.sag_enabled)
        })
        .unwrap_or(true);
    let index = div()
        .flex()
        .flex_col()
        .child(knowledge_prop_row(
            tr("app.knowledge.document.index_location"),
            tr("app.knowledge.document.index_local"),
            colors,
        ))
        .child(knowledge_prop_row(
            tr("app.knowledge.document.index_participation"),
            if sag_enabled {
                tr("app.knowledge.document.index_participated")
            } else {
                tr("app.knowledge.document.index_excluded")
            },
            colors,
        ))
        .child(knowledge_prop_row(
            tr("app.knowledge.document.index_update"),
            if sag_enabled {
                tr("app.knowledge.document.index_on_save")
            } else {
                tr("app.knowledge.document.index_paused")
            },
            colors,
        ));
    let current_folder = knowledge
        .document
        .as_ref()
        .and_then(|document| document.folder_id.clone());
    let mut folder_picker = div().flex().flex_col();
    folder_picker = folder_picker.child(knowledge_folder_choice_row(
        tr("app.knowledge.document.folder_none"),
        0.,
        current_folder.is_none(),
        colors,
        cx,
        None,
    ));
    for folder in &state.knowledge.folders {
        let depth = knowledge_folder_depth(&state.knowledge.folders, &folder.id);
        let selected = current_folder.as_deref() == Some(folder.id.as_str());
        folder_picker = folder_picker.child(knowledge_folder_choice_row(
            SharedString::from(folder.name.clone()),
            depth as f32 * 14.,
            selected,
            colors,
            cx,
            Some(folder.id.clone()),
        ));
    }
    let connection_card = (kind == KnowledgeDocumentKind::Notebook).then(|| {
        let mut picker = div().flex().flex_col();
        if state.connections.is_empty() {
            picker = picker.child(
                div()
                    .px_2()
                    .py(px(6.))
                    .text_size(ui_text_size(12.))
                    .text_color(colors.muted)
                    .child(tr("app.knowledge.notebook.no_connection")),
            );
        } else {
            for connection in &state.connections {
                let id = connection.config.id;
                picker = picker.child(knowledge_connection_choice_row(
                    id,
                    connection.config.name.clone(),
                    knowledge.notebook_connection_id == Some(id),
                    colors,
                    cx,
                ));
            }
        }
        knowledge_aside_card(
            tr("app.knowledge.notebook.connection"),
            AppIcon::Database,
            colors,
            picker,
        )
    });
    let boundary = knowledge_aside_card(
        tr("app.knowledge.document.ai_boundary"),
        AppIcon::Info,
        colors,
        div().flex().flex_col().child(knowledge_boundary_note(
            tr("app.knowledge.document.ai_boundary_note"),
            colors,
        )),
    );
    let builtin_manual =
        knowledge.selected_id.as_deref() == Some(fluxdb_core::BUILTIN_USER_GUIDE_ID);
    let mut cards = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(knowledge_aside_card(
            tr("app.knowledge.document.doc_info"),
            AppIcon::BookOpen,
            colors,
            info,
        ));
    if !builtin_manual {
        cards = cards.child(knowledge_aside_card(
            tr("app.knowledge.document.folder_section"),
            AppIcon::Folder,
            colors,
            folder_picker,
        ));
    }
    if let Some(card) = connection_card {
        cards = cards.child(card);
    }
    cards = cards
        .child(knowledge_aside_card(
            tr("app.knowledge.document.index"),
            AppIcon::Search,
            colors,
            index,
        ))
        .child(boundary);
    knowledge_aside_shell(
        tr("app.knowledge.document.aside_title"),
        AppIcon::Info,
        colors,
        cards,
    )
}

fn knowledge_connection_choice_row(
    connection_id: fluxdb_core::ConnectionId,
    label: String,
    selected: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let debug_id = connection_id;
    div()
        .id(SharedString::from(format!(
            "knowledge-notebook-connection-{}",
            connection_id.0
        )))
        .debug_selector(move || {
            format!("knowledge-notebook-connection-{}", debug_id.0)
        })
        .h(px(28.))
        .px_2()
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
                this.dispatch(
                    AppCommand::SetKnowledgeNotebookConnection {
                        connection_id: Some(connection_id),
                    },
                    cx,
                );
                cx.stop_propagation();
                cx.notify();
            }),
        )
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
                .text_size(ui_text_size(12.))
                .text_color(colors.text)
                .child(SharedString::from(label)),
        )
        .when(selected, |this| {
            this.child(app_icon(AppIcon::Check, 13., colors.warning))
        })
}

fn knowledge_folder_choice_row(
    label: SharedString,
    indent: f32,
    selected: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
    folder_id: Option<String>,
) -> Stateful<Div> {
    let target_id = folder_id.clone();
    let choice_id = folder_id.clone().unwrap_or_else(|| "__root__".to_string());
    let is_root = folder_id.is_none();
    div()
        .id(SharedString::from(format!(
            "knowledge-folder-choice-{choice_id}"
        )))
        .h(px(24.))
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
                let Some(id) = this
                    .controller
                    .state()
                    .knowledge
                    .selected_id
                    .clone()
                else {
                    return;
                };
                this.dispatch(
                    AppCommand::MoveKnowledgeDocument {
                        id,
                        folder_id: target_id.clone(),
                    },
                    cx,
                );
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(
            div()
                .w(px(14.))
                .flex_none()
                .flex()
                .justify_center()
                .child(app_icon(
                    if is_root {
                        AppIcon::List
                    } else {
                        AppIcon::Folder
                    },
                    12.,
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
                .text_size(ui_text_size(12.))
                .text_color(colors.text)
                .child(label),
        )
}

fn knowledge_list_row(
    document: &fluxdb_core::KnowledgeDocumentSummary,
    folder_name: Option<&str>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let id = document.id.clone();
    let sag_id = document.id.clone();
    let sag_enabled = document.sag_enabled;
    let sag_label = if sag_enabled {
        tr("app.knowledge.toolbar.remove_sag")
    } else {
        tr("app.knowledge.toolbar.add_sag")
    };
    let time = chrono::DateTime::from_timestamp_millis(document.updated_at)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_default();
    div()
        .id(SharedString::from(format!(
            "knowledge-list-doc-{}",
            document.id
        )))
        .h(px(38.))
        .px(px(14.))
        .border_b_1()
        .border_color(colors.border_soft)
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .hover(move |style| style.bg(colors.hover))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.open_knowledge_document(&id, window, cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .child(app_icon(
                    knowledge_icon_for_document_kind(document.kind),
                    14.,
                    if document.kind == KnowledgeDocumentKind::Notebook {
                        colors.warning
                    } else {
                        colors.info
                    },
                )),
        )
        .child(
            div()
                .max_w(px(320.))
                .flex_none()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(13.))
                .text_color(colors.text)
                .child(document.title.clone()),
        )
        .when_some(folder_name, |this, folder_name| {
            this.child(
                div()
                    .h(px(19.))
                    .px(px(6.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(colors.border_soft)
                    .bg(colors.panel_alt)
                    .flex()
                    .flex_none()
                    .items_center()
                    .text_size(ui_text_size(10.5))
                    .text_color(colors.muted)
                    .child(SharedString::from(folder_name.to_string())),
            )
        })
        .child(div().flex_1())
        .when(document.favorite, |this| {
            this.child(app_icon(AppIcon::Star, 12., colors.warning))
        })
        .child(
            div()
                .id(SharedString::from(format!(
                    "knowledge-list-doc-sag-{}",
                    document.id
                )))
                .h(px(22.))
                .px(px(7.))
                .rounded(px(4.))
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .hover(move |style| style.bg(colors.hover))
                .tooltip({
                    let label = sag_label.clone();
                    move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                })
                .child(app_icon(AppIcon::Sparkles, 11., colors.muted))
                .child(
                    div()
                        .text_size(ui_text_size(10.5))
                        .text_color(colors.muted)
                        .child(sag_label),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        let enabled = !sag_enabled;
                        let event = this.dispatch(
                            AppCommand::SetKnowledgeDocumentSag {
                                id: sag_id.clone(),
                                enabled,
                            },
                            cx,
                        );
                        if matches!(event, AppEvent::Failed(_)) {
                            this.show_message(
                                tr("app.knowledge.message.sag_update_failed").as_ref(),
                                AppMessageKind::Error,
                                cx,
                            );
                        } else {
                            let message = if enabled {
                                tr("app.knowledge.message.sag_added")
                            } else {
                                tr("app.knowledge.message.sag_removed")
                            };
                            this.show_message(message.as_ref(), AppMessageKind::Success, cx);
                        }
                        cx.stop_propagation();
                    }),
                ),
        )
        .child(
            div()
                .flex_none()
                .h(px(19.))
                .px(px(6.))
                .rounded(px(4.))
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .flex()
                .items_center()
                .text_size(ui_text_size(10.5))
                .text_color(colors.muted)
                .child(knowledge_kind_label(document.kind)),
        )
        .child(
            div()
                .flex_none()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(SharedString::from(time)),
        )
        .child(app_icon(AppIcon::ChevronRight, 13., colors.muted))
}

fn knowledge_list_view(
    state: &AppState,
    this: &mut NavicatMain,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let knowledge = &state.knowledge;
    let documents = knowledge_sidebar_documents(state, &this.knowledge_ui);
    let title = knowledge_sidebar_view_label(state, &this.knowledge_ui);
    let total = knowledge.documents.len();
    let filtered = documents.len();
    let subtitle = tr("app.knowledge.list.subtitle")
        .replace("%{count}", &filtered.to_string())
        .replace("%{total}", &total.to_string());
    let mut card = div()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .overflow_hidden()
        .flex()
        .flex_col();
    if documents.is_empty() {
        card = card.child(
            div()
                .py(px(48.))
                .px_4()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.knowledge.list.empty")),
        );
    } else {
        for document in documents {
            let folder_name = knowledge_folder_name(
                &knowledge.folders,
                document.folder_id.as_deref(),
            );
            card = card.child(knowledge_list_row(
                document,
                folder_name,
                colors,
                cx,
            ));
        }
    }

    div()
        .id("knowledge-list-view")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .bg(colors.content_bg)
        .p_6()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .max_w(px(1160.))
                .mx_auto()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(ui_text_size(18.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.text)
                                        .child(title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.5))
                                        .text_color(colors.muted)
                                        .child(SharedString::from(subtitle)),
                                ),
                        )
                        .child(
                            agent_surface::surface_button_content(
                                "knowledge-list-new-note",
                                tr("app.knowledge.sidebar.new_note"),
                                |this, window, cx| {
                                    this.create_knowledge_document(
                                        KnowledgeDocumentKind::Markdown,
                                        window,
                                        cx,
                                    );
                                },
                                cx,
                            )
                            .small()
                            .primary()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(app_icon(AppIcon::Plus, 13., colors.panel_bg))
                                    .child(tr("app.knowledge.sidebar.new_note")),
                            ),
                        )
                        .child(
                            agent_surface::surface_button_content(
                                "knowledge-list-new-notebook",
                                tr("app.knowledge.sidebar.new_notebook"),
                                |this, window, cx| {
                                    this.create_knowledge_document(
                                        KnowledgeDocumentKind::Notebook,
                                        window,
                                        cx,
                                    );
                                },
                                cx,
                            )
                            .small()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(app_icon(AppIcon::FileSql, 13., colors.text))
                                    .child(tr("app.knowledge.sidebar.new_notebook")),
                            ),
                        ),
                )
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
                                .child(title),
                        )
                        .child(
                            div()
                                .h(px(17.))
                                .px(px(6.))
                                .rounded_full()
                                .bg(colors.panel_alt)
                                .border_1()
                                .border_color(colors.border_soft)
                                .flex()
                                .items_center()
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(filtered.to_string()),
                        ),
                )
                .child(card),
        )
}

fn knowledge_cell_result(
    result: &QueryExecutionResult,
    block_index: usize,
    colors: UiColors,
) -> impl IntoElement {
    let mut container = div()
        .id(SharedString::from(format!(
            "knowledge-cell-result-{block_index}"
        )))
        .border_t_1()
        .border_color(colors.border)
        .px_3()
        .py_2()
        .flex()
        .flex_col()
        .gap_1()
        .overflow_x_scroll();
    if let Some(summary) = result.summaries.last() {
        container = container.child(
            div()
                .text_size(ui_text_size(11.))
                .text_color(if summary.success { colors.muted } else { colors.danger })
                .child(summary.message.clone()),
        );
    }
    if let Some(page) = result.results.first() {
        let mut header = div().flex().flex_none().border_b_1().border_color(colors.border);
        for column in &page.columns {
            header = header.child(
                div()
                    .w(px(140.))
                    .flex_none()
                    .px_2()
                    .py_1()
                    .text_size(ui_text_size(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(column.name.clone()),
            );
        }
        let mut table = div()
            .id(SharedString::from(format!(
                "knowledge-cell-result-table-{block_index}"
            )))
            .flex()
            .flex_col()
            .overflow_x_scroll()
            .child(header);
        for row in page.rows.iter().take(50) {
            let mut row_el = div().flex().flex_none().border_b_1().border_color(colors.border_soft);
            for value in &row.values {
                row_el = row_el.child(
                    div()
                        .w(px(140.))
                        .flex_none()
                        .px_2()
                        .py_1()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.text)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(value.display_label()),
                );
            }
            table = table.child(row_el);
        }
        container = container.child(table);
        if page.rows.len() > 50 {
            container = container.child(
                div()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(tr("app.knowledge.notebook.result_truncated")),
            );
        }
    }
    container
}

fn knowledge_empty_state(colors: UiColors, cx: &mut Context<NavicatMain>) -> Stateful<Div> {
    let accent = colors.warning;
    let new_note = tr("app.knowledge.sidebar.new_note");
    let new_notebook = tr("app.knowledge.sidebar.new_notebook");
    div()
        .id("knowledge-empty-state")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .bg(colors.content_bg)
        .child(
            div()
                .w_full()
                .p(px(24.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(1160.))
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(ui_text_size(18.))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .text_color(colors.text)
                                                .child(tr("app.knowledge.empty.title")),
                                        )
                                        .child(
                                            div()
                                                .text_size(ui_text_size(12.5))
                                                .text_color(colors.muted)
                                                .child(tr("app.knowledge.empty.description")),
                                        ),
                                )
                                .child(
                                    agent_surface::surface_button_content(
                                        "knowledge-empty-new-markdown",
                                        new_note.clone(),
                                        |this, window, cx| {
                                            this.create_knowledge_document(
                                                KnowledgeDocumentKind::Markdown,
                                                window,
                                                cx,
                                            );
                                        },
                                        cx,
                                    )
                                    .small()
                                    .primary()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(app_icon(
                                                AppIcon::Plus,
                                                13.,
                                                colors.panel_bg,
                                            ))
                                            .child(new_note),
                                    ),
                                )
                                .child(
                                    agent_surface::surface_button_content(
                                        "knowledge-empty-new-notebook",
                                        new_notebook.clone(),
                                        |this, window, cx| {
                                            this.create_knowledge_document(
                                                KnowledgeDocumentKind::Notebook,
                                                window,
                                                cx,
                                            );
                                        },
                                        cx,
                                    )
                                    .small()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(app_icon(AppIcon::FileSql, 13., colors.muted))
                                            .child(new_notebook),
                                    ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.muted)
                                        .child(tr("app.knowledge.sidebar.all_documents")),
                                )
                                .child(
                                    div()
                                        .h(px(17.))
                                        .px(px(6.))
                                        .rounded_full()
                                        .bg(colors.panel_alt)
                                        .border_1()
                                        .border_color(colors.border_soft)
                                        .flex()
                                        .items_center()
                                        .text_size(ui_text_size(11.))
                                        .text_color(colors.muted)
                                        .child("0"),
                                ),
                        )
                        .child(
                            div()
                                .rounded(colors.radius_lg)
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.panel_bg)
                                .py(px(48.))
                                .px_4()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .size(px(44.))
                                        .rounded_full()
                                        .bg(accent.opacity(0.12))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(app_icon(AppIcon::BookOpen, 22., accent)),
                                )
                                .child(
                                    div()
                                        .text_size(ui_text_size(15.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.text)
                                        .child(tr("app.knowledge.empty.title")),
                                )
                                .child(
                                    div()
                                        .max_w(px(420.))
                                        .text_center()
                                        .text_size(ui_text_size(12.))
                                        .text_color(colors.muted)
                                        .child(tr("app.knowledge.empty.description")),
                                ),
                        ),
                ),
        )
}

#[cfg(test)]
mod manual_markdown_image_tests {
    use super::*;

    #[test]
    fn manual_image_resolver_maps_relative_paths_to_local_cache() {
        let root = std::path::Path::new("/tmp/manual-cache");
        let relative = gpui::SharedUri::from("screenshots/manual/home.png");
        match manual_markdown_image_source(root, &relative) {
            gpui::ImageSource::Resource(gpui::Resource::Path(path)) => assert_eq!(
                path.as_ref(),
                root.join("screenshots/manual/home.png")
            ),
            _ => panic!("相对路径应映射到本地缓存文件"),
        }
        let invalid = gpui::SharedUri::from("../secret.png");
        match manual_markdown_image_source(root, &invalid) {
            gpui::ImageSource::Resource(gpui::Resource::Path(path)) => assert_eq!(
                path.as_ref(),
                root.join(".missing-manual-image")
            ),
            _ => panic!("非法相对路径不应触发网络请求"),
        }
        let remote = gpui::SharedUri::from("https://example.com/a.png");
        match manual_markdown_image_source(root, &remote) {
            gpui::ImageSource::Resource(gpui::Resource::Uri(uri)) => {
                assert_eq!(uri.as_ref(), "https://example.com/a.png")
            }
            _ => panic!("远程图片保持 URI"),
        }
    }
}
