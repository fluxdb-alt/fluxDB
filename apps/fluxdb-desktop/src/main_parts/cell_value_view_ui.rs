// 单元格「View as」与显示时区的界面接线。
//
// 转换本身在 `fluxdb_app::apply_cell_view`，这里只负责菜单、选择状态和设置持久化；
// 编辑与保存始终使用原始值，视图转换不写回数据。

/// 全局与按列时区菜单共用的固定偏移档位。空串表示关闭；按列菜单额外提供「跟随全局」。
const DISPLAY_TIMEZONE_VALUES: [&str; 12] = [
    "",
    "UTC",
    "-08:00",
    "-05:00",
    "-04:00",
    "+01:00",
    "+02:00",
    "+03:00",
    "+05:30",
    "+08:00",
    "+09:00",
    "+12:00",
];

fn timezone_offset_label(value: &str) -> String {
    match value {
        "UTC" => "UTC".to_string(),
        offset if offset.starts_with('+') || offset.starts_with('-') => format!("UTC{offset}"),
        other => other.to_string(),
    }
}

fn display_timezone_option_label(value: &str) -> SharedString {
    match value {
        "" => tr("app.settings.data.timezone_off"),
        "none" => tr("app.cell_detail.timezone_off"),
        other => timezone_offset_label(other).into(),
    }
}

fn cell_view_mode_label(mode: CellViewMode) -> SharedString {
    match mode {
        CellViewMode::Raw => tr("app.cell_detail.view_as.raw"),
        CellViewMode::Timestamp => tr("app.cell_detail.view_as.timestamp"),
        CellViewMode::JsonPretty => tr("app.cell_detail.view_as.json_pretty"),
        CellViewMode::JsonMinify => tr("app.cell_detail.view_as.json_minify"),
        CellViewMode::XmlPretty => tr("app.cell_detail.view_as.xml_pretty"),
        CellViewMode::XmlMinify => tr("app.cell_detail.view_as.xml_minify"),
        CellViewMode::Base64Encode => tr("app.cell_detail.view_as.base64_encode"),
        CellViewMode::Base64Decode => tr("app.cell_detail.view_as.base64_decode"),
        CellViewMode::UrlEncode => tr("app.cell_detail.view_as.url_encode"),
        CellViewMode::UrlDecode => tr("app.cell_detail.view_as.url_decode"),
        CellViewMode::RadixHex => tr("app.cell_detail.view_as.radix_hex"),
        CellViewMode::RadixDec => tr("app.cell_detail.view_as.radix_dec"),
        CellViewMode::RadixBin => tr("app.cell_detail.view_as.radix_bin"),
        CellViewMode::RadixOct => tr("app.cell_detail.view_as.radix_oct"),
    }
}

fn column_timezone_key(
    connection_id: ConnectionId,
    database: Option<&str>,
    schema: Option<&str>,
    table: &str,
    column: &str,
) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        connection_id.0,
        database.unwrap_or(""),
        schema.unwrap_or(""),
        table,
        column
    )
}

fn effective_display_timezone(settings: &Settings, column_key: &str) -> Option<String> {
    match settings
        .column_display_timezones
        .get(column_key)
        .map(String::as_str)
    {
        Some("none") => None,
        Some(value) if !value.trim().is_empty() => Some(value.to_string()),
        _ => {
            let global = settings.display_timezone.trim();
            (!global.is_empty()).then(|| global.to_string())
        }
    }
}

fn cell_view_mode_for(
    this: &NavicatMain,
    key: QueryPaneKey,
    row: usize,
    column: usize,
) -> CellViewMode {
    this.cell_view_modes
        .get(&key)
        .filter(|selection| selection.row == row && selection.column == column)
        .map(|selection| selection.mode)
        .unwrap_or(CellViewMode::Raw)
}

fn set_cell_view_mode(
    this: &mut NavicatMain,
    key: QueryPaneKey,
    row: usize,
    column: usize,
    mode: CellViewMode,
) {
    if mode == CellViewMode::Raw {
        this.cell_view_modes.remove(&key);
    } else {
        this.cell_view_modes.insert(
            key,
            CellViewSelection {
                row,
                column,
                mode,
            },
        );
    }
}

