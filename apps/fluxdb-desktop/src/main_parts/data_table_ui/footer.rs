fn data_editor_footer(
    tab_id: TabId,
    page: &DataPage,
    from_end: bool,
    sql: String,
    selection: SqlTextSelection,
    page_input: Entity<InputState>,
    total_rows: Option<u64>,
    counting_total: bool,
    change_count: Option<usize>,
    change_sql_preview_open: bool,
    selected_source_row: Option<usize>,
    editable: bool,
    read_only_refresh: bool,
    submitting: bool,
    auto_commit: bool,
    colors: UiColors,
    window: &mut Window,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let page_size = data_page_limit(page.limit);
    // 预算截断的短页也是「还有内容」：但它停在未展示行上，必须从真实消费位置继续。
    let has_more_after = page.has_more || page.incomplete.is_some();
    // 从末尾倒推时，`page.offset` 是「距末尾的行数」，方向与从起始端分页相反。
    let page_no = (!from_end).then(|| data_page_number(page.offset, page_size));
    let can_first = from_end || page.offset > 0;
    let (can_previous, previous_offset) = if from_end {
        (has_more_after, page.next_offset())
    } else {
        (page.offset > 0, page.offset.saturating_sub(page_size))
    };
    let (can_next, next_offset) = if from_end {
        (page.offset > 0, page.offset.saturating_sub(page_size))
    } else {
        (has_more_after, page.next_offset())
    };
    // 有精确总数时直接用正向偏移定位末页，保证页边界与页码一致；
    // 没有总数才退回「从末尾倒推」。
    let last_page_offset = total_rows.map(|total| data_last_page_offset(total, page_size));
    // 无主键时没有稳定全序，倒推出来的「末页」只是任意一页；宁可不给入口。
    let has_stable_order = page.columns.iter().any(|column| column.primary_key);
    let can_last = has_stable_order
        && if from_end {
            // 倒推状态拿到总数后仍允许再点一次，切回正向末页。
            total_rows.is_some() || page.offset > 0
        } else {
            has_more_after
        };
    let has_changes = change_count.is_some_and(|count| count > 0);
    // 提交在后台进行时禁用写操作：避免用户在同一批数据上继续改动或重复提交。
    // 连接不支持表格编辑（如 ClickHouse）时整体禁用。
    let can_edit = editable && !submitting;
    let can_refresh = !submitting && (editable || read_only_refresh);

    div()
        .relative()
        .occlude()
        .h(px(30.))
        .w_full()
        .flex_none()
        .border_t_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .pl_0()
        .pr_2()
        .flex()
        .items_center()
        .gap_1()
        .text_size(ui_text_size(12.))
        .text_color(colors.muted)
        .child(
            div()
                .flex()
                .items_center()
                .flex_none()
                .child({
                    let add_row_key = agent_surface::register_surface_button(
                        "data-add-row",
                        tr("app.data.action.add_row"),
                        can_edit,
                        move |this, _window, cx| {
                            if !can_edit {
                                return;
                            }
                            this.dispatch(
                                AppCommand::InsertDataRow {
                                    tab_id,
                                    result_index: None,
                                    after_row: None,
                                },
                                cx,
                            );
                            this.refresh_active_data_table(tab_id, cx);
                        },
                        cx,
                    );
                    data_editor_footer_icon_button(
                        AppIcon::Plus,
                        tr("app.data.action.add_row"),
                        can_edit,
                        colors,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.run_surface_handler(
                                &add_row_key,
                                &serde_json::Value::Null,
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                        }),
                    )
                })
                .child(
                    data_editor_footer_icon_button(
                        AppIcon::Minus,
                        tr("app.data.action.delete_row"),
                        can_edit && selected_source_row.is_some(),
                        colors,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(row) = selected_source_row {
                                this.dispatch(
                                    AppCommand::DeleteDataRow {
                                        tab_id,
                                        result_index: None,
                                        row,
                                    },
                                    cx,
                                );
                                this.refresh_active_data_table(tab_id, cx);
                            }
                            cx.stop_propagation();
                        }),
                    ),
                )
                .child(
                    data_editor_footer_icon_button(AppIcon::Check, tr("app.data.action.submit_changes"), has_changes, colors)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if has_changes {
                                    this.request_apply_data_changes(tab_id, cx);
                                }
                                cx.stop_propagation();
                            }),
                        ),
                )
                .child(
                    data_editor_footer_icon_button(AppIcon::Close, tr("app.data.action.discard_changes"), can_edit && has_changes, colors)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if has_changes {
                                    this.dispatch(AppCommand::DiscardDataChanges(tab_id), cx);
                                    this.data_change_sql_preview_tabs.remove(&tab_id);
                                    if this.pending_apply_data_changes == Some(tab_id) {
                                        this.pending_apply_data_changes = None;
                                    }
                                    this.refresh_active_data_table(tab_id, cx);
                                }
                                cx.stop_propagation();
                            }),
                        ),
                )
                .child(
                    data_editor_footer_icon_button(AppIcon::Refresh, tr("app.data.action.refresh"), can_refresh, colors)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.request_data_editor_manual_refresh(tab_id, cx);
                                cx.stop_propagation();
                            }),
                        ),
                )
                .child(data_editor_footer_icon_button(
                    AppIcon::Square,
                    tr("app.data.action.stop"),
                    false,
                    colors,
                ))
                .child(data_editor_auto_commit_switch(
                    tab_id,
                    auto_commit,
                    can_edit,
                    colors,
                    cx,
                )),
        )
        .child(if let Some(count) = change_count {
            data_editor_change_status(
                tab_id,
                count,
                change_sql_preview_open,
                submitting,
                colors,
                cx,
            )
        } else {
            data_editor_sql_strip(sql, selection, colors, cx)
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .flex_none()
                .child(data_editor_total_rows_button(
                    tab_id,
                    total_rows,
                    counting_total,
                    colors,
                    cx,
                ))
                .child(
                    data_editor_page_button("⏮", can_first, colors).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if can_first {
                                this.sync_data_page_input_value(0, page_size, false, window, cx);
                                this.request_data_editor_pagination(tab_id, 0, page_size, false, cx);
                            }
                            cx.stop_propagation();
                        }),
                    ),
                )
                .child(
                    data_editor_page_button("‹", can_previous, colors).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if can_previous {
                                this.sync_data_page_input_value(
                                    previous_offset,
                                    page_size,
                                    from_end,
                                    window,
                                    cx,
                                );
                                this.request_data_editor_pagination(
                                    tab_id,
                                    previous_offset,
                                    page_size,
                                    from_end,
                                    cx,
                                );
                            }
                            cx.stop_propagation();
                        }),
                    ),
                )
                .child(data_editor_page_input(
                    page_no, page_input, colors, window, cx,
                ))
                .child(
                    data_editor_page_button("›", can_next, colors).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if can_next {
                                this.sync_data_page_input_value(
                                    next_offset,
                                    page_size,
                                    from_end,
                                    window,
                                    cx,
                                );
                                this.request_data_editor_pagination(
                                    tab_id,
                                    next_offset,
                                    page_size,
                                    from_end,
                                    cx,
                                );
                            }
                            cx.stop_propagation();
                        }),
                    ),
                )
                .child(
                    data_editor_page_button("⏭", can_last, colors).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if can_last {
                                match last_page_offset {
                                    Some(offset) => {
                                        this.sync_data_page_input_value(
                                            offset, page_size, false, window, cx,
                                        );
                                        this.request_data_editor_pagination(
                                            tab_id, offset, page_size, false, cx,
                                        );
                                    }
                                    None => {
                                        this.sync_data_page_input_value(
                                            0, page_size, true, window, cx,
                                        );
                                        this.request_data_editor_pagination(
                                            tab_id, 0, page_size, true, cx,
                                        );
                                    }
                                }
                            }
                            cx.stop_propagation();
                        }),
                    ),
                ),
        )
}

