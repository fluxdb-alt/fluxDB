fn settings_personalization_panel(
    settings: &Settings,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            settings_panel_group(
                tr("app.settings.personalization.group.table"),
                colors,
            )
            .child(settings_personalization_striped_row(settings, colors, cx))
            .child(settings_switch_row(
                "settings-personalization-auto-fit-columns",
                tr("app.settings.personalization.auto_fit_columns"),
                tr("app.settings.personalization.auto_fit_columns_detail"),
                AppIcon::AlignLeft,
                settings.data_table_auto_fit_columns,
                colors,
                |settings, checked| settings.data_table_auto_fit_columns = checked,
                false,
                cx,
            )),
        )
        .child(
            settings_panel_group(
                tr("app.settings.personalization.group.editor"),
                colors,
            )
            .child(settings_switch_row(
                "settings-personalization-line-numbers",
                tr("app.settings.personalization.line_numbers"),
                tr("app.settings.personalization.line_numbers_detail"),
                AppIcon::List,
                settings.editor_show_line_numbers,
                colors,
                |settings, checked| settings.editor_show_line_numbers = checked,
                // 行号列宽参与布局，预览时同步到已打开的编辑器。
                true,
                cx,
            )),
        )
        .child(
            settings_panel_group(
                tr("app.settings.personalization.group.window"),
                colors,
            )
            .child(settings_close_to_tray_row(
                settings.close_to_tray,
                colors,
                cx,
            )),
        )
}

/// 斑马纹开关与深浅档位放在同一行：深度只在开启斑马纹时生效，合并后关系更直观。
fn settings_personalization_striped_row(
    settings: &Settings,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let striped = settings.data_table_striped;
    let depth = u64::from(settings.data_table_stripe_depth.min(2));
    let this = cx.entity().downgrade();
    settings_action_row_with_id(
        "settings-personalization-striped",
        tr("app.settings.personalization.striped"),
        tr("app.settings.personalization.striped_detail"),
        AppIcon::Table,
        colors,
    )
    .child(
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(
                        [
                            (tr("app.settings.personalization.depth.light"), 0u64),
                            (tr("app.settings.personalization.depth.medium"), 1),
                            (tr("app.settings.personalization.depth.strong"), 2),
                        ]
                        .into_iter()
                        .map(|(label, value)| {
                            Button::new(SharedString::from(format!(
                                "settings-personalization-stripe-depth:{value}"
                            )))
                            .label(label)
                            .small()
                            .rounded(colors.radius)
                            .when(depth == value, |button| button.primary())
                            .disabled(!striped)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.settings_editor_draft.data_table_stripe_depth = value as u8;
                                // 深度写的是主题 token，预览即可看到隔行底色变化。
                                this.preview_settings(cx);
                                cx.notify();
                            }))
                        }),
                    ),
            )
            .child(
                Switch::new("settings-personalization-striped")
                    .checked(striped)
                    .on_click(move |checked, _, cx| {
                        // Switch 的 on_click 只给 `&mut App`，经弱实体回到视图上下文。
                        let _ = this.update(cx, |this, cx| {
                            this.settings_editor_draft.data_table_striped = *checked;
                            this.preview_settings(cx);
                            cx.notify();
                        });
                    }),
            ),
    )
}

#[cfg(target_os = "macos")]
fn settings_close_to_tray_row(
    checked: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    settings_switch_row(
        "settings-personalization-close-to-tray",
        tr("app.settings.personalization.close_to_tray"),
        tr("app.settings.personalization.close_to_tray_detail"),
        AppIcon::Minus,
        checked,
        colors,
        |settings, checked| settings.close_to_tray = checked,
        false,
        cx,
    )
}

/// Linux 无系统托盘；Windows 的隐藏/恢复路径尚未验证，保持现有退出行为并明确提示。
#[cfg(not(target_os = "macos"))]
fn settings_close_to_tray_row(
    _checked: bool,
    colors: UiColors,
    _cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    settings_preference_row(
        tr("app.settings.personalization.close_to_tray"),
        tr("app.settings.personalization.close_to_tray_unsupported"),
        AppIcon::Minus,
        tr("app.settings.status.unsupported"),
        colors,
    )
}

#[cfg(test)]
mod personalization_settings_tests {
    use super::*;

    /// 脏检查与字段映射必须覆盖全部个性化项，漏一项会导致保存按钮不亮或保存丢值。
    #[test]
    fn dirty_check_and_apply_cover_every_personalization_field() {
        let saved = Settings::default();
        let mut draft = saved.clone();
        assert!(!settings_personalization_changed(&saved, &draft));

        draft.data_table_striped = !saved.data_table_striped;
        draft.data_table_stripe_depth = 2;
        draft.data_table_auto_fit_columns = !saved.data_table_auto_fit_columns;
        draft.editor_show_line_numbers = !saved.editor_show_line_numbers;
        draft.close_to_tray = !saved.close_to_tray;
        assert!(settings_personalization_changed(&saved, &draft));

        let mut applied = saved.clone();
        settings_apply_personalization_fields(&mut applied, &draft);
        assert!(!settings_personalization_changed(&applied, &draft));
    }
}
