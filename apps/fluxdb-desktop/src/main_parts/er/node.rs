// ER 表卡片渲染与字段滚动（er-ui-relationship-canvas.md §3）。
//
// 真缩放：卡片世界尺寸固定，所有几何与字号按 zoom 缩放；低缩放按 LOD 隐藏细节：
// - Full：顶部色带 + 表头 + 字段三列（名称 | 约束图标 | 类型）+ 页脚；
// - Compact：保留表头与字段名，隐藏类型/约束图标、展开按钮；
// - Minimal：只保留卡片轮廓与表头底色（字段/文字隐藏）。
// 表头按住可拖动该表；滚动条/滚轮只滚字段（滚动偏移为世界坐标）。
// 滚动条为本地轻量实现（gpui-component ScrollHandle 需持久元素，与节点虚拟化冲突）。

use gpui::ScrollDelta;

/// 单个字段行：名称（弹性）| 约束图标槽 14px | 类型右对齐 82px。
fn field_row(
    tab_id: TabId,
    table: &str,
    col: &NodeColumnDisplay,
    is_last_visible: bool,
    highlighted: bool,
    scale: f32,
    show_detail: bool,
    card_color: gpui::Rgba,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let icon = if col.primary {
        Some((AppIcon::Key, card_color))
    } else if col.foreign_key {
        Some((AppIcon::Link, card_color))
    } else {
        None
    };
    let mut tip = format!("{table}.{}", col.name);
    if let Some(ty) = &col.type_name {
        tip.push_str(" · ");
        tip.push_str(ty);
    } else {
        tip.push_str(" · —");
    }
    if col.primary && col.foreign_key {
        tip.push_str(&tr("app.er_node.primary_foreign_keys"));
    } else if col.primary {
        tip.push_str(&tr("app.er_node.primary_key"));
    } else if col.foreign_key {
        tip.push_str(&tr("app.er_node.foreign_key"));
    }
    let font_size = |base: f32| ui_text_size((base * scale).clamp(8.5, 36.0));
    let mut row = div()
        .h(px(NODE_FIELD_ROW * scale))
        .pl(px(10.0 * scale))
        .pr(px(10.0 * scale))
        .flex()
        .items_center()
        .gap(px(6.0 * scale))
        .text_size(font_size(11.0))
        .when(highlighted, |d| d.bg(colors.hover))
        .when(!highlighted, |d| d.hover(|s| s.bg(colors.hover)))
        .id(format!(
            "er-field-{}-{}-{}",
            tab_id.0, table, col.name
        ))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
    if !is_last_visible {
        row = row.border_b_1().border_color(colors.border_soft);
    }
    let name_color = if col.primary || !col.foreign_key {
        colors.text
    } else {
        card_color
    };
    row = row.child(
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .text_ellipsis()
            .font_weight(if col.primary {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::NORMAL
            })
            .text_color(name_color)
            .child(col.name.clone()),
    );
    if show_detail {
        row = row.child(match icon {
            Some((ic, color)) => app_icon(ic, (12.0 * scale).clamp(9.0, 24.0), color),
            None => div().w(px(14.0 * scale)).into_any_element(),
        });
        let type_text = col.type_name.clone().unwrap_or_else(|| "—".to_string());
        row = row.child(
            div()
                .w(px(82.0 * scale))
                .flex_shrink_0()
                .text_right()
                .overflow_hidden()
                .text_ellipsis()
                .text_color(colors.muted)
                .child(type_text),
        );
    }
    let hov_table = table.to_string();
    let hov_col = col.name.clone();
    row = row.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
        let key = (hov_table.clone(), hov_col.clone());
        let changed = {
            let mut canvas = this.er_canvas.borrow_mut();
            let before = canvas.er_row_hover.get(&tab_id).cloned().flatten();
            let after = if *hovered {
                Some(key.clone())
            } else if before.as_ref() == Some(&key) {
                None
            } else {
                before.clone()
            };
            let changed = before != after;
            match after {
                Some(v) => {
                    canvas.er_row_hover.insert(tab_id, Some(v));
                }
                None => {
                    canvas.er_row_hover.remove(&tab_id);
                }
            }
            changed
        };
        if changed {
            cx.notify();
        }
    }));
    row
}