fn data_page_limit(limit: u64) -> u64 {
    limit.max(1)
}

fn data_page_number(offset: u64, limit: u64) -> u64 {
    offset / data_page_limit(limit) + 1
}

/// 精确总数已知时，末页从正向页边界开始，避免反向切页导致首页只剩余数行。
fn data_last_page_offset(total_rows: u64, limit: u64) -> u64 {
    total_rows.saturating_sub(1) / data_page_limit(limit) * data_page_limit(limit)
}

fn data_page_offset_for_page(page_no: u64, limit: u64) -> u64 {
    page_no
        .saturating_sub(1)
        .saturating_mul(data_page_limit(limit))
}

/// 页码输入框。`page_no` 为 `None` 表示正在从末尾倒推且总页数未知：
/// 输入框留空并显示「末页」占位，用户输入页码即回到从起始端分页。
fn data_editor_page_input(
    page_no: Option<u64>,
    input: Entity<InputState>,
    colors: UiColors,
    window: &mut Window,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let expected = page_no.map(|page_no| page_no.to_string()).unwrap_or_default();
    let placeholder: SharedString = if page_no.is_some() {
        SharedString::default()
    } else {
        tr("app.pagination.last_short")
    };
    // 值和占位一起切换：只在显示内容变化时更新，避免每帧 notify 造成重绘循环。
    agent_surface::sync_surface_input_value(&input, &expected, Some(placeholder), window, cx);
    let field = agent_surface::surface_input(
        "data-page-input",
        tr("app.pagination.page_number"),
        input,
        true,
        20,
        |this, text, window, cx| {
            this.apply_data_page_input(text.to_string(), window, cx);
        },
        cx,
    )
    .appearance(false)
    .focus_bordered(false)
    .w_full()
    .h_full()
    .px_0()
    .text_size(ui_text_size(12.))
    .text_color(colors.text);
    div()
        .h(px(22.))
        .w(px(48.))
        .rounded(colors.radius * 0.5)
        .bg(colors.input_bg)
        .border_1()
        .border_color(colors.border_soft)
        .flex()
        .items_center()
        .justify_center()
        .cursor_text()
        .text_color(colors.text)
        .child(field)
}

