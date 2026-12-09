// 设置 - 功能模块：按需开启数据库客户端 / HTTP API 请求。
//
// 关闭模块只影响入口与对应标签页；设置在保存时生效（与其它分区一致的草稿模型）。

fn settings_modules_panel(
    settings: &Settings,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            settings_panel_group(tr("app.settings.modules.group"), colors)
                .child(settings_modules_switch_row(
                    "settings-module-database",
                    tr("app.settings.modules.database"),
                    tr("app.settings.modules.database_detail"),
                    AppIcon::Database,
                    settings.database_enabled,
                    |settings, checked| settings.database_enabled = checked,
                    colors,
                    cx,
                ))
                .child(settings_modules_switch_row(
                    "settings-module-http",
                    tr("app.settings.modules.http"),
                    tr("app.settings.modules.http_detail"),
                    AppIcon::Broadcast,
                    settings.http_enabled,
                    |settings, checked| settings.http_enabled = checked,
                    colors,
                    cx,
                )),
        )
        .child(
            div()
                .rounded(colors.radius_lg)
                .bg(colors.panel_alt)
                .px_3()
                .py_3()
                .text_size(ui_text_size(13.))
                .text_color(colors.muted)
                .child(tr("app.settings.modules.hint")),
        )
}

/// 模块开关行：与系统页性能诊断同构，用弱实体在 App 上下文中改草稿。
#[allow(clippy::too_many_arguments)]
fn settings_modules_switch_row(
    id: &'static str,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    icon: AppIcon,
    checked: bool,
    apply: fn(&mut Settings, bool),
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let this = cx.entity().downgrade();
    settings_action_row_with_id(id, title, detail, icon, colors).child(
        Switch::new(id)
            .checked(checked)
            .on_click(move |checked, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    apply(&mut this.settings_editor_draft, *checked);
                    cx.notify();
                });
            }),
    )
}