/// 字段区：固定高度视口（min(N,8)×22，世界单位），像素滚动 + 虚拟行 + 滚动条。
fn er_field_area(
    tab_id: TabId,
    meta: &ErNodeMeta,
    nv: &ErNodeView,
    highlight: Option<&str>,
    scale: f32,
    card_color: gpui::Rgba,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> (Div, bool) {
    let n = meta.columns.len();
    let visible_rows = n.min(MAX_FIELD_ROWS);
    let area_h = (FIELD_PAD_Y + visible_rows as f32 * NODE_FIELD_ROW) * scale;
    let is_long = n > MAX_FIELD_ROWS;
    let max_scroll = if is_long {
        ((n - MAX_FIELD_ROWS) as f32 * NODE_FIELD_ROW).max(0.0)
    } else {
        0.0
    };
    let scroll = nv.scroll_px.clamp(0.0, max_scroll);
    let table = meta.name.clone();
    let scroll_table = table.clone();
    let mut body = div()
        .h(px(area_h))
        .overflow_hidden()
        .relative()
        .on_scroll_wheel(cx.listener(move |this, event: &gpui::ScrollWheelEvent, _, cx| {
            // 滚轮优先滚字段；到边界或无溢出时放行给画布平移。
            let delta = match event.delta {
                ScrollDelta::Lines(p) => -p.y * NODE_FIELD_ROW,
                ScrollDelta::Pixels(p) => -p.y.as_f32() / scale.max(ER_MIN_SCALE),
            };
            if delta == 0.0 {
                return;
            }
            let mut canvas = this.er_canvas.borrow_mut();
            let e = canvas
                .er_node_scroll_px
                .entry((tab_id, scroll_table.clone()))
                .or_insert(0.0);
            let before = *e;
            let next = (*e + delta).clamp(0.0, max_scroll);
            if next == before {
                return;
            }
            *e = next;
            drop(canvas);
            cx.stop_propagation();
            cx.notify();
        }));

    let mut rows = div().flex().flex_col().relative();
    let row0 = (scroll / NODE_FIELD_ROW).floor().max(0.0) as usize;
    let first = row0.saturating_sub(1);
    let last = (row0 + MAX_FIELD_ROWS + 1).min(n);
    let (_, vis1) = visible_row_range(n, scroll);
    let show_detail = scale >= ER_LOD_FULL_SCALE;
    for i in first..last {
        let top = (FIELD_PAD_Y / 2.0 + i as f32 * NODE_FIELD_ROW - scroll) * scale;
        let col = &meta.columns[i];
        let is_last_visible = i == vis1;
        let highlighted = highlight == Some(col.name.as_str());
        rows = rows.child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(top))
                .child(field_row(
                    tab_id,
                    &table,
                    col,
                    is_last_visible,
                    highlighted,
                    scale,
                    show_detail,
                    card_color,
                    colors,
                    cx,
                )),
        );
    }
    body = body.child(rows);

    if is_long {
        let scrollbar_w = (5.0 * scale).clamp(3.0, 6.0);
        let thumb_h = (area_h / (area_h + max_scroll * scale) * area_h).max(18.0);
        let thumb_y = if max_scroll > 0.0 {
            scroll / max_scroll * (area_h - thumb_h)
        } else {
            0.0
        };
        let thumb_table = table.clone();
        let scrollbar = div()
            .absolute()
            .right(px((2.0 * scale).max(1.0)))
            .top(px(3.0 * scale))
            .bottom(px(3.0 * scale))
            .w(px(scrollbar_w))
            .rounded_full()
            .bg(colors.border)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.er_canvas.borrow_mut().er_scroll_drag =
                        Some((tab_id, thumb_table.clone()));
                    cx.notify();
                }),
            );
        body = body.child(
            scrollbar.child(
                div()
                    .absolute()
                    .left_0()
                    .w(px(scrollbar_w))
                    .top(px(thumb_y))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(colors.muted),
            ),
        );
    }
    (body, is_long)
}

/// 长表底部页脚（字段可见范围）。
fn er_card_footer(text: String, scale: f32, colors: UiColors) -> Div {
    div()
        .h(px(LONG_FOOTER * scale))
        .px(px(10.0 * scale))
        .flex()
        .items_center()
        .border_t_1()
        .border_color(colors.border_soft)
        .bg(colors.panel_alt)
        .text_size(ui_text_size((10.0 * scale).clamp(8.5, 24.0)))
        .text_color(colors.muted)
        .child(text)
}

