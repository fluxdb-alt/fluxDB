// ER 关系面板与表单渲染；行为与状态编排分别见 model.rs/form.rs。

/// 本地逻辑关系列表。它是画布上的非模态右侧面板：不改变画布 scope，也不因普通画布
/// 点击关闭；关闭只由标题栏按钮完成。列表数据来自应用层 service 的后台读取缓存。

fn er_relationship_panel(
    tab_id: TabId,
    this: &mut NavicatMain,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let loading = this.er_relationship_loading.contains(&tab_id);
    let error = this.er_relationship_errors.get(&tab_id).cloned();
    let relationships = this.er_relationships.get(&tab_id).cloned().unwrap_or_default();
    if this.er_relationship_form_open.contains(&tab_id) {
        this.ensure_er_relationship_form_controls(tab_id, window, cx);
    }
    let close_tab = tab_id;
    let panel_focus = this.er_relationship_panel_focus.entry(tab_id)
        .or_insert_with(|| cx.focus_handle()).clone();
    // 面板宽度可拖动（左缘），按 tab 记忆。默认 560，受 ER 内容区可用宽度约束：
    // 可用空间小（窄窗）则收缩，大窗口允许拖宽到 MAX（约 800）。
    let available_w = this.er_canvas.borrow().er_canvas_sizes.get(&tab_id).copied().unwrap_or((960.0, 640.0)).0;
    let panel_width = clamp_er_rel_panel_width(
        this.er_relationship_panel_width.get(&tab_id).copied().unwrap_or(ER_REL_PANEL_DEFAULT_W),
        available_w,
    );
    let mut panel = div()
        .absolute()
        .top(px(0.))
        .right(px(0.))
        .bottom(px(0.))
        .w(px(panel_width))
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(colors.border_soft)
        .bg(colors.panel_bg)
        .shadow_lg()
        // 抽屉是不透明全高浮层：屏蔽其后方（画布字段行/端口/连线）的鼠标命中，
        // 否则鼠标停在面板上时下方字段行仍被判定为 hover（背景高亮、端口圆点、tooltip
        // 都会误亮）。面板自身子元素在其前方，交互与滚动不受影响。
        .occlude()
        .track_focus(&panel_focus)
        .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
            let key = event.keystroke.key.as_str();
            if key == "escape" {
                if !this.er_relationship_form_open.remove(&tab_id) {
                    this.er_relationship_panel_open.remove(&tab_id);
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if this.er_relationship_form_open.contains(&tab_id) { return; }
            let Some(relationships) = this.er_relationships.get(&tab_id) else { return; };
            if relationships.is_empty() { return; }
            let selected = this.er_relationship_panel_selected.get(&tab_id)
                .and_then(|id| id.as_ref())
                .and_then(|id| relationships.iter().position(|rel| rel.id == *id));
            let index = match key {
                "Down" => Some(selected.map(|i| (i + 1).min(relationships.len() - 1)).unwrap_or(0)),
                "Up" => Some(selected.map(|i| i.saturating_sub(1)).unwrap_or(0)),
                "Enter" | "Return" => {
                    if let Some(rel) = selected.and_then(|i| relationships.get(i)).cloned() {
                        this.er_begin_edit_relationship(tab_id, &rel, window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }
                    return;
                }
                _ => None,
            };
            if let Some(index) = index {
                let id = relationships[index].id.clone();
                this.er_relationship_panel_selected.insert(tab_id, Some(id));
                cx.stop_propagation();
                cx.notify();
            }
        }))
        // 拦截面板区域内鼠标按下/松开，避免穿透到下方画布触发平移/拖动（面板是兄弟浮层，
        // 若不消费按下，按住移动会带动底下 ER 画布）。内部控件在子层先命中，不受此影响。
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                // 表单中的下拉点击不一定 prevent_default；打开表单时不要让面板
                // 抢走焦点，否则搜索和选项确认会失效。
                if !this.er_relationship_form_open.contains(&tab_id) && !window.default_prevented() {
                    panel_focus.focus(window, cx);
                }
                cx.stop_propagation();
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            |_, _, cx| cx.stop_propagation(),
        );

    let form_open = this.er_relationship_form_open.contains(&tab_id);
    let editing = this
        .er_relationship_form_editing
        .get(&tab_id)
        .and_then(|id| id.as_ref())
        .is_some();
    let close_key = agent_surface::register_surface_button(
        "er-rel-close",
        tr("app.er_relationship.close_panel"),
        true,
        move |this, _window, cx| {
            this.er_relationship_panel_resize_start = None;
            this.er_relationship_panel_open.remove(&close_tab);
            cx.notify();
        },
        cx,
    );
    let new_key = if form_open {
        String::new()
    } else {
        let enabled = !loading && this.er_group_has_tables(tab_id);
        agent_surface::register_surface_button(
            "er-rel-new",
            tr("app.er_relationship.new"),
            enabled,
            move |this, window, cx| {
                this.er_relationship_form_open.insert(tab_id);
                this.er_prepare_new_relationship_form(tab_id, window, cx);
                cx.notify();
            },
            cx,
        )
    };
    let back_key = if form_open {
        agent_surface::register_surface_button(
            "er-rel-new",
            tr("app.er_relationship.back_to_list"),
            true,
            move |this, _window, cx| {
                this.er_relationship_form_open.remove(&tab_id);
                cx.notify();
            },
            cx,
        )
    } else {
        String::new()
    };
    let accent = er_accent_color(cx);
    let header_title = if form_open {
        if editing {
            tr("app.er_relationship.edit_title")
        } else {
            tr("app.er_relationship.new_title")
        }
    } else {
        tr("app.er_relationship.title")
    };
    let mut header = div()
        .h(px(52.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(14.))
        .border_b_1()
        .border_color(colors.border_soft)
        .bg(colors.panel_bg)
        .child(
            div()
                .size(px(28.))
                .flex_none()
                .rounded(colors.radius)
                .bg(accent.opacity(0.12))
                .border_1()
                .border_color(accent.opacity(0.22))
                .flex()
                .items_center()
                .justify_center()
                .child(app_icon(AppIcon::Link, 14., accent)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(header_title),
                )
                .when(!form_open, |col| {
                    col.child(
                        div()
                            .text_size(ui_text_size(10.5))
                            .text_color(colors.muted)
                            .child(
                                tr("app.er_relationship.count")
                                    .replace("%{count}", &relationships.len().to_string()),
                            ),
                    )
                }),
        );
    if form_open {
        header = header.child(
            Button::new(("er-rel-new", tab_id.0))
                .secondary()
                .small()
                .child(app_icon(AppIcon::ChevronLeft, 13., colors.muted))
                .label(tr("app.er_relationship.back_to_list"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(
                        &back_key,
                        &serde_json::Value::Null,
                        window,
                        cx,
                    );
                })),
        );
    } else {
        header = header.child(
            Button::new(("er-rel-new", tab_id.0))
                .primary()
                .small()
                .child(app_icon(AppIcon::Plus, 13., colors.panel_bg))
                .label(tr("app.er_relationship.new"))
                .disabled(loading || !this.er_group_has_tables(tab_id))
                .on_click(cx.listener({
                    let new_key = new_key.clone();
                    move |this, _, window, cx| {
                        this.run_surface_handler(
                            &new_key,
                            &serde_json::Value::Null,
                            window,
                            cx,
                        );
                    }
                })),
        );
    }
    header = header.child(
        Button::new(("er-rel-close", tab_id.0))
            .ghost()
            .small()
            .tooltip(tr("app.er_relationship.close_panel"))
            .child(app_icon(AppIcon::Close, 15., colors.muted))
            .on_click(cx.listener(move |this, _, window, cx| {
                // 关闭面板：清理拖拽起点，避免下次打开残留旧状态。
                this.run_surface_handler(
                    &close_key,
                    &serde_json::Value::Null,
                    window,
                    cx,
                );
            })),
    );
    panel = panel.child(header);

    // 结构刷新重绑待处理项横幅（§5.2/D9）：unresolved/同名重建/缺列，人工重绑（编辑关系）。
    let pending = this.er_rebind_pending.get(&tab_id).cloned().unwrap_or_default();
    if !this.er_relationship_form_open.contains(&tab_id) && !pending.is_empty() {
        let mut pending_box = div()
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(colors.border_soft)
            .bg(colors.warning.opacity(0.14))
            .flex()
            .flex_col()
            .gap(px(4.));
        pending_box = pending_box.child(
            div()
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if colors.is_dark { colors.warning } else { colors.warning })
                .child(
                    tr("app.er_relationship.pending_count")
                        .replace("%{count}", &pending.len().to_string()),
                ),
        );
        for item in pending.iter().take(4) {
            let (side, reason) = er_rebind_pending_display(&item.endpoint);
            pending_box = pending_box.child(
                div()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(
                        tr("app.er_relationship.pending_item")
                            .replace("%{side}", side.as_str())
                            .replace("%{id}", &item.rel_id)
                            .replace("%{reason}", reason.as_str())
                            .replace("%{kind}", &item.kind),
                    ),
            );
        }
        if pending.len() > 4 {
            pending_box = pending_box.child(
                div()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                .child(
                    tr("app.er_relationship.pending_rest")
                        .replace("%{count}", &(pending.len() - 4).to_string()),
                ),
            );
        }
        panel = panel.child(pending_box);
    }

    if form_open {
        if let Some(error) = this.er_relationship_errors.get(&tab_id).cloned() {
            panel = panel.child(
                div()
                    .flex_none()
                    .px(px(14.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(colors.border_soft)
                    .bg(colors.danger.opacity(if colors.is_dark { 0.18 } else { 0.08 }))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(app_icon(AppIcon::TriangleAlert, 13., colors.danger))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(ui_text_size(11.))
                            .text_color(colors.danger)
                            .child(error),
                    ),
            );
        }
        // 表单内容可滚动，底部操作区固定，长表单也能随时提交/取消。
        panel = panel.child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .bg(colors.canvas_bg)
                .child(er_relationship_form(tab_id, this, colors, cx)),
        );
        panel = panel.child(er_relationship_form_footer(tab_id, this, colors, cx));
    }

    if !form_open
        && let Some(original) = this.er_relationship_delete_undo.get(&tab_id).cloned()
    {
        let undo_tab = tab_id;
        let mut restore = original.clone();
        restore.review.state = fluxdb_core::ErReviewState::Proposed;
        restore.review.confirmed_revision = None;
        restore.review.confirmed_by = None;
        let scope = this.er_relationship_scope_keys.get(&tab_id).cloned().unwrap_or_default();
        panel = panel.child(
            div().px(px(12.)).py(px(6.)).border_b_1().border_color(colors.border_soft)
                .child(Button::new(("er-undo-delete", tab_id.0)).secondary().xsmall()
                    .label(tr("app.er_relationship.restore_deleted"))
                    .disabled(loading)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_er_relationship_command(undo_tab,
                            AppCommand::CreateErRelationship { scope_key: scope.clone(), relationship: restore.clone() }, cx);
                    }))),
        );
    }

    if form_open {
        // 表单打开时只显示表单，列表不叠加在下方。
    } else if loading {
        panel = panel.child(inline_loading_row(tr("app.er_relationship.loading"), colors));
    } else if let Some(error) = error {
        let retry_key = agent_surface::register_surface_button(
            "er-rel-retry-list",
            tr("app.common.retry"),
            true,
            move |this, _window, cx| {
                this.retry_er_relationships(tab_id, cx);
            },
            cx,
        );
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .px(px(14.))
                .py(px(16.))
                .child(div().text_size(ui_text_size(12.)).text_color(colors.danger).child(error))
                .child(
                    Button::new(("er-rel-retry-list", tab_id.0))
                        .secondary()
                        .small()
                        .label(tr("app.common.retry"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_surface_handler(
                                &retry_key,
                                &serde_json::Value::Null,
                                window,
                                cx,
                            );
                        })),
                ),
        );
    } else if relationships.is_empty() {
        panel = panel.child(
            div()
                .flex_1()
                .min_h(px(0.))
                .px(px(20.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(app_icon(AppIcon::Link, 26., colors.muted))
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .text_center()
                        .child(tr("app.er_relationship.empty")),
                )
                .child(
                    Button::new(("er-rel-empty-new", tab_id.0))
                        .primary()
                        .small()
                        .child(app_icon(AppIcon::Plus, 13., colors.panel_bg))
                        .label(tr("app.er_relationship.new"))
                        .disabled(
                            loading || !this.er_group_has_tables(tab_id),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_surface_handler(
                                &new_key,
                                &serde_json::Value::Null,
                                window,
                                cx,
                            );
                        })),
                ),
        );
    } else {
        let mut list = div()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .bg(colors.canvas_bg)
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.));
        for relationship in relationships {
            let edit_relationship = relationship.clone();
            let relationship_id = relationship.id.clone();
            let relationship_revision = relationship.revision;
            let scope_key = this
                .er_relationship_scope_keys
                .get(&tab_id)
                .cloned()
                .unwrap_or_default();
            let busy = loading;
            let delete_pending = this
                .er_relationship_delete_pending
                .get(&tab_id)
                .is_some_and(|(id, revision)| {
                    id == &relationship_id && *revision == relationship_revision
                });
            let needs_rebuild_review = er_relationship_needs_rebuild_review(this, tab_id, &relationship_id);
            let unresolved = relationship.validity.state == fluxdb_core::ErValidityState::Unresolved
                || this.er_rebind_pending.get(&tab_id).is_some_and(|items| items.iter().any(|item| {
                    item.rel_id == relationship_id && (item.endpoint.contains("缺列") || item.endpoint.contains("实体未找到"))
                }));
            let state = if unresolved {
                (tr("app.er_relationship.state_unresolved"), colors.danger)
            } else if needs_rebuild_review {
                (tr("app.er_relationship.state_rebuild"), colors.warning)
            } else { match relationship.review.state {
                fluxdb_core::ErReviewState::Proposed => {
                    (tr("app.er_relationship.state_proposed"), colors.muted)
                }
                fluxdb_core::ErReviewState::Confirmed => {
                    (tr("app.er_relationship.state_confirmed"), colors.success)
                }
                fluxdb_core::ErReviewState::Rejected => {
                    (tr("app.er_relationship.state_rejected"), colors.danger)
                }
            }};
            let pair_labels: Vec<String> = relationship
                .column_pairs
                .iter()
                .map(|pair| er_relationship_pair_label(this, tab_id, &relationship, pair))
                .collect();
            let left_name = this
                .er_form_table_by_id(tab_id, Some(&relationship.left_entity))
                .map(|table| table.reference.display())
                .unwrap_or_else(|| relationship.left_entity.clone());
            let right_name = this
                .er_form_table_by_id(tab_id, Some(&relationship.right_entity))
                .map(|table| table.reference.display())
                .unwrap_or_else(|| relationship.right_entity.clone());
            // 高亮：点击画布逻辑边后定位到该关系。
            let rel_selected = this
                .er_relationship_panel_selected
                .get(&tab_id)
                .and_then(|sel| sel.as_ref())
                == Some(&relationship_id);
            let rel_click_tab = tab_id;
            let rel_click_id = relationship_id.clone();
            let mut pair_box = div()
                .rounded(colors.radius)
                .bg(colors.canvas_bg)
                .px(px(8.))
                .py(px(6.))
                .flex()
                .flex_col()
                .gap(px(3.));
            for label in pair_labels.iter().take(3) {
                pair_box = pair_box.child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.text)
                        .child(label.clone()),
                );
            }
            let extra_pairs = pair_labels.len().saturating_sub(3);
            if extra_pairs > 0 {
                pair_box = pair_box.child(
                    div()
                        .text_size(ui_text_size(10.))
                        .text_color(colors.muted)
                        .child(
                            tr("app.er_relationship.pairs_more")
                                .replace("%{count}", &extra_pairs.to_string()),
                        ),
                );
            }
            let actions = if delete_pending {
                let cancel_tab = tab_id;
                let cancel_id = relationship_id.clone();
                let confirm_scope = scope_key.clone();
                let confirm_id = relationship_id.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(colors.border_soft)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(ui_text_size(10.))
                            .text_color(colors.danger)
                            .child(tr("app.er_relationship.delete_hint")),
                    )
                    .child(
                        Button::new(format!("er-rel-delete-cancel-{}-{}", tab_id.0, cancel_id))
                            .ghost()
                            .xsmall()
                            .label(tr("app.common.cancel"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.er_relationship_delete_pending.remove(&cancel_tab);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(format!("er-rel-delete-confirm-{}-{}", tab_id.0, confirm_id))
                            .danger()
                            .xsmall()
                            .label(tr("app.er_relationship.confirm_delete"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.run_er_relationship_command(
                                    tab_id,
                                    AppCommand::DeleteErRelationship {
                                        scope_key: confirm_scope.clone(),
                                        id: confirm_id.clone(),
                                        expected_revision: relationship_revision,
                                    },
                                    cx,
                                );
                            })),
                    )
            } else {
                let pending_tab = tab_id;
                let pending_id = relationship_id.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(colors.border_soft)
                    .child(
                        Button::new(format!("er-rel-edit-{}-{}", tab_id.0, relationship_id))
                            .ghost()
                            .xsmall()
                            .child(app_icon(AppIcon::Edit, 12., colors.muted))
                            .label(tr("app.cell_detail.edit"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.er_begin_edit_relationship(
                                    tab_id,
                                    &edit_relationship,
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(format!("er-rel-confirm-{}-{}", tab_id.0, relationship_id))
                            .ghost()
                            .xsmall()
                            .child(app_icon(AppIcon::Check, 12., colors.success))
                            .label(tr("app.er_relationship.confirm"))
                            .disabled(
                                busy
                                    || unresolved
                                    || relationship.review.state
                                        == fluxdb_core::ErReviewState::Confirmed,
                            )
                            .on_click(cx.listener({
                                let scope_key = scope_key.clone();
                                let relationship_id = relationship_id.clone();
                                move |this, _, _, cx| {
                                    this.run_er_relationship_command(
                                        tab_id,
                                        AppCommand::ConfirmErRelationship {
                                            scope_key: scope_key.clone(),
                                            id: relationship_id.clone(),
                                            expected_revision: relationship_revision,
                                            by: "user".into(),
                                        },
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new(format!("er-rel-reject-{}-{}", tab_id.0, relationship_id))
                            .ghost()
                            .xsmall()
                            .child(app_icon(AppIcon::CircleSlash, 12., colors.muted))
                            .label(tr("app.er_relationship.reject"))
                            .disabled(
                                busy
                                    || relationship.review.state
                                        == fluxdb_core::ErReviewState::Rejected,
                            )
                            .on_click(cx.listener({
                                let scope_key = scope_key.clone();
                                let relationship_id = relationship_id.clone();
                                move |this, _, _, cx| {
                                    this.run_er_relationship_command(
                                        tab_id,
                                        AppCommand::RejectErRelationship {
                                            scope_key: scope_key.clone(),
                                            id: relationship_id.clone(),
                                            expected_revision: relationship_revision,
                                        },
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new(format!("er-rel-delete-{}-{}", tab_id.0, pending_id))
                            .ghost()
                            .xsmall()
                            .child(app_icon(AppIcon::Trash, 12., colors.danger))
                            .label(tr("app.common.delete"))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.er_relationship_delete_pending.insert(
                                    pending_tab,
                                    (pending_id.clone(), relationship_revision),
                                );
                                cx.notify();
                            })),
                    )
            };
            let card = div()
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(if rel_selected {
                    accent.opacity(0.55)
                } else {
                    colors.border_soft
                })
                .bg(if rel_selected {
                    accent.opacity(0.06)
                } else {
                    colors.panel_bg
                })
                .cursor_pointer()
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(7.))
                .hover(|s| s.border_color(colors.border))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        // 点卡片：切换选中。
                        let currently = this
                            .er_relationship_panel_selected
                            .get(&rel_click_tab)
                            .and_then(|sel| sel.as_ref())
                            == Some(&rel_click_id);
                        this.er_relationship_panel_selected.insert(
                            rel_click_tab,
                            if currently { None } else { Some(rel_click_id.clone()) },
                        );
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(ui_text_size(13.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(colors.text)
                                .child(relationship.role.clone()),
                        )
                        .child(
                            div()
                                .h(px(20.))
                                .px(px(8.))
                                .flex_none()
                                .rounded_full()
                                .bg(state.1.opacity(0.12))
                                .flex()
                                .items_center()
                                .text_size(ui_text_size(10.))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(state.1)
                                .child(state.0),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(app_icon(AppIcon::Table, 12., colors.muted))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(ui_text_size(11.5))
                                .text_color(colors.muted)
                                .child(format!("{left_name} → {right_name}")),
                        ),
                )
                .when(!pair_labels.is_empty(), |card| card.child(pair_box))
                .child(
                    div()
                        .text_size(ui_text_size(10.))
                        .text_color(colors.muted)
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(
                            tr("app.er_relationship.revision_origin")
                                .replace("%{revision}", &relationship.revision.to_string())
                                .replace("%{id}", &relationship.id)
                                .replace(
                                    "%{origin}",
                                    &er_relationship_origin_display(relationship.origin),
                                ),
                        ),
                )
                .child(actions);
            list = list.child(card);
        }
        panel = panel.child(list);
    }
    // 左缘拖宽手柄：作为最后一个 child（渲染在最上层，不被内容覆盖；绘制与命中一致）。
    panel = panel.child(er_rel_panel_resize_handle(tab_id, panel_width, available_w, colors, cx));
    panel
}

/// 表单分节：卡片容器 + 标题（右侧可放操作）+ 内容。
fn er_form_section(
    title: impl Into<SharedString>,
    head_rear: Div,
    body: Div,
    colors: UiColors,
) -> Div {
    let title = title.into();
    div()
        .flex()
        .flex_col()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border_soft)
        .bg(colors.panel_bg)
        .p(px(14.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .mb(px(12.))
                .child(
                    div()
                        .text_size(ui_text_size(12.5))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(title),
                )
                .child(head_rear),
        )
        .child(body)
}

/// 表单字段：标签在控件上方（可选标「可选」），供基础信息分节使用。
fn er_form_field(
    label: impl Into<SharedString>,
    optional: bool,
    control: impl gpui::IntoElement,
    colors: UiColors,
) -> Div {
    let label = label.into();
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .min_w_0()
        .child(
            div()
                .flex()
                .items_baseline()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(colors.text)
                        .child(label),
                )
                .when(optional, |s| {
                    s.child(
                        div()
                            .text_size(ui_text_size(10.))
                            .text_color(colors.muted)
                            .child(tr("app.er_relationship.optional")),
                    )
                }),
        )
        .child(div().w_full().min_w_0().child(control))
}

/// 等号图标：两条短横线堆叠（AppIcon 无 Equal，用最小布局组合，颜色走 UiColors）。
fn er_equal_icon(colors: UiColors) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(2.))
        .size(px(12.))
        .child(div().w(px(8.)).h(px(1.5)).bg(colors.muted))
        .child(div().w(px(8.)).h(px(1.5)).bg(colors.muted))
}

/// 关系面板左缘拖宽手柄（独立函数，置于面板最上层，避免被内容区覆盖）。
fn er_rel_panel_resize_handle(
    tab_id: TabId,
    panel_width: f32,
    available_w: f32,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl gpui::IntoElement {
    div()
        .id(("er-rel-panel-handle", tab_id.0))
        .absolute()
        .top_0()
        .left_0()
        .bottom_0()
        .w(px(10.))
        .cursor_ew_resize()
        .hover(|s| s.bg(colors.hover))
        .active(|s| s.bg(colors.hover))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                this.er_relationship_panel_resize_start = Some(SidebarResizeStart {
                    x: f32::from(event.position.x),
                    width: panel_width,
                });
                cx.stop_propagation();
            }),
        )
        // 独立拖拽类型：连接栏仅监听 SidebarResizeDrag，二者不再互相抢占。
        .on_drag(ErRelationshipResizeDrag, |drag, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| drag.clone())
        })
        .on_drag_move(cx.listener(
            move |this, event: &gpui::DragMoveEvent<ErRelationshipResizeDrag>, _, cx| {
                cx.stop_propagation();
                // 松开（结束帧 p1 为 None / 无左键按下）→ 清理拖拽状态。
                if event.event.pressed_button != Some(MouseButton::Left) {
                    this.er_relationship_panel_resize_start = None;
                    cx.notify();
                    return;
                }
                if let Some(start) = this.er_relationship_panel_resize_start {
                    // 手柄在面板左缘：新宽度 = 起始宽度 + 起始X - 当前X（左拖变宽）。
                    let width = clamp_er_rel_panel_width(
                        start.width + (start.x - f32::from(event.event.position.x)),
                        available_w,
                    );
                    this.er_relationship_panel_width
                        .entry(tab_id)
                        .and_modify(|w| *w = width)
                        .or_insert(width);
                    cx.notify();
                }
            },
        ))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.er_relationship_panel_resize_start = None;
                cx.stop_propagation();
            }),
        )
}

