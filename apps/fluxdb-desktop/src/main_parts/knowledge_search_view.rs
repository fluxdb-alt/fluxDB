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
    let index = knowledge_index_for(knowledge, &this.knowledge_ui.knowledge_index_cache);
    let sag_document_count = index.sag_indices.len();
    let search_input = this.knowledge_ui.search_input.clone();
    let clear_disabled = query_empty && !knowledge.search_performed && !knowledge.searching;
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
                    Input::new(&this.knowledge_ui.search_input)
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
                    Button::new("knowledge-search-clear")
                        .small()
                        .ghost()
                        .disabled(clear_disabled)
                        .child(tr("app.knowledge.search.clear"))
                        .on_click(cx.listener(move |this, _, window, cx| {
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
                        })),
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
                        .on_click(cx.listener(|this, _, _window, cx| {
                            this.start_knowledge_deep_search(cx);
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
        let document = index
            .document_pos
            .get(&hit.document_id)
            .map(|&document_ix| &index.documents[document_ix]);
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

    let docs_scroll = this.knowledge_ui.knowledge_search_docs_scroll.clone();
    let docs_sizes = knowledge_search_docs_item_sizes(
        &this.knowledge_ui,
        index.sag_indices.len(),
    );
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .child(main)
        .child(knowledge_search_aside(
            knowledge,
            index,
            docs_scroll,
            docs_sizes,
            colors,
            cx,
        ))
}

fn knowledge_search_docs_item_sizes(
    knowledge_ui: &KnowledgeUi,
    count: usize,
) -> Rc<Vec<Size<Pixels>>> {
    {
        let cache = knowledge_ui.knowledge_search_docs_sizes.borrow();
        if let Some((cached_count, sizes)) = cache.as_ref()
            && *cached_count == count
        {
            return sizes.clone();
        }
    }
    let sizes: Rc<Vec<Size<Pixels>>> =
        Rc::new((0..count).map(|_| size(px(0.), px(24.))).collect());
    *knowledge_ui.knowledge_search_docs_sizes.borrow_mut() = Some((count, sizes.clone()));
    sizes
}

fn knowledge_search_aside(
    knowledge: &KnowledgeState,
    index: Rc<KnowledgeIndex>,
    docs_scroll: VirtualListScrollHandle,
    docs_sizes: Rc<Vec<Size<Pixels>>>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let result_count = if knowledge.search_performed {
        knowledge.search_results.len().to_string()
    } else {
        "—".to_string()
    };
    let sag_document_count = index.sag_indices.len();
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
        // 参与 SAG 的文档可能上万篇，侧栏只虚拟渲染可见行。
        let list_index = index.clone();
        let list_scroll = docs_scroll.clone();
        let virtual_docs = v_virtual_list(
            cx.entity(),
            "knowledge-search-docs-vlist",
            docs_sizes,
            move |_this, range, _window, _cx| {
                range
                    .map(|ix| {
                        let document_ix = list_index.sag_indices[ix];
                        let document = &list_index.documents[document_ix];
                        let debug_id = document.id.clone();
                        div()
                            .debug_selector(move || format!("knowledge-search-aside-doc-{debug_id}"))
                            .h(px(24.))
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
                            )
                            .into_any_element()
                    })
                    .collect()
            },
        )
        .track_scroll(&list_scroll);
        docs_body = docs_body.child(
            div()
                .debug_selector(|| "knowledge-search-docs-viewport".into())
                .h(px(240.))
                .flex_none()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(virtual_docs)
                .vertical_scrollbar(&list_scroll),
        );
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