/// 单个表卡片（世界坐标 × scale + pan）。
#[allow(clippy::too_many_arguments)]
fn node_view(
    tab_id: TabId,
    meta: &ErNodeMeta,
    nv: &ErNodeView,
    expandable: bool,
    viewport: ErViewport,
    highlight: Option<&str>,
    card_color: gpui::Rgba,
    colors: UiColors,
    focused: bool,
    dimmed: bool,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let name = meta.name.clone();
    let scale = viewport.safe_scale();
    let lod = ErLod::from_scale(scale);
    let is_minimal = lod == ErLod::Minimal;
    let is_compact = lod == ErLod::Compact;
    let show_content = lod == ErLod::Full;
    let font_size = |base: f32| ui_text_size((base * scale).clamp(8.5, 36.0));
    let mut node = div()
        .absolute()
        .left(px(nv.x * scale + viewport.pan_x))
        .top(px(nv.y * scale + viewport.pan_y))
        .w(px(nv.width * scale))
        .h(px(nv.height * scale))
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(if nv.selected || focused {
            card_color
        } else if is_minimal {
            card_color.alpha(0.35)
        } else {
            colors.border
        })
        .when(nv.selected, |s| s.border_2())
        .when(!is_minimal, |s| s.shadow_sm())
        .bg(colors.panel_bg)
        .overflow_hidden()
        .flex()
        .flex_col()
        .when(dimmed, |s| s.opacity(0.45));

    // 顶部色带：按连通分量取色（低缩放半透明弱化）。
    node = node.child(
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px((ACCENT_BAR * scale).max(1.0)))
            .bg(if lod == ErLod::Minimal && !nv.selected {
                card_color.alpha(0.55)
            } else {
                card_color
            }),
    );

    let header_mt = (ACCENT_BAR * scale).max(1.0);
    let header_h = if is_minimal {
        (nv.height * scale - header_mt).max(1.0)
    } else {
        NODE_HEADER * scale
    };
    let header_bg = if is_minimal {
        card_color.alpha(if colors.is_dark { 0.22 } else { 0.13 })
    } else if nv.selected || focused {
        card_color.alpha(if colors.is_dark { 0.18 } else { 0.12 })
    } else {
        card_color.alpha(if colors.is_dark { 0.10 } else { 0.06 })
    };
    let hover_name = meta.name.clone();
    let drag_name = meta.name.clone();
    let tip_name = name.clone();
    let mut header = div()
        .h(px(header_h))
        .mt(px(header_mt))
        .pl(px(if is_minimal { 0.0 } else if is_compact { 6.0 } else { 10.0 } * scale))
        .pr(px(6.0 * scale))
        .flex()
        .items_center()
        .gap(px(6.0 * scale))
        .bg(header_bg)
        .when(!is_minimal, |s| {
            s.border_b_1().border_color(colors.border_soft)
        })
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let (ox, oy) = this
                    .er_canvas
                    .borrow()
                    .er_scene_positions
                    .get(&tab_id)
                    .and_then(|m| m.get(&drag_name).copied())
                    .unwrap_or((0.0, 0.0));
                this.er_canvas.borrow_mut().er_node_drag = Some((
                    tab_id,
                    drag_name.clone(),
                    f32::from(event.position.x),
                    f32::from(event.position.y),
                    ox,
                    oy,
                    false,
                ));
                cx.notify();
            }),
        )
        .id(format!("er-node-header-{}-{}", tab_id.0, name.clone()))
        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
            let mut canvas = this.er_canvas.borrow_mut();
            let before = canvas.er_hover_table.get(&tab_id).cloned().flatten();
            let after = if *hovered {
                Some(hover_name.clone())
            } else if before.as_deref() == Some(hover_name.as_str()) {
                None
            } else {
                before
            };
            let changed = canvas.er_hover_table.get(&tab_id).cloned().flatten() != after;
            canvas.er_hover_table.insert(tab_id, after);
            drop(canvas);
            if changed {
                cx.notify();
            }
        }))
        .tooltip(move |window, cx| Tooltip::new(tip_name.clone()).build(window, cx));

    if !is_minimal {
        let icon_tile = if is_compact { 16.0 } else { 22.0 };
        header = header
            .child(
                div()
                    .size(px(icon_tile * scale))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(colors.radius)
                    .bg(card_color.alpha(if colors.is_dark { 0.24 } else { 0.15 }))
                    .child(app_icon(
                        AppIcon::Table,
                        ((if is_compact { 11.0 } else { 13.0 }) * scale).clamp(9.0, 22.0),
                        card_color,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(font_size(if is_compact { 11.5 } else { 12.5 }))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child(name.clone()),
            );
    }

    if expandable && show_content {
        let expand_table = name.clone();
        header = header.child(
            div()
                .size(px(20.0 * scale))
                .flex()
                .items_center()
                .justify_center()
                .rounded(colors.radius)
                .cursor_pointer()
                .hover(|s| s.bg(colors.hover))
                .id(format!("er-expand-{}-{}", tab_id.0, name.clone()))
                .tooltip(move |window, cx| {
                    Tooltip::new(tr("app.er_node.expand")).build(window, cx)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.er_expanded
                            .entry(tab_id)
                            .or_default()
                            .insert(expand_table.clone());
                        let recomputed = this
                            .er_center_refs
                            .get(&tab_id)
                            .cloned()
                            .map(|center| recompute_local_er_from_center(tab_id, &center, this, cx))
                            .unwrap_or(false);
                        if !recomputed {
                            this.er_graphs.remove(&tab_id);
                            this.er_scenes.remove(&tab_id);
                            this.er_relation_tasks.remove(&tab_id);
                            this.er_errors.remove(&tab_id);
                        }
                        cx.notify();
                    }),
                )
                .child(app_icon(AppIcon::Maximize, (14.0 * scale).clamp(9.0, 22.0), colors.muted)),
        );
    }

    // Compact：表名后内嵌关联字段计数（帮助低缩放时辨认关系数量）。
    if is_compact {
        let edge_n = meta.edge_columns.len();
        if edge_n > 0 {
            header = header.child(
                div()
                    .h(px(16.0 * scale))
                    .px(px(5.0 * scale))
                    .flex()
                    .items_center()
                    .gap(px(3.0 * scale))
                    .flex_shrink_0()
                    .rounded(colors.radius)
                    .bg(colors.panel_bg)
                    .border_1()
                    .border_color(colors.border_soft)
                    .id(format!("er-edgecount-{}-{}", tab_id.0, name.clone()))
                    .text_size(font_size(10.0))
                    .text_color(colors.muted)
                    .tooltip(move |window, cx| {
                        Tooltip::new(
                            tr("app.er_node.edge_count")
                                .replace("%{count}", &edge_n.to_string()),
                        )
                        .build(window, cx)
                    })
                    .child(app_icon(AppIcon::Link, (10.0 * scale).clamp(8.0, 18.0), colors.muted))
                    .child(format!("{edge_n}")),
            );
        }
    }
    node = node.child(header);

    if is_minimal {
        // 概览档：整张卡片就是一个按分量着色的块，悬停/拖动/提示仍走表头区域。
        return node;
    }

    if !show_content {
        // Compact：只渲染字段名，隐藏类型与约束图标。
        match meta.status {
            ErLoadStatus::Loaded if !meta.columns.is_empty() => {
                let (area, is_long) =
                    er_field_area(tab_id, meta, nv, highlight, scale, card_color, colors, cx);
                node = node.child(area);
                if is_long {
                    let n = meta.columns.len();
                    let (row0, row1) = visible_row_range(n, nv.scroll_px);
                    node = node.child(er_card_footer(
                        tr("app.er_node.field_range")
                            .replace("%{start}", &(row0 + 1).to_string())
                            .replace("%{end}", &(row1 + 1).to_string())
                            .replace("%{total}", &n.to_string()),
                        scale,
                        colors,
                    ));
                }
            }
            ErLoadStatus::Loaded => {}
            ErLoadStatus::NotLoaded | ErLoadStatus::Loading | ErLoadStatus::Failed => {
                node = node.child(
                    div()
                        .px(px(10.0 * scale))
                        .pt(px(4.0 * scale))
                        .text_size(font_size(11.0))
                        .text_color(colors.muted)
                        .child(tr("app.er_node.loading_columns")),
                );
            }
        }
        return node;
    }

    match meta.status {
        ErLoadStatus::Loaded => {
            if meta.columns.is_empty() {
                node = node.child(
                    div()
                        .h(px(NODE_FIELD_ROW * scale))
                        .px(px(10.0 * scale))
                        .flex()
                        .items_center()
                        .text_size(font_size(11.0))
                        .text_color(colors.muted)
                        .child(tr("app.er_node.no_visible_columns")),
                );
            } else {
                let (area, is_long) =
                    er_field_area(tab_id, meta, nv, highlight, scale, card_color, colors, cx);
                node = node.child(area);
                if is_long {
                    let n = meta.columns.len();
                    let (row0, row1) = visible_row_range(n, nv.scroll_px);
                    node = node.child(er_card_footer(
                        tr("app.er_node.field_range")
                            .replace("%{start}", &(row0 + 1).to_string())
                            .replace("%{end}", &(row1 + 1).to_string())
                            .replace("%{total}", &n.to_string()),
                        scale,
                        colors,
                    ));
                }
            }
        }
        ErLoadStatus::NotLoaded | ErLoadStatus::Loading => {
            node = node.child(
                div()
                    .px(px(10.0 * scale))
                    .py(px(4.0 * scale))
                    .flex()
                    .flex_col()
                    .gap(px(6.0 * scale))
                    .children(
                        (0..3).map(|_| div().h(px(8.0 * scale)).rounded_full().bg(colors.border_soft)),
                    ),
            );
            node = node.child(
                div()
                    .px(px(10.0 * scale))
                    .text_size(font_size(11.0))
                    .text_color(colors.muted)
                    .child(if meta.status == ErLoadStatus::Loading {
                        tr("app.er_node.loading_columns")
                    } else {
                        tr("app.er_node.pending_read")
                    }),
            );
        }
        ErLoadStatus::Failed => {
            let retry_table = name.clone();
            node = node.child(
                div()
                    .px(px(10.0 * scale))
                    .flex()
                    .items_center()
                    .gap(px(8.0 * scale))
                    .text_size(font_size(11.0))
                    .text_color(colors.danger)
                    .child(tr("app.er_node.load_failed"))
                    .child(
                        div()
                            .px(px(8.0 * scale))
                            .py(px(2.0 * scale))
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(colors.border)
                            .cursor_pointer()
                            .hover(|s| s.bg(colors.hover))
                            .text_color(colors.text)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(graph) = this.er_graphs.get_mut(&tab_id) {
                                        if let Some(t) = graph
                                            .tables
                                            .iter_mut()
                                            .find(|t| t.name == retry_table)
                                        {
                                            if t.status == ErLoadStatus::Failed {
                                                t.status = ErLoadStatus::NotLoaded;
                                                this.er_pending_columns
                                                    .entry(tab_id)
                                                    .or_default()
                                                    .insert(t.reference.clone());
                                            }
                                        }
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(tr("app.common.retry")),
                    ),
            );
        }
    }

    node
}

/// 键盘滚动：滚动「当前选中表」的字段列表（PageUp/PageDown/↑/↓）。
fn scroll_focused_fields(tab_id: TabId, this: &mut NavicatMain, delta_px: f32) {
    let Some(name) = this
        .er_canvas
        .borrow()
        .er_selected_table
        .get(&tab_id)
        .cloned()
        .flatten()
    else {
        return;
    };
    let Some(graph) = this.er_graphs.get(&tab_id) else {
        return;
    };
    let Some(table) = graph.tables.iter().find(|t| t.name == name) else {
        return;
    };
    let n = table.columns.len();
    if n <= MAX_FIELD_ROWS {
        return;
    }
    let max_scroll = (n - MAX_FIELD_ROWS) as f32 * NODE_FIELD_ROW;
    let mut canvas = this.er_canvas.borrow_mut();
    let e = canvas.er_node_scroll_px.entry((tab_id, name)).or_insert(0.0);
    *e = (*e + delta_px).clamp(0.0, max_scroll);
}

/// 计算把 `field_idx` 精确送入可视区（尽量居中、不越界）的目标滚动偏移（世界 px）。
fn hidden_field_scroll(field_idx: usize, ncols: usize) -> f32 {
    let max_scroll = (ncols.saturating_sub(MAX_FIELD_ROWS) as f32 * NODE_FIELD_ROW).max(0.0);
    let center_scroll = field_idx as f32 * NODE_FIELD_ROW
        - (MAX_FIELD_ROWS as f32 / 2.0) * NODE_FIELD_ROW
        + NODE_FIELD_ROW / 2.0;
    center_scroll.clamp(0.0, max_scroll)
}

/// 定位隐藏字段：滚动该表让目标字段精确进入可视区并高亮该行。
fn reveal_hidden_fields(tab_id: TabId, this: &mut NavicatMain, table: &str, to_top: bool, to_bottom: bool) {
    let Some(graph) = this.er_graphs.get(&tab_id) else {
        return;
    };
    let Some(t) = graph.tables.iter().find(|t| t.name == table) else {
        return;
    };
    let n = t.columns.len();
    if n == 0 || n <= MAX_FIELD_ROWS {
        return;
    }
    let current_scroll = this
        .er_canvas
        .borrow()
        .er_node_scroll_px
        .get(&(tab_id, table.to_string()))
        .copied()
        .unwrap_or(0.0);
    let (row0, row1) = visible_row_range(n, current_scroll);
    let candidates: Vec<usize> = (0..n)
        .filter(|&ci| {
            if to_top {
                ci < row0
            } else if to_bottom {
                ci > row1
            } else {
                false
            }
        })
        .collect();
    let Some(&field_idx) = candidates.first() else {
        return;
    };
    let target = hidden_field_scroll(field_idx, n);
    this.er_canvas
        .borrow_mut()
        .er_node_scroll_px
        .insert((tab_id, table.to_string()), target);
    this.er_canvas.borrow_mut().er_field_highlights.insert(
        tab_id,
        (table.to_string(), t.columns[field_idx].name.clone()),
    );
}