fn set_column_display_timezone(
    this: &mut NavicatMain,
    column_key: String,
    value: Option<String>,
    cx: &mut Context<NavicatMain>,
) {
    let mut settings = this.controller.state().settings.clone();
    match value {
        None => {
            settings.column_display_timezones.remove(&column_key);
        }
        Some(value) => {
            settings.column_display_timezones.insert(column_key, value);
        }
    }
    let _ = this.controller.dispatch(AppCommand::SaveSettings(settings));
    let _ = this
        .storage
        .save_settings(&this.controller.state().settings);
    this.settings_editor_draft.column_display_timezones = this
        .controller
        .state()
        .settings
        .column_display_timezones
        .clone();
    cx.notify();
}

#[derive(Clone)]
struct ViewAsMenuItemContext {
    raw_text: Rc<String>,
    effective_timezone: Option<String>,
    pane_key: QueryPaneKey,
    row: usize,
    column: usize,
    view: WeakEntity<NavicatMain>,
    popover: WeakEntity<PopoverState>,
    colors: UiColors,
}

fn view_as_menu_item(
    label: SharedString,
    active: bool,
    target: CellViewMode,
    context: ViewAsMenuItemContext,
) -> Div {
    let fg = if active {
        context.colors.text
    } else {
        context.colors.muted
    };
    let item = div()
        .px_1p5()
        .py_1()
        .rounded(context.colors.radius * 0.5)
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .hover(move |style| style.bg(context.colors.hover))
        .child(
            div()
                .w(px(14.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(if active {
                    app_icon(AppIcon::Check, 12., context.colors.text).into_any_element()
                } else {
                    div().into_any_element()
                }),
        )
        .child(
            div()
                .w_full()
                .text_size(ui_text_size(12.))
                .font_weight(if active {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(fg)
                .child(label),
        );
    item.on_mouse_down(MouseButton::Left, move |_, window, cx| {
        let raw_text = Rc::clone(&context.raw_text);
        let effective_timezone = context.effective_timezone.clone();
        let view = context.view.clone();
        let _ = view.update(cx, |this, cx| {
            let result = if target == CellViewMode::Raw {
                Ok(String::new())
            } else {
                apply_cell_view(target, raw_text.as_str(), effective_timezone.as_deref())
            };
            match result {
                Ok(_) => {
                    set_cell_view_mode(this, context.pane_key, context.row, context.column, target);
                    cx.notify();
                }
                Err(error) => {
                    this.show_message(
                        format!("{}: {error}", tr("app.cell_detail.view_as_failed")),
                        AppMessageKind::Warning,
                        cx,
                    );
                }
            }
        });
        let _ = context
            .popover
            .update(cx, |state, cx| state.dismiss(window, cx));
    })
}

fn cell_detail_view_as_menu(
    pane_key: QueryPaneKey,
    view_state: &CellDetailViewHeaderState,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Popover {
    let current_mode = view_state.mode;
    let view = cx.entity().downgrade();
    let trigger = Button::new(SharedString::from(format!(
        "cell-detail-view-as-trigger-{}-{}",
        pane_key.tab_id.0, pane_key.pane_id.0
    )))
    .ghost()
    .xsmall()
    .h(px(20.))
    .px_1p5()
    .gap_1()
    .tooltip(tr("app.cell_detail.view_as_tip"))
    .child(
        div()
            .text_size(ui_text_size(11.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(if current_mode == CellViewMode::Raw {
                colors.muted
            } else {
                colors.text
            })
            .child(cell_view_mode_label(current_mode)),
    )
    .child(app_icon(AppIcon::ChevronDown, 10., colors.muted));

    let raw_text = Rc::clone(&view_state.raw_text);
    let effective_timezone = view_state.effective_timezone.clone();
    let row = view_state.row;
    let column = view_state.column;
    Popover::new(gpui::ElementId::Name(SharedString::from(format!(
        "cell-detail-view-as-{}-{}",
        pane_key.tab_id.0, pane_key.pane_id.0
    ))))
    .appearance(false)
    .anchor(Anchor::TopRight)
    .trigger(trigger)
    .content(move |_, _, cx| {
        let popover = cx.entity().downgrade();
        let context = ViewAsMenuItemContext {
            raw_text: Rc::clone(&raw_text),
            effective_timezone: effective_timezone.clone(),
            pane_key,
            row,
            column,
            view: view.clone(),
            popover: popover.clone(),
            colors,
        };
        let items = CellViewMode::ALL
            .into_iter()
            .map(|target| {
                view_as_menu_item(
                    cell_view_mode_label(target),
                    target == current_mode,
                    target,
                    context.clone(),
                )
            })
            .collect::<Vec<_>>();
        div()
            .w(px(180.))
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.panel_bg)
            .shadow_md()
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(items)
    })
}

fn timezone_menu_item(
    label: SharedString,
    active: bool,
    value: Option<&'static str>,
    column_key: String,
    view: WeakEntity<NavicatMain>,
    popover: WeakEntity<PopoverState>,
    colors: UiColors,
) -> Div {
    let fg = if active { colors.text } else { colors.muted };
    let item = div()
        .px_1p5()
        .py_1()
        .rounded(colors.radius * 0.5)
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .hover(move |style| style.bg(colors.hover))
        .child(
            div()
                .w(px(14.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(if active {
                    app_icon(AppIcon::Check, 12., colors.text).into_any_element()
                } else {
                    div().into_any_element()
                }),
        )
        .child(
            div()
                .w_full()
                .text_size(ui_text_size(12.))
                .font_weight(if active {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(fg)
                .child(label),
        );
    item.on_mouse_down(MouseButton::Left, move |_, window, cx| {
        let value = value.map(str::to_string);
        let _ = view.update(cx, |this, cx| {
            set_column_display_timezone(this, column_key.clone(), value, cx);
        });
        let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
    })
}

fn cell_detail_timezone_menu(
    column_key: String,
    column_override: Option<String>,
    effective_timezone: Option<String>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Popover {
    let view = cx.entity().downgrade();
    let trigger_label = match effective_timezone.as_deref() {
        Some(timezone) => display_timezone_option_label(timezone),
        None => display_timezone_option_label("none"),
    };
    let trigger = Button::new(SharedString::from(format!(
        "cell-detail-timezone-trigger-{column_key}"
    )))
    .ghost()
    .xsmall()
    .h(px(20.))
    .px_1p5()
    .gap_1()
    .tooltip(tr("app.cell_detail.timezone_tip"))
    .child(app_icon(AppIcon::CalendarClock, 12., colors.muted))
    .child(
        div()
            .text_size(ui_text_size(11.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(if effective_timezone.is_some() {
                colors.text
            } else {
                colors.muted
            })
            .child(trigger_label),
    )
    .child(app_icon(AppIcon::ChevronDown, 10., colors.muted));

    Popover::new(gpui::ElementId::Name(SharedString::from(format!(
        "cell-detail-timezone-{column_key}"
    ))))
    .appearance(false)
    .anchor(Anchor::TopRight)
    .trigger(trigger)
    .content(move |_, _, cx| {
        let popover = cx.entity().downgrade();
        let mut items = vec![
            timezone_menu_item(
                tr("app.cell_detail.timezone_follow_global"),
                column_override.is_none(),
                None,
                column_key.clone(),
                view.clone(),
                popover.clone(),
                colors,
            ),
            timezone_menu_item(
                display_timezone_option_label("none"),
                column_override.as_deref() == Some("none"),
                Some("none"),
                column_key.clone(),
                view.clone(),
                popover.clone(),
                colors,
            ),
        ];
        for value in DISPLAY_TIMEZONE_VALUES.into_iter().filter(|value| !value.is_empty()) {
            items.push(timezone_menu_item(
                display_timezone_option_label(value),
                column_override.as_deref() == Some(value),
                Some(value),
                column_key.clone(),
                view.clone(),
                popover.clone(),
                colors,
            ));
        }
        div()
            .w(px(180.))
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.panel_bg)
            .shadow_md()
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(items)
    })
}

fn settings_display_timezone_row(
    settings: &Settings,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let view = cx.entity().downgrade();
    let current = settings.display_timezone.clone();
    let trigger = Button::new("settings-display-timezone-trigger")
        .ghost()
        .xsmall()
        .h(px(22.))
        .px_1p5()
        .gap_1()
        .child(
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.text)
                .child(display_timezone_option_label(current.as_str())),
        )
        .child(app_icon(AppIcon::ChevronDown, 10., colors.muted));
    let menu = Popover::new(("settings-display-timezone", 0usize))
        .appearance(false)
        .anchor(Anchor::TopRight)
        .trigger(trigger)
        .content(move |_, _, cx| {
            let popover = cx.entity().downgrade();
            let items = DISPLAY_TIMEZONE_VALUES
                .into_iter()
                .map(|value| {
                    let active = current == value;
                    let item_view = view.clone();
                    let item_popover = popover.clone();
                    let item = div()
                        .px_1p5()
                        .py_1()
                        .rounded(colors.radius * 0.5)
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .child(
                            div()
                                .w(px(14.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(if active {
                                    app_icon(AppIcon::Check, 12., colors.text).into_any_element()
                                } else {
                                    div().into_any_element()
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_size(ui_text_size(12.))
                                .font_weight(if active {
                                    gpui::FontWeight::SEMIBOLD
                                } else {
                                    gpui::FontWeight::NORMAL
                                })
                                .text_color(if active { colors.text } else { colors.muted })
                                .child(display_timezone_option_label(value)),
                        );
                    item.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        let _ = item_view.update(cx, |this, cx| {
                            this.settings_editor_draft.display_timezone = value.to_string();
                            cx.notify();
                        });
                        let _ = item_popover.update(cx, |state, cx| state.dismiss(window, cx));
                    })
                })
                .collect::<Vec<_>>();
            div()
                .w(px(160.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow_md()
                .p_1()
                .flex()
                .flex_col()
                .gap_0p5()
                .children(items)
        });
    settings_row_container("settings-display-timezone", colors)
        .min_h(px(52.))
        .py_2()
        .child(settings_row_label(
            tr("app.settings.data.display_timezone"),
            tr("app.settings.data.display_timezone_detail"),
            AppIcon::CalendarClock,
            colors,
        ))
        .child(menu)
}

/// 详情面板渲染所需的只读视图状态（显示文本与菜单状态一次算好，避免每帧重复转换）。
struct CellDetailViewHeaderState {
    row: usize,
    column: usize,
    raw_text: Rc<String>,
    display_text: Rc<String>,
    mode: CellViewMode,
    effective_timezone: Option<String>,
    column_key: String,
    column_timezone: Option<String>,
    allowed: bool,
}

fn data_editor_column_timezone_key(editor: &DataEditorState, column: &str) -> String {
    column_timezone_key(
        editor.object.connection_id,
        editor.object.database.as_deref(),
        editor.object.schema.as_deref(),
        &editor.object.name,
        column,
    )
}

fn query_result_column_timezone_key(this: &NavicatMain, key: QueryPaneKey, column: &str) -> String {
    let (connection_id, database, schema) = this
        .controller
        .state()
        .tabs
        .iter()
        .find(|tab| tab.id == key.tab_id)
        .and_then(|tab| match &tab.kind {
            TabKind::QueryEditor(editor) => Some((
                editor.connection_id,
                editor.database.clone(),
                editor.schema.clone(),
            )),
            _ => None,
        })
        .unwrap_or((ConnectionId(0), None, None));
    column_timezone_key(
        connection_id,
        database.as_deref(),
        schema.as_deref(),
        "",
        column,
    )
}

fn build_cell_detail_view_state(
    row: usize,
    column: usize,
    raw_text: String,
    mode: CellViewMode,
    settings: &Settings,
    column_key: String,
    allowed: bool,
) -> CellDetailViewHeaderState {
    let effective_timezone = effective_display_timezone(settings, &column_key);
    let display_text = if mode == CellViewMode::Raw {
        apply_display_timezone(&raw_text, effective_timezone.as_deref())
    } else {
        apply_cell_view(mode, &raw_text, effective_timezone.as_deref())
            .unwrap_or_else(|_| raw_text.clone())
    };
    let column_timezone = settings.column_display_timezones.get(&column_key).cloned();
    CellDetailViewHeaderState {
        row,
        column,
        raw_text: Rc::new(raw_text),
        display_text: Rc::new(display_text),
        mode,
        effective_timezone,
        column_key,
        column_timezone,
        allowed,
    }
}
