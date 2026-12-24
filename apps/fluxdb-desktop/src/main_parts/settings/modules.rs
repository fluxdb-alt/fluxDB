// 设置 - 功能模块：按需开启数据库客户端 / HTTP API 请求 / 个人知识库。
//
// 模块开关即时生效：关闭后隐藏入口与对应设置分组，已打开且未保存内容的标签页
// 自动关闭；有未保存内容的标签页保留并提示，数据配置本身不删除。

fn settings_modules_panel(
    state: &AppState,
    settings: &Settings,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let database_links = [
        (SettingsPanelSection::Editor, AppIcon::Query),
        (SettingsPanelSection::Data, AppIcon::Table),
        (SettingsPanelSection::ConnectionSecurity, AppIcon::Key),
        (SettingsPanelSection::DatabaseSupport, AppIcon::Database),
    ];
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(settings_modules_card(
            "settings-module-database",
            tr("app.settings.modules.database"),
            tr("app.settings.modules.database_detail"),
            AppIcon::Database,
            settings.database_enabled,
            tr("app.settings.modules.database_stats")
                .replace("%{count}", &state.connections.len().to_string())
                .replace("%{kinds}", &database_support_entries().len().to_string()),
            tr("app.settings.modules.database_off_note"),
            &database_links,
            |settings, checked| settings.database_enabled = checked,
            colors,
            cx,
        ))
        .child(settings_modules_card(
            "settings-module-http",
            tr("app.settings.modules.http"),
            tr("app.settings.modules.http_detail"),
            AppIcon::Broadcast,
            settings.http_enabled,
            tr("app.settings.modules.http_stats").replace(
                "%{count}",
                &settings.http_environments.len().to_string(),
            ),
            tr("app.settings.modules.http_off_note"),
            &[],
            |settings, checked| settings.http_enabled = checked,
            colors,
            cx,
        ))
        .child(settings_modules_card(
            "settings-module-knowledge",
            tr("app.settings.modules.knowledge"),
            tr("app.settings.modules.knowledge_detail"),
            AppIcon::BookOpen,
            settings.knowledge_enabled,
            tr("app.settings.modules.knowledge_stats").replace(
                "%{count}",
                &state.knowledge.documents.len().to_string(),
            ),
            tr("app.settings.modules.knowledge_off_note"),
            &[],
            |settings, checked| settings.knowledge_enabled = checked,
            colors,
            cx,
        ))
        .child(
            div()
                .rounded(colors.radius_lg)
                .bg(colors.panel_alt)
                .px_3()
                .py_3()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.settings.modules.hint")),
        )
}

#[allow(clippy::too_many_arguments)]
fn settings_modules_card(
    id: &'static str,
    title: SharedString,
    detail: SharedString,
    icon: AppIcon,
    checked: bool,
    stats: impl Into<SharedString>,
    off_note: impl Into<SharedString>,
    links: &[(SettingsPanelSection, AppIcon)],
    apply: fn(&mut Settings, bool),
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let stats = stats.into();
    let off_note = off_note.into();
    let this = cx.entity().downgrade();
    let status_label = if checked {
        tr("app.settings.status.enabled")
    } else {
        tr("app.settings.status.disabled")
    };
    let status_color = if checked {
        colors.success
    } else {
        colors.muted
    };
    let has_links = !links.is_empty();
    let mut link_row = div().flex().items_center().gap_2().flex_wrap();
    for (section, link_icon) in links {
        let section = *section;
        link_row = link_row.child(
            Button::new(SharedString::from(format!(
                "settings-module-link:{id}:{section:?}"
            )))
            .small()
            .ghost()
            .rounded(colors.radius)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(app_icon(*link_icon, 12., colors.muted))
                    .child(settings_section_label(section))
                    .child(app_icon(AppIcon::ChevronRight, 11., colors.muted)),
            )
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.settings_panel_section = section;
                cx.notify();
            })),
        );
    }
    div()
        .id(SharedString::from(id))
        .debug_selector(move || format!("settings-module-card:{id}"))
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .flex()
        .flex_col()
        .child(
            div()
                .px_4()
                .py_3()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .size(px(36.))
                        .flex_none()
                        .rounded(colors.radius)
                        .bg(colors.panel_alt)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(app_icon(icon, 18., colors.text)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(ui_text_size(14.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(colors.text)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .h(px(20.))
                                        .px_2()
                                        .rounded(colors.radius)
                                        .bg(status_color.alpha(0.12))
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .text_size(ui_text_size(11.))
                                        .text_color(status_color)
                                        .child(app_icon(
                                            if checked {
                                                AppIcon::Check
                                            } else {
                                                AppIcon::CircleSlash
                                            },
                                            11.,
                                            status_color,
                                        ))
                                        .child(status_label),
                                ),
                        )
                        .child(
                            div()
                                .text_size(ui_text_size(12.))
                                .text_color(colors.muted)
                                .child(detail),
                        ),
                )
                .child(
                    div()
                        .debug_selector({
                            let selector = format!("{id}-switch");
                            move || selector.clone()
                        })
                        .child(
                            Switch::new(id)
                                .checked(checked)
                                .on_click(move |checked, _, cx| {
                                    let _ = this.update(cx, |this, cx| {
                                        apply(&mut this.settings_editor_draft, *checked);
                                        save_settings_section_from_ui(
                                            this,
                                            SettingsPanelSection::Modules,
                                            cx,
                                        );
                                        cx.notify();
                                    });
                                }),
                        ),
                ),
        )
        .child(
            div()
                .border_t_1()
                .border_color(colors.border_soft)
                .px_4()
                .py_2()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(stats),
                ),
        )
        .when(checked && has_links, |this| {
            this.child(
                div()
                    .px_4()
                    .pb_3()
                    .child(link_row),
            )
        })
        .when(!checked, |this| {
            this.child(
                div()
                    .border_t_1()
                    .border_color(colors.border_soft)
                    .px_4()
                    .py_2()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(off_note),
            )
        })
}
