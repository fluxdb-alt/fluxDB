// 知识库二级页签：只展示当前已打开的文档页签与新建入口。
//
// 页签只记录打开顺序；文档内容仍来自 AppState.knowledge，
// 关闭或切换页签通过 AppCommand 落盘当前草稿后再读取目标文档。

fn knowledge_second_tabs(
    state: &AppState,
    this: &mut NavicatMain,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Option<Div> {
    let knowledge = &state.knowledge;
    let search_mode = knowledge.mode == KnowledgeMode::Search;
    let show_list = this.knowledge_ui.show_list;
    let hovered = this.knowledge_ui.hovered_tab.clone();
    let active_document = knowledge.document.as_ref();
    let open_ids = this
        .knowledge_ui
        .open_documents
        .iter()
        .filter(|id| {
            *id == fluxdb_core::BUILTIN_USER_GUIDE_ID
                || knowledge
                    .documents
                    .iter()
                    .any(|document| &document.id == *id)
                || active_document.is_some_and(|document| &document.id == *id)
        })
        .cloned()
        .collect::<Vec<_>>();
    if open_ids.is_empty() {
        return None;
    }
    let active_key = if search_mode || show_list {
        String::new()
    } else {
        knowledge.selected_id.clone().unwrap_or_default()
    };
    if this.knowledge_ui.tab_scroll_active.as_deref() != Some(active_key.as_str()) {
        this.knowledge_ui.tab_scroll_active = Some(active_key.clone());
        if let Some(index) = open_ids.iter().position(|id| id == &active_key) {
            this.knowledge_ui.tab_scroll.scroll_to_item(index);
        }
    }

    let mut strip = div()
        .id("knowledge-second-tab-scroll")
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .h_full()
        .flex()
        .items_center()
        .gap(px(4.))
        .overflow_x_scroll()
        .track_scroll(&this.knowledge_ui.tab_scroll);
    for id in &open_ids {
        let summary = knowledge
            .documents
            .iter()
            .find(|document| &document.id == id);
        let draft_document = active_document.filter(|document| &document.id == id);
        let Some((base_title, kind)) = summary
            .map(|document| (document.title.clone(), document.kind))
            .or_else(|| {
                draft_document.map(|document| (document.title.clone(), document.kind))
            })
            .or_else(|| {
                (id == fluxdb_core::BUILTIN_USER_GUIDE_ID).then(|| {
                    (
                        tr("app.knowledge.sidebar.manual").to_string(),
                        fluxdb_core::KnowledgeDocumentKind::Markdown,
                    )
                })
            })
        else {
            continue;
        };
        let active = !search_mode
            && !show_list
            && knowledge.selected_id.as_deref() == Some(id.as_str());
        let title = if active && !knowledge.draft_title.trim().is_empty() {
            knowledge.draft_title.clone()
        } else {
            base_title
        };
        strip = strip.child(knowledge_document_tab(
            id.clone(),
            title,
            kind,
            active,
            active && knowledge.dirty,
            hovered.as_deref() == Some(id.as_str()),
            colors,
            cx,
        ));
    }

    Some(
        div()
            .debug_selector(|| "knowledge-second-tabs".into())
            .h(px(36.))
            .flex_none()
            .min_w(px(0.))
            .bg(colors.panel_bg)
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(4.))
            .overflow_hidden()
            .child(strip)
            .child({
                let add_key = agent_surface::register_surface_button(
                    "knowledge-tab-add",
                    tr("app.knowledge.sidebar.new_note"),
                    true,
                    |this, window, cx| {
                        this.create_knowledge_document(
                            KnowledgeDocumentKind::Markdown,
                            window,
                            cx,
                        );
                    },
                    cx,
                );
                div()
                    .id("knowledge-tab-add")
                    .debug_selector(|| "knowledge-tab-add".into())
                    .aria_label(tr("app.knowledge.sidebar.new_note"))
                    .size(px(26.))
                    .flex_none()
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(colors.hover))
                    .tooltip(|window, cx| {
                        Tooltip::new(tr("app.knowledge.sidebar.new_note")).build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.run_surface_handler(
                                &add_key,
                                &serde_json::Value::Null,
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    )
                    .child(app_icon(AppIcon::Plus, 14., colors.muted))
            }),
    )
}

#[allow(clippy::too_many_arguments)]
fn knowledge_document_tab(
    document_id: String,
    title: String,
    kind: KnowledgeDocumentKind,
    active: bool,
    dirty: bool,
    hovered: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let hover_id = document_id.clone();
    let open_id = document_id.clone();
    let close_id = document_id.clone();
    let close_selector_id = document_id.clone();
    let selector_id = document_id.clone();
    let title_tooltip = title.clone();
    div()
        .id(SharedString::from(format!(
            "knowledge-tab-doc-{document_id}"
        )))
        .debug_selector(move || format!("knowledge-tab-doc-{selector_id}"))
        .tooltip(move |window, cx| Tooltip::new(title_tooltip.clone()).build(window, cx))
        .relative()
        .h(px(30.))
        .w(px(200.))
        .flex_none()
        .min_w(px(0.))
        .border_1()
        .border_color(if active {
            colors.warning
        } else {
            colors.border_soft
        })
        .rounded(colors.radius_lg)
        .bg(if active {
            colors.panel_bg
        } else {
            colors.panel_alt
        })
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .when(hovered, |this| this.pr(px(22.)))
        .overflow_hidden()
        .cursor_pointer()
        .hover(move |style| {
            style
                .bg(if active {
                    colors.panel_bg
                } else {
                    colors.hover
                })
                .border_color(if active {
                    colors.warning
                } else {
                    colors.border
                })
        })
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.knowledge_ui.hovered_tab = Some(hover_id.clone());
            } else if this.knowledge_ui.hovered_tab.as_deref() == Some(hover_id.as_str()) {
                this.knowledge_ui.hovered_tab = None;
            }
            cx.notify();
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.open_knowledge_document(&open_id, window, cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .child(app_icon(
                    knowledge_icon_for_document_kind(kind),
                    14.,
                    if active { colors.text } else { colors.muted },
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
                .text_color(if active { colors.text } else { colors.muted })
                .when(active, |this| this.font_weight(gpui::FontWeight::SEMIBOLD))
                .child(title),
        )
        .when(dirty, |this| {
            this.child(
                div()
                    .size(px(6.))
                    .flex_none()
                    .rounded_full()
                    .bg(colors.warning),
            )
        })
        .when(hovered, |this| {
            this.child(
                div()
                    .id(SharedString::from(format!(
                        "knowledge-tab-close-{close_id}"
                    )))
                    .debug_selector(move || {
                        format!("knowledge-tab-close-{close_selector_id}")
                    })
                    .absolute()
                    .top(px(5.))
                    .right(px(4.))
                    .size(px(18.))
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .bg(if active {
                        colors.panel_bg
                    } else {
                        colors.hover
                    })
                    .hover(move |style| style.bg(colors.hover))
                    .tooltip(|window, cx| {
                        Tooltip::new(tr("app.window.close")).build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.close_knowledge_document_tab(&close_id, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(app_icon(AppIcon::Close, 12., colors.muted)),
            )
        })
}
