// 浮层同时需要列表、搜索状态和滚动句柄，参数由渲染处集中传入。
#[allow(clippy::too_many_arguments)]
fn field_jump_popover_layer(
    tab_id: TabId,
    columns: &[GdbColumn],
    search: &str,
    selected: usize,
    search_input: Entity<InputState>,
    scroll: ScrollHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let normalized_search = search.trim().to_ascii_lowercase();
    let matches = columns
        .iter()
        .filter(|column| {
            normalized_search.is_empty()
                || column
                    .name
                    .to_ascii_lowercase()
                    .contains(normalized_search.as_str())
        })
        .collect::<Vec<_>>();

    let mut list = div()
        .id("field-jump-list")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .flex()
        .flex_col()
        .px_2()
        .py_1();

    for (index, column) in matches.iter().enumerate() {
        let field = column.name.clone();
        let type_name = column.type_name.clone().unwrap_or_default();
        list = list.child(
            field_jump_field_row(&field, &type_name, search, index == selected, colors)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.jump_to_table_field(tab_id, &field, window, cx);
                        cx.stop_propagation();
                    }),
                ),
        );
    }

    if matches.is_empty() {
        list = list.child(
            div()
                .py_4()
                .flex()
                .justify_center()
                .text_size(ui_text_size(13.))
                .text_color(colors.muted)
                .child(tr("app.filter.no_matching_fields")),
        );
    }

    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(if colors.is_dark {
            opaque_grey(0.02, 0.32)
        } else {
            opaque_grey(0.75, 0.16)
        })
        .flex()
        .items_start()
        .justify_center()
        .pt(px(62.))
        .px_4()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                this.cancel_field_jump(cx);
                this.focus_handle.focus(window, cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w_full()
                .max_w(px(720.))
                .h(px(468.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow(vec![box_shadow(
                    px(0.),
                    px(18.),
                    px(42.),
                    px(0.),
                    hsla(0., 0., 0., 0.26),
                )])
                .flex()
                .flex_col()
                .overflow_hidden()
                .key_context("FieldJump")
                .debug_selector(|| "field-jump-palette".into())
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .h(px(40.))
                        .px_3()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(ui_text_size(14.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(colors.text)
                                .child(tr("app.filter.go_to_field")),
                        )
                        .child(
                            div()
                                .text_size(ui_text_size(13.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(colors.muted)
                                .child(format!("{}/{}", matches.len(), columns.len())),
                        ),
                )
                .child(
                    div()
                        .h(px(50.))
                        .px_3()
                        .border_b_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(app_icon(AppIcon::Search, 17., colors.muted))
                        .child(
                            Input::new(&search_input)
                                .appearance(false)
                                .focus_bordered(false)
                                .w_full()
                                .h_full()
                                .text_size(ui_text_size(14.)),
                        ),
                )
                .child(list)
                .child(
                    div()
                        .h(px(32.))
                        .px_3()
                        .border_t_1()
                        .border_color(colors.border)
                        .flex()
                        .items_center()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(tr("app.filter.go_to_field_hint")),
                ),
        )
}

fn field_jump_field_row(
    label: &str,
    type_name: &str,
    search: &str,
    selected: bool,
    colors: UiColors,
) -> Div {
    let label_key = label.to_string();
    let type_key = format!("field-jump-type:{label_key}");
    div()
        .h(px(32.))
        .flex_none()
        .rounded(colors.radius)
        .px_2()
        .flex()
        .items_center()
        .gap_3()
        .text_size(ui_text_size(14.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(colors.text)
        .cursor_pointer()
        .when(selected, |this| this.bg(colors.hover))
        .hover(move |style| style.bg(colors.hover))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .debug_selector(move || format!("field-jump-label:{label_key}"))
                .child(data_filter_menu_label(label, Some(search), colors)),
        )
        .when(!type_name.is_empty(), |this| {
            this.child(
                // 类型只作提示，超长时截断，避免挤掉左侧字段名。
                div()
                    .debug_selector(move || type_key.clone())
                    .flex_none()
                    .max_w(px(150.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(ui_text_size(12.))
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(colors.muted)
                    .child(type_name.to_string()),
            )
        })
}