fn data_editor_change_status(
    tab_id: TabId,
    count: usize,
    open: bool,
    submitting: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let accent = if colors.is_dark {
        rgb(0x8ab4ff)
    } else {
        rgb(0x1a73e8)
    };
    div()
        .h(px(26.))
        .flex_1()
        .min_w(px(0.))
        .rounded(colors.radius * 0.5)
        .border_1()
        .border_color(if open { accent } else { colors.border_soft })
        .bg(if open {
            if colors.is_dark {
                rgb(0x182235)
            } else {
                rgb(0xeaf2ff)
            }
        } else if colors.is_dark {
            rgb(0x111418)
        } else {
            rgb(0xf8fafc)
        })
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .overflow_hidden()
        .cursor_pointer()
        .text_size(ui_text_size(12.))
        .text_color(if open { accent } else { colors.text })
        .hover(move |style| style.bg(colors.hover))
        .child(app_icon(
            AppIcon::List,
            14.,
            if open { accent } else { colors.muted },
        ))
        .child(
            div()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(if submitting {
                    tr("app.data.pending.submitting").replace("%{count}", &count.to_string())
                } else {
                    tr("app.data.pending.count").replace("%{count}", &count.to_string())
                }),
        )
        .child(
            div()
                .ml_auto()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(if open {
                    tr("app.data.sql.collapse")
                } else {
                    tr("app.data.sql.view")
                }),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.toggle_data_change_sql_preview(tab_id, cx);
                cx.stop_propagation();
            }),
        )
}

