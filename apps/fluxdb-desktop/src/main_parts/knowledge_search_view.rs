// 个人知识库 SAG 检索视图：查询卡、命中结果与检索范围/索引侧栏。
//
// 命中片段只在本页展示，不预填进 AI 首条消息；侧栏只展示真实文档数量与边界说明，
// 不伪造启用开关或索引状态。

fn knowledge_search_view(
    state: &AppState,
    this: &mut NavicatMain,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let knowledge = &state.knowledge;
    let accent = colors.warning;
    let query_empty = knowledge.search_query.trim().is_empty();
    let sag_document_count = knowledge.sag_participating_documents().count();
    let search_input = this.knowledge_ui.search_input.clone();
    let search_input_field = agent_surface::surface_input(
        "knowledge-search-input",
        tr("app.knowledge.search_placeholder"),
        search_input.clone(),
        true,
        512,
        |this, text, _window, cx| {
            this.set_knowledge_search_query(text.to_string(), cx);
        },
        cx,
    );
    let clear_disabled = query_empty && !knowledge.search_performed && !knowledge.searching;
    let search_key = agent_surface::register_surface_button(
        "knowledge-deep-search",
        if knowledge.searching {
            tr("app.knowledge.search.searching")
        } else {
            tr("app.knowledge.search.action")
        },
        !knowledge.searching && !query_empty,
        move |this, _window, cx| {
            this.start_knowledge_deep_search(cx);
        },
        cx,
    );
    let highlight_terms = if query_empty {
        Vec::new()
    } else {
        fluxdb_storage::knowledge_store::search_highlight_terms(&knowledge.search_query)
    };

    let query_card = div()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .p(px(10.))
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(40.))
                .flex()
                .items_center()
                .gap_2()
                .child(app_icon(AppIcon::Search, 16., colors.muted))
                .child(
                    search_input_field
                        .appearance(false)
                        .focus_bordered(false)
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        )
        .child(
            div()
                .mt_1()
                .flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    div()
                        .h(px(22.))
                        .px(px(7.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(colors.border_soft)
                        .bg(accent.opacity(0.12))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_size(ui_text_size(11.))
                        .text_color(accent)
                        .child(app_icon(AppIcon::Filter, 12., accent))
                        .child(
                            tr("app.knowledge.search.scope_all").replace(
                                "%{count}",
                                &sag_document_count.to_string(),
                            ),
                        ),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.knowledge.search.hint")),
                )
                .child(div().flex_1())
                .child(
                    agent_surface::surface_button_enabled(
                        "knowledge-search-clear",
                        tr("app.knowledge.search.clear"),
                        !clear_disabled,
                        move |this, window, cx| {
                            if clear_disabled {
                                return;
                            }
                            search_input.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                            });
                            this.dispatch(
                                AppCommand::SetKnowledgeSearchQuery {
                                    query: String::new(),
                                },
                                cx,
                            );
                            cx.notify();
                        },
                        cx,
                    )
                    .small()
                    .ghost(),
                )
                .child(
                    Button::new("knowledge-deep-search")
                        .small()
                        .primary()
                        .disabled(knowledge.searching || query_empty)
                        .child(if knowledge.searching {
                            tr("app.knowledge.search.searching")
                        } else {
                            tr("app.knowledge.search.action")
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_surface_handler(
                                &search_key,
                                &serde_json::Value::Null,
                                window,
                                cx,
                            );
                        })),
                ),
        );

    let mut results = div()
        .id("knowledge-search-results")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .px(px(20.))
        .pt(px(14.))
        .pb(px(28.))
        .flex()
        .flex_col();

    let summary = if knowledge.searching {
        tr("app.knowledge.search.searching").to_string()
    } else if knowledge.search_performed {
        let document_count = knowledge
            .search_results
            .iter()
            .map(|hit| hit.document_id.as_str())
            .collect::<BTreeSet<_>>()
            .len();
        tr("app.knowledge.search.summary")
            .replace("%{docs}", &document_count.to_string())
            .replace("%{hits}", &knowledge.search_results.len().to_string())
    } else {
        tr("app.knowledge.search.prompt").to_string()
    };
    results = results.child(
        div()
            .mb(px(10.))
            .flex()
            .items_center()
            .gap_2()
            .text_size(ui_text_size(11.5))
            .text_color(colors.muted)
            .child(summary),
    );

    if let Some(error) = &knowledge.error {
        results = results.child(
            div()
                .mb_2()
                .px_3()
                .py_2()
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.danger.opacity(0.35))
                .bg(colors.danger.opacity(0.08))
                .text_size(ui_text_size(12.))
                .text_color(colors.danger)
                .child(error.message.clone()),
        );
    }

    if knowledge.search_performed && !knowledge.searching && knowledge.search_results.is_empty() {
        results = results.child(
            div()
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .py(px(36.))
                .px_4()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(app_icon(AppIcon::Search, 20., colors.muted))
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(tr("app.knowledge.search.empty")),
                ),
        );
    }

    for hit in &knowledge.search_results {
        let document_id = hit.document_id.clone();
        let document = knowledge
            .documents
            .iter()
            .find(|document| document.id == hit.document_id);
        let kind = document
            .map(|document| document.kind)
            .unwrap_or_default();
        let icon_color = if kind == KnowledgeDocumentKind::Notebook {
            accent
        } else {
            colors.info
        };
        let heading = hit.heading.trim().to_string();
        let folder_path = document
            .and_then(|document| document.folder_id.as_deref())
            .map(|id| knowledge_folder_path(&knowledge.folders, id))
            .unwrap_or_default();
        let updated_at = document
            .and_then(|document| {
                chrono::DateTime::from_timestamp_millis(document.updated_at).map(|dt| {
                    dt.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M")
                        .to_string()
                })
            })
            .unwrap_or_default();
        let mut meta = div()
            .mt(px(7.))
            .flex()
            .items_center()
            .gap_2()
            .text_size(ui_text_size(11.))
            .text_color(colors.muted)
            .child(
                div()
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
                    .child(knowledge_kind_label(kind)),
            );
        if !folder_path.is_empty() {
            meta = meta.child(
                div()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(folder_path),
            );
        }
        if !heading.is_empty() {
            meta = meta.child(
                div()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(heading),
            );
        }
        meta = meta.child(div().flex_1()).child(
            tr("app.knowledge.search.chunk").replace(
                "%{index}",
                &(hit.chunk_index + 1).to_string(),
            ),
        );
        if !updated_at.is_empty() {
            meta = meta.child(div().flex_none().child(updated_at));
        }
        let snippet_text = hit.snippet.clone();
        let snippet_ranges =
            fluxdb_core::knowledge_highlight_ranges(&snippet_text, &highlight_terms);
        let snippet = if snippet_ranges.is_empty() {
            gpui::StyledText::new(snippet_text)
        } else {
            let style = gpui::HighlightStyle {
                color: Some(colors.warning.into()),
                background_color: Some(colors.warning.opacity(0.16).into()),
                ..Default::default()
            };
            gpui::StyledText::new(snippet_text).with_highlights(
                snippet_ranges
                    .into_iter()
                    .map(|(start, end)| (start..end, style)),
            )
        };
        results = results.child(
            div()
                .id(SharedString::from(format!(
                    "knowledge-hit-{}-{}",
                    hit.document_id, hit.chunk_index
                )))
                .mb_2()
                .px(px(12.))
                .py(px(11.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .flex()
                .flex_col()
                .cursor_pointer()
                .hover(move |style| style.bg(colors.hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.open_knowledge_document(&document_id, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(app_icon(
                            knowledge_icon_for_document_kind(kind),
                            15.,
                            icon_color,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(ui_text_size(12.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(colors.text)
                                .child(hit.document_title.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(format!("{:.2}", hit.score)),
                        ),
                )
                .child(
                    div()
                        .mt_1()
                        .text_size(ui_text_size(12.))
                        .line_height(ui_text_size(18.))
                        .text_color(colors.muted)
                        .child(snippet),
                )
                .child(meta),
        );
    }

    let main = div()
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(
            div()
                .flex_none()
                .px(px(20.))
                .py(px(14.))
                .border_b_1()
                .border_color(colors.border_soft)
                .bg(colors.content_bg)
                .child(query_card),
        )
        .child(results);

    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .child(main)
        .child(knowledge_search_aside(knowledge, colors))
}

fn knowledge_search_aside(knowledge: &KnowledgeState, colors: UiColors) -> Div {
    let result_count = if knowledge.search_performed {
        knowledge.search_results.len().to_string()
    } else {
        "—".to_string()
    };
    let sag_document_count = knowledge.sag_participating_documents().count();
    let scope_body = div()
        .flex()
        .flex_col()
        .child(knowledge_prop_row(
            tr("app.knowledge.search.aside_total_docs"),
            sag_document_count.to_string(),
            colors,
        ))
        .child(knowledge_prop_row(
            tr("app.knowledge.search.aside_hits"),
            result_count,
            colors,
        ))
        .child(knowledge_prop_row(
            tr("app.knowledge.search.aside_mode"),
            tr("app.knowledge.search.aside_mode_value"),
            colors,
        ))
        .child(
            div()
                .mt_1()
                .child(knowledge_boundary_note(
                    tr("app.knowledge.search.hint"),
                    colors,
                )),
        );

    let mut docs_body = div().flex().flex_col();
    if sag_document_count == 0 {
        docs_body = docs_body.child(
            div()
                .py_1()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.knowledge.search.aside_docs_empty")),
        );
    } else {
        for document in knowledge.sag_participating_documents() {
            docs_body = docs_body.child(
                div()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(6.))
                            .flex_none()
                            .rounded_full()
                            .bg(colors.success),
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
                            .child(document.title.clone()),
                    ),
            );
        }
    }
    docs_body = docs_body.child(
        div()
            .mt_2()
            .child(knowledge_boundary_note(
                tr("app.knowledge.search.aside_docs_note"),
                colors,
            )),
    );

    knowledge_aside_shell(
        tr("app.knowledge.search.aside_title"),
        AppIcon::Filter,
        colors,
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(knowledge_aside_card(
                tr("app.knowledge.search.aside_scope"),
                AppIcon::BookOpen,
                colors,
                scope_body,
            ))
            .child(knowledge_aside_card(
                tr("app.knowledge.search.aside_docs"),
                AppIcon::List,
                colors,
                docs_body,
            ))
            .child(knowledge_boundary_note(
                tr("app.knowledge.search.aside_boundary"),
                colors,
            )),
    )
}