fn er_relationship_pair_label(
    this: &NavicatMain,
    tab_id: TabId,
    relationship: &fluxdb_core::ErRelationship,
    pair: &fluxdb_core::ErColumnPair,
) -> String {
    let table = |entity_id: &String| {
        this.er_full_tables
            .get(&tab_id)
            .into_iter()
            .flatten()
            .find(|table| er_entity_id(&table.reference) == *entity_id)
    };
    let left = table(&relationship.left_entity);
    let right = table(&relationship.right_entity);
    let left_column = left
        .into_iter()
        .flat_map(|table| table.columns.iter())
        .find(|column| {
            left.is_some_and(|table| er_column_id(&table.reference, &column.name) == pair.left_column)
        })
        .map(|column| column.name.clone())
        .unwrap_or_else(|| er_column_display_name(&pair.left_column));
    let right_column = right
        .into_iter()
        .flat_map(|table| table.columns.iter())
        .find(|column| {
            right.is_some_and(|table| {
                er_column_id(&table.reference, &column.name) == pair.right_column
            })
        })
        .map(|column| column.name.clone())
        .unwrap_or_else(|| er_column_display_name(&pair.right_column));
    let left_name = left
        .map(|table| table.reference.display())
        .unwrap_or_else(|| relationship.left_entity.clone());
    let right_name = right
        .map(|table| table.reference.display())
        .unwrap_or_else(|| relationship.right_entity.clone());
    format!("{left_name}.{left_column} ↔ {right_name}.{right_column}")
}