fn data_change_sql_preview_drawer(
    tab_id: TabId,
    sql: &str,
    is_local_file: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let sql_for_copy = sql.to_string();
    let mut sql_lines = div()
        .flex()
        .flex_col()
        .gap_1()
        .font_family(crate::PLATFORM_MONOSPACE_FONT)
        .text_size(ui_text_size(11.))
        .line_height(ui_text_size(17.))
        .text_color(colors.text);
    for line in sql.lines() {
        sql_lines = sql_lines.child(div().child(line.to_string()));
    }

    div()
        .occlude()
        .border_t_1()
        .border_color(colors.border)
        .bg(if colors.is_dark {
            rgb(0x101418)
        } else {
            rgb(0xf7f9fc)
        })
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .h(px(32.))
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(colors.border_soft)
                .text_size(ui_text_size(12.))
                .text_color(colors.text)
                .child(app_icon(AppIcon::List, 14., colors.muted))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(if is_local_file {
                            tr("app.data.local_file.pending_title")
                        } else {
                            tr("app.data.sql.pending_title")
                        }),
                )
                .child(div().flex_1())
                .when(!is_local_file, |this| {
                    this.child(
                        data_editor_footer_icon_button(AppIcon::Copy, tr("app.data.sql.copy_pending"), true, colors)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        sql_for_copy.clone(),
                                    ));
                                    this.show_message(tr("app.data.sql.pending_copied").as_ref(), AppMessageKind::Success, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                })
                .child(
                    data_editor_footer_icon_button(AppIcon::Close, tr("app.data.sql.collapse"), true, colors)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.toggle_data_change_sql_preview(tab_id, cx);
                                cx.stop_propagation();
                            }),
                        ),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .px_3()
                .py_2()
                .child(sql_lines),
        )
}

fn data_search_bar(
    tab_id: TabId,
    input: Entity<InputState>,
    matches: &[DataSearchMatch],
    active_match: Option<DataSearchMatch>,
    highlight_all: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let match_count = matches.len();
    let match_label = data_search_match_label(matches, active_match);
    let search_field = agent_surface::surface_input(
        "data-search-input",
        tr("app.data.search.label"),
        input.clone(),
        true,
        512,
        move |this, text, _window, cx| {
            this.update_data_search_query(text.to_string(), cx);
        },
        cx,
    );
    let close_key = agent_surface::register_surface_button(
        "data-search-close",
        tr("app.common.close"),
        true,
        move |this, window, cx| {
            this.close_data_search_panel(tab_id, window, cx);
        },
        cx,
    );
    let next_key = agent_surface::register_surface_button(
        "data-search-next",
        tr("app.data.search.next"),
        match_count > 0,
        move |this, _window, cx| {
            this.select_next_data_search_match(tab_id, cx);
        },
        cx,
    );
    let highlight_key = agent_surface::register_surface_button(
        "data-search-highlight",
        match_label.clone(),
        match_count > 0,
        move |this, _window, cx| {
            this.toggle_data_search_highlight_all(tab_id, cx);
        },
        cx,
    );
    div()
        .relative()
        .occlude()
        .h(px(30.))
        .w_full()
        .border_t_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(12.))
        .text_color(colors.text)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .size(px(20.))
                .rounded(colors.radius * 0.5)
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui_text_size(15.))
                .text_color(colors.muted)
                .hover(move |style| style.bg(colors.hover))
                .child(app_icon(AppIcon::Close, 14., colors.muted))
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
                ),
        )
        .child(
            div()
                .h(px(22.))
                .w(px(520.))
                .rounded(colors.radius * 0.5)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.input_bg)
                .px_2()
                .flex()
                .items_center()
                .gap_1()
                .child(app_icon(AppIcon::Search, 13., colors.muted))
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(tr("app.data.search.label")),
                )
                .child(
                    search_field
                        .appearance(false)
                        .focus_bordered(false)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(12.)),
                ),
        )
        .child(
            data_search_button(tr("app.data.search.next"), match_count > 0, false, colors).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(
                        &next_key,
                        &serde_json::Value::Null,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }),
            ),
        )
        .child(
            data_search_button(match_label, match_count > 0, highlight_all, colors).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if match_count > 0 {
                        this.run_surface_handler(
                            &highlight_key,
                            &serde_json::Value::Null,
                            window,
                            cx,
                        );
                    }
                    cx.stop_propagation();
                }),
            ),
        )
}

fn data_search_button(
    label: impl Into<SharedString>,
    enabled: bool,
    active: bool,
    colors: UiColors,
) -> Div {
    let label = label.into();
    let active_border = if colors.is_dark {
        rgb(0x5b8cff)
    } else {
        rgb(0x2f6fed)
    };
    let active_bg = if colors.is_dark {
        rgb(0x1f2d46)
    } else {
        rgb(0xe7f0ff)
    };
    div()
        .h(px(22.))
        .px_3()
        .rounded(colors.radius * 0.5)
        .border_1()
        .border_color(if active && enabled {
            active_border
        } else {
            colors.border
        })
        .bg(if active && enabled {
            active_bg
        } else {
            colors.panel_alt
        })
        .text_size(ui_text_size(12.))
        .text_color(if active && enabled {
            active_border
        } else if enabled {
            colors.text
        } else {
            colors.muted
        })
        .opacity(if enabled { 1.0 } else { 0.45 })
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .child(label)
        .hover(move |style| {
            if enabled {
                style.bg(colors.hover)
            } else {
                style
            }
        })
}

