// 个人知识库文档视图：Markdown 编辑/预览分栏、Notebook 单元格与文档属性侧栏。
//
// 视图只读 AppState.knowledge 并发送 AppCommand；正文不进入 AI 首条消息，
// 只在用户于知识库页面发起 AI 对话时登记授权，由只读工具按需读取。

use gpui_kit::base::text::{TextView as MarkdownTextView, TextViewStyle as MarkdownTextViewStyle};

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
                    Input::new(&this.knowledge_ui.title_input)
                        .appearance(false)
                        .focus_bordered(false)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        )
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
        )
        .child(div().flex_1());
    toolbar = toolbar.child(knowledge_view_mode_seg(
        this.knowledge_ui.doc_view_mode,
        colors,
        cx,
    ));
    if let Some(id) = selected_id.clone() {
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
            cx.listener(move |this, _, _, cx| {
                if let Some(id) = selected_id.clone() {
                    this.request_knowledge_delete(id, cx);
                }
                cx.stop_propagation();
            }),
        ),
    );

    let main = if kind == KnowledgeDocumentKind::Markdown {
        knowledge_markdown_main(knowledge, this, colors, cx)
    } else {
        knowledge_notebook_main(state, this, colors, cx)
    };
    let aside = aside_open.then(|| knowledge_document_aside(state, knowledge, colors, cx));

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
            cx.listener(|this, _, _, cx| {
                this.knowledge_ui.show_document_aside =
                    !this.knowledge_ui.show_document_aside;
                cx.stop_propagation();
                cx.notify();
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
    for (value, id, label, icon) in options {
        let selected = value == active;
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
                    cx.listener(move |this, _, _, cx| {
                        this.knowledge_ui.doc_view_mode = value;
                        cx.stop_propagation();
                        cx.notify();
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
    let mode = this.knowledge_ui.doc_view_mode;
    let split = mode == KnowledgeDocViewMode::Split;
    let mut root = div().flex_1().min_h(px(0.)).flex();
    if mode != KnowledgeDocViewMode::Preview {
        root = root.child(knowledge_editor_pane(
            this,
            split,
            KnowledgeDocumentKind::Markdown,
            colors,
        ));
    }
    if mode != KnowledgeDocViewMode::Source {
        root = root.child(knowledge_markdown_preview_pane(
            knowledge, split, colors,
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
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        )
}

/// GitHub Markdown 预览配色：固定浅/深两套，不随应用主题的强调色漂移。
#[derive(Clone, Copy)]
struct GitHubMarkdownPalette {
    text: gpui::Hsla,
    muted: gpui::Hsla,
    link: gpui::Hsla,
    selection: gpui::Hsla,
    border: gpui::Hsla,
    code_bg: gpui::Hsla,
    inline_code_bg: gpui::Hsla,
    table_head_bg: gpui::Hsla,
}

fn github_markdown_palette(colors: UiColors) -> GitHubMarkdownPalette {
    if colors.is_dark {
        GitHubMarkdownPalette {
            text: rgb(0xe6edf3).into(),
            muted: rgb(0x8d96a0).into(),
            link: rgb(0x4493f8).into(),
            selection: rgb(0x264f78).into(),
            border: rgb(0x30363d).into(),
            code_bg: rgb(0x161b22).into(),
            inline_code_bg: rgb(0x343942).into(),
            table_head_bg: rgb(0x161b22).into(),
        }
    } else {
        GitHubMarkdownPalette {
            text: rgb(0x1f2328).into(),
            muted: rgb(0x656d76).into(),
            link: rgb(0x0969da).into(),
            selection: rgb(0xb6e3ff).into(),
            border: rgb(0xd0d7de).into(),
            code_bg: rgb(0xf6f8fa).into(),
            inline_code_bg: rgb(0xeff1f3).into(),
            table_head_bg: rgb(0xf6f8fa).into(),
        }
    }
}

/// 知识库 Markdown 预览的 GitHub 风格：标题层级、表格、代码块和链接配色。
fn knowledge_github_markdown_style(
    palette: GitHubMarkdownPalette,
    is_dark: bool,
) -> MarkdownTextViewStyle {
    let heading_border = palette.border;
    let code_block = gpui::StyleRefinement::default()
        .p(px(16.))
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border);
    let table = gpui::StyleRefinement::default().rounded(px(6.));
    let table_head = gpui::StyleRefinement::default()
        .bg(palette.table_head_bg)
        .text_color(palette.text)
        .font_weight(gpui::FontWeight::SEMIBOLD);
    let table_cell = gpui::StyleRefinement::default()
        .px(px(12.))
        .py(px(6.));
    MarkdownTextViewStyle::default()
        .with_foreground(palette.text)
        .with_muted_foreground(palette.muted)
        .with_link(palette.link)
        .with_selection(palette.selection)
        .with_code_background(palette.code_bg)
        .with_border(palette.border)
        .with_paragraph_gap(ui_text_size(12.))
        .with_heading(move |level| {
            let (size, line_height, rule) = match level {
                1 => (28., 36., true),
                2 => (21., 28., true),
                3 => (17.5, 25., false),
                4 => (14., 22., false),
                5 => (12.5, 20., false),
                _ => (12., 20., false),
            };
            let mut style = gpui::StyleRefinement::default()
                .text_size(ui_text_size(size))
                .line_height(ui_text_size(line_height))
                .font_weight(gpui::FontWeight::SEMIBOLD);
            if rule {
                style = style
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(heading_border);
            }
            style
        })
        .with_code_block(code_block)
        .with_table(table)
        .with_table_head(table_head)
        .with_table_cell(table_cell)
        .with_inline_code(gpui::HighlightStyle {
            background_color: Some(palette.inline_code_bg),
            color: Some(palette.text),
            ..Default::default()
        })
        .with_dark(is_dark)
}

fn knowledge_github_markdown_view(
    id: impl Into<gpui::ElementId>,
    source: impl Into<SharedString>,
    colors: UiColors,
) -> MarkdownTextView {
    let palette = github_markdown_palette(colors);
    MarkdownTextView::markdown(id, source)
        .style(knowledge_github_markdown_style(palette, colors.is_dark))
        .selectable(true)
        .text_size(ui_text_size(14.))
        .line_height(ui_text_size(22.))
        .text_color(palette.text)
}

fn knowledge_markdown_preview_pane(
    knowledge: &KnowledgeState,
    split: bool,
    colors: UiColors,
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
                .overflow_y_scroll()
                .bg(colors.content_bg)
                .child(
                    div()
                        .w_full()
                        .max_w(px(780.))
                        .px(px(32.))
                        .py(px(24.))
                        .child(knowledge_github_markdown_view(
                            "knowledge-markdown-preview-text",
                            knowledge.draft_content.clone(),
                            colors,
                        )),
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
            colors,
        ));
    }
    if mode != KnowledgeDocViewMode::Source {
        panes = panes.child(knowledge_notebook_preview_pane(state, split, colors, cx));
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
    state: &AppState,
    split: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let blocks = fluxdb_core::parse_knowledge_content_blocks(&state.knowledge.draft_content);
    let mut content = div()
        .w_full()
        .max_w(px(920.))
        .px(px(24.))
        .py(px(20.))
        .flex()
        .flex_col()
        .gap_4();
    let mut sql_index = 0usize;
    for (block_index, block) in blocks.iter().enumerate() {
        match block {
            fluxdb_core::KnowledgeContentBlock::Markdown(text) => {
                content = content.child(knowledge_github_markdown_view(
                    SharedString::from(format!("knowledge-notebook-markdown-{block_index}")),
                    text.clone(),
                    colors,
                ));
            }
            fluxdb_core::KnowledgeContentBlock::Sql(source) => {
                let cell = state.knowledge.cells.get(sql_index);
                content = content.child(knowledge_notebook_sql_card(
                    block_index,
                    sql_index,
                    source,
                    cell,
                    colors,
                    cx,
                ));
                sql_index += 1;
            }
        }
    }
    if blocks.is_empty() {
        content = content.child(
            div()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.knowledge.notebook.empty_hint")),
        );
    }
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
                .overflow_y_scroll()
                .bg(colors.content_bg)
                .child(content),
        )
}

fn knowledge_notebook_sql_card(
    block_index: usize,
    sql_index: usize,
    source: &str,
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
            Button::new(SharedString::from(format!(
                "knowledge-cell-run-{block_index}"
            )))
            .small()
            .primary()
            .disabled(running)
            .child(if running {
                tr("app.knowledge.notebook.running")
            } else {
                tr("app.knowledge.notebook.run")
            })
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.start_knowledge_cell_run(sql_index, cx);
                cx.notify();
            })),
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
                    knowledge_sql_code_fence(source),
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
        info = info
            .child(knowledge_prop_row(
                tr("app.knowledge.document.chars"),
                knowledge.draft_content.chars().count().to_string(),
                colors,
            ))
            .child(knowledge_prop_row(
                tr("app.knowledge.document.lines"),
                knowledge.draft_content.lines().count().to_string(),
                colors,
            ));
    } else {
        let blocks = fluxdb_core::parse_knowledge_content_blocks(&knowledge.draft_content);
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
    let index = div()
        .flex()
        .flex_col()
        .child(knowledge_prop_row(
            tr("app.knowledge.document.index_location"),
            tr("app.knowledge.document.index_local"),
            colors,
        ))
        .child(knowledge_prop_row(
            tr("app.knowledge.document.index_update"),
            tr("app.knowledge.document.index_on_save"),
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
    let mut cards = div()
        .flex()
        .flex_col()
        .gap_3()
        .child(knowledge_aside_card(
            tr("app.knowledge.document.doc_info"),
            AppIcon::BookOpen,
            colors,
            info,
        ))
        .child(knowledge_aside_card(
            tr("app.knowledge.document.folder_section"),
            AppIcon::Folder,
            colors,
            folder_picker,
        ));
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
                            Button::new("knowledge-list-new-note")
                                .small()
                                .primary()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(app_icon(AppIcon::Plus, 13., colors.panel_bg))
                                        .child(tr("app.knowledge.sidebar.new_note")),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.create_knowledge_document(
                                        KnowledgeDocumentKind::Markdown,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("knowledge-list-new-notebook")
                                .small()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(app_icon(AppIcon::FileSql, 13., colors.text))
                                        .child(tr("app.knowledge.sidebar.new_notebook")),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.create_knowledge_document(
                                        KnowledgeDocumentKind::Notebook,
                                        window,
                                        cx,
                                    );
                                })),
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
                                    Button::new("knowledge-empty-new-markdown")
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
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.create_knowledge_document(
                                                KnowledgeDocumentKind::Markdown,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("knowledge-empty-new-notebook")
                                        .small()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1()
                                                .child(app_icon(AppIcon::FileSql, 13., colors.muted))
                                                .child(new_notebook),
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.create_knowledge_document(
                                                KnowledgeDocumentKind::Notebook,
                                                window,
                                                cx,
                                            );
                                        })),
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