/// ER 关系来源由 core 稳定枚举投影；展示文案由桌面语言包决定。
fn er_relationship_origin_display(origin: fluxdb_core::ErRelationshipOrigin) -> SharedString {
    match origin {
        fluxdb_core::ErRelationshipOrigin::DatabaseConstraint => {
            tr("app.er_relationship.origin_database_constraint")
        }
        fluxdb_core::ErRelationshipOrigin::User => tr("app.er_relationship.origin_user"),
        fluxdb_core::ErRelationshipOrigin::SqlObservation => {
            tr("app.er_relationship.origin_sql_observation")
        }
        fluxdb_core::ErRelationshipOrigin::Agent => tr("app.er_relationship.origin_agent"),
    }
}

/// 结构刷新待处理项内部使用稳定中文标记做判定；展示时转换为当前界面语言。
fn er_rebind_pending_display(endpoint: &str) -> (SharedString, SharedString) {
    let (side, reason) = endpoint.split_once('：').unwrap_or(("", endpoint));
    let side = match side {
        "左表" => tr("app.er_form.left_table"),
        "右表" => tr("app.er_form.right_table"),
        _ => SharedString::from(side),
    };
    let reason = if reason.contains("缺列") {
        tr("app.er_relationship.reason_missing_column")
    } else if reason.contains("实体未找到") {
        tr("app.er_relationship.reason_entity_missing")
    } else if reason.contains("同名重建") {
        tr("app.er_relationship.reason_rebuild_review")
    } else {
        SharedString::from(reason)
    };
    (side, reason)
}