fn data_editor_sql_input(
    sql: String,
    input: Entity<InputState>,
    colors: UiColors,
    window: &mut Window,
    cx: &mut Context<NavicatMain>,
) -> Div {
    agent_surface::sync_surface_input_value(&input, &sql, None, window, cx);
    let input_for_copy = input.clone();
    let field = agent_surface::surface_input(
        "data-filter-sql-input",
        tr("app.data.sql.filter_sql"),
        input,
        true,
        32_000,
        |this, text, _window, cx| {
            this.update_data_editor_sql_text(text.to_string(), cx);
        },
        cx,
    )
    .appearance(false)
    .focus_bordered(false)
    .w_full()
    .h_full()
    .text_size(ui_text_size(12.))
    .font_family(crate::PLATFORM_MONOSPACE_FONT);

    div()
        .h(px(26.))
        .flex_1()
        .min_w(px(0.))
        .rounded(colors.radius * 0.5)
        .border_1()
        .border_color(colors.border_soft)
        .bg(if colors.is_dark {
            rgb(0x111418)
        } else {
            rgb(0xf8fafc)
        })
        .px_3()
        .flex()
        .items_center()
        .gap_1()
        .overflow_hidden()
        .text_size(ui_text_size(12.))
        .text_color(colors.muted)
        .child(
            data_editor_footer_button("⧉", tr("app.data.sql.copy"), true, colors).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        input_for_copy.read(cx).value().to_string(),
                    ));
                    this.show_message(tr("app.data.sql.copied").as_ref(), AppMessageKind::Success, cx);
                    cx.stop_propagation();
                }),
            ),
        )
        .child(field)
}

fn data_editor_sql_strip(
    sql: String,
    selection: SqlTextSelection,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let sql_for_copy = sql.clone();
    let sql_for_down = sql.clone();
    let sql_for_move = sql.clone();
    let sql_for_bounds = sql.clone();
    let sql_for_canvas = sql.clone();
    let view = cx.entity().downgrade();
    let selection_for_canvas = selection.clone();

    div()
        .h(px(26.))
        .flex_1()
        .min_w(px(0.))
        .rounded(colors.radius * 0.5)
        .border_1()
        .border_color(colors.border_soft)
        .bg(if colors.is_dark {
            rgb(0x111418)
        } else {
            rgb(0xf8fafc)
        })
        .px_3()
        .flex()
        .items_center()
        .gap_1()
        .overflow_hidden()
        .text_size(ui_text_size(12.))
        .text_color(colors.muted)
        .child(
            data_editor_footer_button("⧉", tr("app.data.sql.copy"), true, colors).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(sql_for_copy.clone()));
                    this.show_message(tr("app.data.sql.copied").as_ref(), AppMessageKind::Success, cx);
                    cx.stop_propagation();
                }),
            ),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .child(
                            canvas(
                                move |bounds, _, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        let mut changed = false;
                                        if this.data_sql_footer_selection.text != sql_for_bounds {
                                            this.data_sql_footer_selection.text =
                                                sql_for_bounds.clone();
                                            this.data_sql_footer_selection.anchor = 0;
                                            this.data_sql_footer_selection.cursor = 0;
                                            this.data_sql_footer_selection.selecting = false;
                                            changed = true;
                                        }
                                        if this.data_sql_footer_selection.bounds.as_ref()
                                            != Some(&bounds)
                                        {
                                            this.data_sql_footer_selection.bounds =
                                                Some(bounds.clone());
                                            changed = true;
                                        }
                                        if changed {
                                            cx.notify();
                                        }
                                    });
                                    bounds
                                },
                                move |bounds, _, window, _| {
                                    if let Some((start, end)) =
                                        selection_for_canvas.selected_range()
                                    {
                                        let start = sql_prefix_char_count(&sql_for_canvas, start);
                                        let end = sql_prefix_char_count(&sql_for_canvas, end);
                                        let x = bounds.left() + sql_selection_char_width() * start;
                                        let width = sql_selection_char_width() * (end - start);
                                        window.paint_quad(gpui::fill(
                                            Bounds::new(
                                                point(x, bounds.top()),
                                                size(width, bounds.size.height),
                                            ),
                                            hsla(211. / 360., 0.83, 0.52, 0.35),
                                        ));
                                    }
                                },
                            )
                            .size_full(),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(sql),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        if event.click_count >= 2 {
                            this.select_all_footer_sql(&sql_for_down, cx);
                        } else {
                            this.start_footer_sql_selection(&sql_for_down, event.position, cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                    if event.dragging() {
                        this.update_footer_sql_selection(&sql_for_move, event.position, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        this.finish_footer_sql_selection(cx);
                        cx.stop_propagation();
                    }),
                ),
        )
}

fn data_editor_footer_button(
    label: impl Into<SharedString>,
    tooltip: impl Into<SharedString>,
    enabled: bool,
    colors: UiColors,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    let tooltip: SharedString = tooltip.into();
    div()
        .id(gpui::ElementId::Name(tooltip.clone()))
        .size(px(24.))
        .rounded(colors.radius * 0.5)
        .flex()
        .items_center()
        .justify_center()
        .text_size(ui_text_size(15.))
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(if enabled { colors.text } else { colors.muted })
        .hover(move |style| {
            style
                .bg(colors.hover)
                .text_color(if enabled { colors.text } else { colors.muted })
        })
        .when(enabled, |this| this.cursor_pointer())
        .tooltip({
            let tooltip = tooltip.clone();
            move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .child(label)
}

fn data_editor_footer_icon_button(
    icon: AppIcon,
    tooltip: impl Into<SharedString>,
    enabled: bool,
    colors: UiColors,
) -> Stateful<Div> {
    let tooltip = tooltip.into();
    let icon_color = if enabled { colors.text } else { colors.muted };
    div()
        .id(tooltip.clone())
        .size(px(24.))
        .rounded(colors.radius * 0.5)
        .flex()
        .items_center()
        .justify_center()
        .opacity(if enabled { 1.0 } else { 0.48 })
        .hover(move |style| {
            if enabled {
                style.bg(colors.hover)
            } else {
                style
            }
        })
        .when(enabled, |this| this.cursor_pointer())
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(app_icon(icon, 15., icon_color))
}

/// 「编辑即提交」开关：默认关闭，每个数据标签独立，关闭标签即复位。
fn data_editor_auto_commit_switch(
    tab_id: TabId,
    checked: bool,
    interactive: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .flex_none()
        .h(px(24.))
        .flex()
        .items_center()
        .gap_1()
        .opacity(if interactive { 1.0 } else { 0.48 })
        .child(
            agent_surface::surface_switch(
                SharedString::from(format!("data-auto-commit:{}", tab_id.0)),
                tr("app.data.action.auto_commit"),
                checked,
                interactive,
                move |this, enabled, _window, cx| {
                    if interactive {
                        this.set_data_auto_commit(tab_id, enabled, cx);
                    }
                },
                cx,
            )
            .tooltip(tr("app.data.action.auto_commit_tooltip")),
        )
        .child(
            div()
                .whitespace_nowrap()
                .text_size(ui_text_size(11.))
                .text_color(if checked { colors.text } else { colors.muted })
                .child(tr("app.data.action.auto_commit")),
        )
}

/// 「计算总数」按钮：未统计时显示操作文案，统计后原地显示当前筛选条件下的总行数。
fn data_editor_total_rows_button(
    tab_id: TabId,
    total_rows: Option<u64>,
    counting: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let label: SharedString = if counting {
        tr("app.data.total.counting")
    } else if let Some(count) = total_rows {
        tr("app.data.total.rows")
            .replace("%{count}", &count.to_string())
            .into()
    } else {
        tr("app.data.total.calculate")
    };
    let tooltip: SharedString = if total_rows.is_some() {
        tr("app.data.total.recalculate")
    } else {
        tr("app.data.total.tooltip")
    };
    let id = SharedString::from(format!("data-total-rows:{}", tab_id.0));
    let total_key = agent_surface::register_surface_button(
        id.clone(),
        label.clone(),
        !counting,
        move |this, _window, cx| {
            if !counting {
                this.request_data_total_rows(tab_id, cx);
            }
        },
        cx,
    );
    data_search_button(label, !counting, false, colors)
        .id(gpui::ElementId::Name(id))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.run_surface_handler(&total_key, &serde_json::Value::Null, window, cx);
                cx.stop_propagation();
            }),
        )
}