fn er_relationship_form(
    tab_id: TabId,
    this: &mut NavicatMain,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let Some(role_input) = this.er_relationship_form_role_inputs.get(&tab_id).cloned() else {
        return div();
    };
    let Some(description_input) = this
        .er_relationship_form_description_inputs
        .get(&tab_id)
        .cloned()
    else {
        return div();
    };
    let Some(left_table) = this.er_relationship_form_left_tables.get(&tab_id).cloned() else {
        return div();
    };
    let Some(right_table) = this.er_relationship_form_right_tables.get(&tab_id).cloned() else {
        return div();
    };
    let Some(cardinality) = this.er_relationship_form_cardinality.get(&tab_id).cloned() else {
        return div();
    };
    let pairs = this
        .er_relationship_form_pairs
        .get(&tab_id)
        .map(|pairs| {
            pairs
                .iter()
                .map(|pair| (pair.left.clone(), pair.right.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let filters = this
        .er_relationship_form_filters
        .get(&tab_id)
        .map(|filters| {
            filters
                .iter()
                .map(|filter| {
                    (
                        filter.side.clone(),
                        filter.column.clone(),
                        filter.op.clone(),
                        filter.literal.clone(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let submitting = this.er_relationship_tasks.contains_key(&tab_id);
    // 当前左/右表显示名与基数（供方向文案）。
    let left_name = this
        .er_relationship_form_left_tables
        .get(&tab_id)
        .and_then(|s| s.read(cx).selected_value().cloned())
        .and_then(|id| this.er_form_table_by_id(tab_id, Some(&id)))
        .map(|t| t.reference.display());
    let right_name = this
        .er_relationship_form_right_tables
        .get(&tab_id)
        .and_then(|s| s.read(cx).selected_value().cloned())
        .and_then(|id| this.er_form_table_by_id(tab_id, Some(&id)))
        .map(|t| t.reference.display());
    let card_id = this
        .er_relationship_form_cardinality
        .get(&tab_id)
        .and_then(|s| s.read(cx).selected_value().cloned())
        .unwrap_or_else(|| "unknown".into());
    let has_both_tables = left_name.is_some() && right_name.is_some();
    let accent = er_accent_color(cx);
    let mut form = div().p(px(14.)).flex().flex_col().gap(px(12.));

    // 弱化说明（标题在面板 header）。
    form = form.child(
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(8.))
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border_soft)
            .bg(colors.panel_bg)
            .child(app_icon(AppIcon::Info, 13., accent))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(tr("app.er_form.intro")),
            ),
    );

    // 基础信息分节：左表/右表并排，角色/说明独占一行。
    let mut basic = div().flex().flex_col().gap(px(12.));
    basic = basic.child(
        div()
            .flex()
            .gap(px(12.))
            .flex_wrap()
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.))
                    .child(er_form_field(
                        tr("app.er_form.left_table"),
                        false,
                        Select::new(&left_table)
                            .small()
                            .placeholder(tr("app.er_form.choose_left_table"))
                            .search_placeholder(tr("app.placeholder.search_table")),
                        colors,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(180.))
                    .child(er_form_field(
                        tr("app.er_form.right_table"),
                        false,
                        Select::new(&right_table)
                            .small()
                            .placeholder(tr("app.er_form.choose_right_table"))
                            .search_placeholder(tr("app.placeholder.search_table")),
                        colors,
                    )),
            ),
    );
    basic = basic.child(er_form_field(
        tr("app.er_form.business_role"),
        false,
        Input::new(&role_input).small(),
        colors,
    ));
    basic = basic.child(er_form_field(
        tr("app.er_form.description"),
        true,
        Input::new(&description_input).small(),
        colors,
    ));
    form = form.child(er_form_section(
        tr("app.er_form.basic_section"),
        div(),
        basic,
        colors,
    ));

    // 关联字段分节：基数 + 方向说明 + 字段配对卡片。
    let add_pair_tab = tab_id;
    let assoc_head = Button::new(("er-rel-add-pair", tab_id.0))
        .secondary()
        .xsmall()
        .child(app_icon(AppIcon::Plus, 13., accent))
        .label(tr("app.er_form.add_pair"))
        .disabled(submitting)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.er_add_relationship_pair(add_pair_tab, window, cx);
            cx.notify();
        }));
    let direction = match (&left_name, &right_name) {
        (Some(l), Some(r)) => tr("app.er_form.direction")
            .replace("%{left}", l)
            .replace("%{right}", r)
            .replace("%{cardinality}", er_cardinality_label(&card_id).as_str()),
        _ => tr("app.er_form.choose_tables_hint").to_string(),
    };
    let mut assoc_body = div().flex().flex_col().gap(px(10.));
    assoc_body = assoc_body.child(
        div()
            .flex()
            .items_end()
            .gap(px(12.))
            .flex_wrap()
            .child(
                div().w(px(180.)).flex_none().child(er_form_field(
                    tr("app.er_form.cardinality_field"),
                    false,
                    Select::new(&cardinality)
                        .small()
                        .placeholder(tr("app.er_form.choose_cardinality")),
                    colors,
                )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .pb(px(7.))
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(direction),
            ),
    );
    let pair_count = pairs.len();
    for (index, (left, right)) in pairs.into_iter().enumerate() {
        let remove_index = index;
        let remove_tab = tab_id;
        assoc_body = assoc_body.child(
            div()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.canvas_bg)
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(ui_text_size(10.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(colors.muted)
                                .child(
                                    tr("app.er_form.pair_label")
                                        .replace("%{index}", &(index + 1).to_string()),
                                ),
                        )
                        .child(
                            Button::new(format!("er-rel-del-pair-{}-{}", tab_id.0, index))
                                .ghost()
                                .xsmall()
                                .h(px(24.))
                                .child(app_icon(AppIcon::Trash, 13., colors.muted))
                                .tooltip(tr("app.er_form.remove_pair"))
                                .disabled(submitting || pair_count <= 1)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.er_remove_relationship_pair(remove_tab, remove_index, cx);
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
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(ui_text_size(10.))
                                        .text_color(colors.muted)
                                        .child(tr("app.er_form.left_columns")),
                                )
                                .child(
                                    Select::new(&left)
                                        .small()
                                        .placeholder(if has_both_tables {
                                            tr("app.er_form.choose_column")
                                        } else {
                                            tr("app.er_form.choose_left_first")
                                        })
                                        .search_placeholder(tr("app.placeholder.search_field"))
                                        .disabled(!has_both_tables),
                                ),
                        )
                        .child(er_equal_icon(colors))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(ui_text_size(10.))
                                        .text_color(colors.muted)
                                        .child(tr("app.er_form.right_columns")),
                                )
                                .child(
                                    Select::new(&right)
                                        .small()
                                        .placeholder(if has_both_tables {
                                            tr("app.er_form.choose_column")
                                        } else {
                                            tr("app.er_form.choose_right_first")
                                        })
                                        .search_placeholder(tr("app.placeholder.search_field"))
                                        .disabled(!has_both_tables),
                                ),
                        ),
                ),
        );
    }
    form = form.child(er_form_section(
        tr("app.er_form.columns_section"),
        div().child(assoc_head),
        assoc_body,
        colors,
    ));

    // 附加关联条件分节：标题 + 添加条件 + 辅助文案 + 条件行 + 空态。
    let add_filter_tab = tab_id;
    let cond_head = Button::new(("er-rel-add-filter", tab_id.0))
        .secondary()
        .xsmall()
        .child(app_icon(AppIcon::Plus, 13., accent))
        .label(tr("app.er_form.add_condition"))
        .disabled(submitting)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.er_add_relationship_filter(add_filter_tab, window, cx);
            cx.notify();
        }));
    let mut cond_body = div().flex().flex_col().gap(px(10.));
    cond_body = cond_body.child(
        div()
            .text_size(ui_text_size(11.))
            .text_color(colors.muted)
            .child(tr("app.er_form.conditions_intro")),
    );
    if filters.is_empty() {
        cond_body = cond_body.child(
            div()
                .px(px(10.))
                .py(px(12.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.canvas_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(tr("app.er_form.no_conditions")),
        );
    }
    for (index, (side, column, op, literal)) in filters.into_iter().enumerate() {
        let remove_index = index;
        let remove_tab = tab_id;
        cond_body = cond_body.child(
            div()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.canvas_bg)
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(ui_text_size(10.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(colors.muted)
                                .child(
                                    tr("app.er_form.condition_label")
                                        .replace("%{index}", &(index + 1).to_string()),
                                ),
                        )
                        .child(
                            Button::new(format!("er-rel-del-filter-{}-{}", tab_id.0, index))
                                .ghost()
                                .xsmall()
                                .h(px(24.))
                                .child(app_icon(AppIcon::Trash, 13., colors.muted))
                                .tooltip(tr("app.er_form.remove_condition"))
                                .disabled(submitting)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.er_remove_relationship_filter(remove_tab, remove_index, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div().w(px(72.)).flex_none().child(
                                Select::new(&side)
                                    .small()
                                    .placeholder(tr("app.er_form.endpoint")),
                            ),
                        )
                        .child(div().flex_1().min_w(px(0.)).child(
                            Select::new(&column)
                                .small()
                                .placeholder(if has_both_tables {
                                    tr("app.er_form.choose_column")
                                } else {
                                    tr("app.er_form.choose_table_first")
                                })
                                .search_placeholder(tr("app.placeholder.search_field"))
                                .disabled(!has_both_tables),
                        ))
                        .child(
                            div().w(px(88.)).flex_none().child(
                                Select::new(&op)
                                    .small()
                                    .placeholder(tr("app.er_form.operator")),
                            ),
                        )
                        .child(div().flex_1().min_w(px(0.)).child(Input::new(&literal).small())),
                ),
        );
    }
    form = form.child(er_form_section(
        tr("app.er_form.conditions_section"),
        div().child(cond_head),
        cond_body,
        colors,
    ));
    form
}

/// 表单固定底部操作区：不随表单内容滚走，始终可见。
fn er_relationship_form_footer(
    tab_id: TabId,
    this: &NavicatMain,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let submitting = this.er_relationship_tasks.contains_key(&tab_id);
    let editing = this
        .er_relationship_form_editing
        .get(&tab_id)
        .and_then(|id| id.as_ref())
        .is_some();
    let submit_tab = tab_id;
    let cancel_key = agent_surface::register_surface_button(
        "er-rel-form-cancel",
        tr("app.common.cancel"),
        !submitting,
        move |this, _window, cx| {
            this.er_relationship_form_open.remove(&tab_id);
            cx.notify();
        },
        cx,
    );
    div()
        .flex_none()
        .px(px(14.))
        .py(px(12.))
        .border_t_1()
        .border_color(colors.border_soft)
        .bg(colors.panel_bg)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(app_icon(AppIcon::Info, 12., colors.muted))
                .child(
                    div()
                        .text_size(ui_text_size(10.5))
                        .text_color(colors.muted)
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(tr("app.er_form.local_only")),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .child(
                    Button::new(("er-rel-form-cancel", tab_id.0))
                        .secondary()
                        .small()
                        .label(tr("app.common.cancel"))
                        .disabled(submitting)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_surface_handler(
                                &cancel_key,
                                &serde_json::Value::Null,
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    Button::new(("er-rel-submit", tab_id.0))
                        .primary()
                        .small()
                        .child(app_icon(AppIcon::Check, 13., colors.panel_bg))
                        .label(if submitting {
                            tr("app.confirm.submitting")
                        } else if editing {
                            tr("app.er_form.save")
                        } else {
                            tr("app.er_form.create")
                        })
                        .disabled(submitting)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.submit_er_relationship_form(submit_tab, cx);
                            cx.notify();
                        })),
                ),
        )
}