fn data_editor_page_button(label: &'static str, enabled: bool, colors: UiColors) -> Div {
    div()
        .size(px(22.))
        .rounded(colors.radius * 0.5)
        .flex()
        .items_center()
        .justify_center()
        .text_size(ui_text_size(13.))
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(if enabled { colors.text } else { colors.muted })
        .when(enabled, |this| {
            this.cursor_pointer()
                .hover(move |style| style.bg(colors.hover))
        })
        .child(label)
}

fn center_message(text: impl Into<String>, colors: UiColors) -> Div {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .text_size(ui_text_size(15.))
        .text_color(colors.muted)
        .child(text.into())
}

fn center_loading_message(text: impl Into<String>, colors: UiColors) -> Div {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .text_size(ui_text_size(15.))
        .text_color(colors.muted)
        .child(loading_spinner_with_color(20., colors.muted))
        .child(text.into())
}

/// 列表内联加载行：小号转圈 + 次要文字，和列表空态文字区分开。
fn inline_loading_row(text: impl Into<String>, colors: UiColors) -> Div {
    div()
        .p_4()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(12.))
        .text_color(colors.muted)
        .child(loading_spinner_with_color(14., colors.muted))
        .child(text.into())
}

#[cfg(test)]
mod data_page_advance_tests {
    use fluxdb_core::{CellValue, Column, DataPage, Row};

    fn page(offset: u64, limit: u64, rows: usize, has_more: bool, incomplete: bool) -> DataPage {
        DataPage {
            columns: vec![Column {
                name: "id".into(),
                type_name: Some("int".into()),
                nullable: false,
                primary_key: true,
                comment: None,
            }],
            rows: (0..rows)
                .map(|index| Row {
                    values: vec![CellValue::I64((offset + index as u64) as i64)],
                })
                .collect(),
            offset,
            limit,
            has_more,
            incomplete: incomplete.then(|| fluxdb_core::PageIncomplete {
                reason: "预算不足".into(),
            }),
        }
    }

    /// 配置页大小 100、实际只消费 20 行：下一页必须从 20 继续，不能跳到 100。
    #[test]
    fn truncated_short_page_advances_from_consumed_rows() {
        let page = page(0, 100, 20, false, true);
        assert_eq!(page.next_offset(), 20);
        assert_ne!(page.next_offset(), page.offset + page.limit);
        let can_next = page.has_more || page.incomplete.is_some();
        assert!(can_next, "截断的短页仍可继续翻页");
    }

    /// 普通完整页保持原行为：按行数推进。
    #[test]
    fn complete_full_page_advances_by_rows() {
        let page = page(100, 100, 100, true, false);
        assert_eq!(page.next_offset(), 200);
        assert!(page.has_more);
    }

    /// 最后一页没有更多内容：不可继续。
    #[test]
    fn last_page_disables_next() {
        let page = page(200, 100, 13, false, false);
        assert!(!(page.has_more || page.incomplete.is_some()));
    }

    /// 110 行、每页 100：末页必须从 100 开始（10 行），不能从末尾倒切 100 行。
    #[test]
    fn last_page_offset_aligns_to_forward_page_boundary() {
        assert_eq!(super::data_last_page_offset(110, 100), 100);
        assert_eq!(super::data_last_page_offset(200, 100), 100);
        assert_eq!(super::data_last_page_offset(100, 100), 0);
        assert_eq!(super::data_last_page_offset(0, 100), 0);
    }
}
