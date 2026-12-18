// 本地 MCP 管理：单实例控制与对外数据源读写策略。
//
// 边界：UI 只读 AppState 中的公开列表并派发 AppCommand，不接触 SQLite 或凭据；
// 按用户要求不做客户端配置导出。

/// 数据源写入策略的人读标签。
fn ai_mcp_write_policy_label(policy: &str) -> SharedString {
    match policy {
        "read_only" => tr("app.ai.mcp.policy.read_only"),
        "read_write" => tr("app.ai.mcp.policy.read_write"),
        _ => tr("app.ai.mcp.policy.default"),
    }
}

/// 一行 MCP 数据源：连接名 + 写入策略下拉（只读 / 允许读写 / 默认）。
///
/// 选择「默认」表示跟随全局策略；保存就地派发并做对象级 CAS。
fn ai_mcp_datasource_row(
    datasource: &fluxdb_app::AiMcpDatasourceItem,
    global: fluxdb_core::McpWritePolicy,
    colors: UiColors,
    this: WeakEntity<NavicatMain>,
) -> gpui::AnyElement {
    let selected = datasource.write_policy.clone();
    let profile_id = datasource.profile_id.clone();
    let connection_id = datasource.connection_id;
    let revision = datasource.revision;
    let effective = if selected == "read_only" {
        tr("app.ai.mcp.policy.read_only")
    } else if selected == "read_write" {
        tr("app.ai.mcp.policy.read_write")
    } else if global.allows_write() {
        tr("app.ai.mcp.policy.default_read_write")
    } else {
        tr("app.ai.mcp.policy.default_read_only")
    };
    let resource = if datasource.resource_kind == "redis" {
        "Redis".into()
    } else {
        tr("app.ai.mcp.resource.relational")
    };
    div()
        .border_t_1()
        .border_color(colors.border_soft)
        .px_4()
        .py_3()
        .min_h(px(56.))
        .flex()
        .items_center()
        .gap_3()
        .child(app_icon_box(
            if datasource.resource_kind == "redis" {
                AppIcon::List
            } else {
                AppIcon::Table
            },
            26.,
            15.,
            colors.muted,
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(datasource.connection_name.clone()),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.ai.mcp.current_policy").replace(
                            "%{resource}",
                            &resource,
                        ).replace("%{policy}", &effective)),
                ),
        )
        .child(
            div()
                .w(px(150.))
                .flex()
                .items_center()
                .justify_end()
                .child(
                    Button::new(SharedString::from(format!(
                        "ai-mcp-datasource-policy:{connection_id}"
                    )))
                    .debug_selector({
                        let id = connection_id;
                        move || format!("ai-mcp-datasource-policy:{id}")
                    })
                    .small()
                    .cursor_pointer()
                    .min_w(px(130.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(ai_mcp_write_policy_label(&selected))
                            .child(app_icon(AppIcon::ChevronDown, 12., colors.muted)),
                    )
                    .dropdown_menu_with_anchor(gpui::Anchor::TopRight, {
                        let this = this.clone();
                        let profile_id = profile_id.clone();
                        move |menu, _, _| {
                            let mut menu = menu.min_w(px(180.));
                            for (value, label) in [
                                ("default", tr("app.ai.mcp.policy.default_follow")),
                                ("read_only", tr("app.ai.mcp.policy.read_only")),
                                ("read_write", tr("app.ai.mcp.policy.read_write")),
                            ] {
                                let this = this.clone();
                                let profile_id = profile_id.clone();
                                let option_id =
                                    format!("ai-mcp-datasource-policy-option:{connection_id}:{value}");
                                let selected = selected == value;
                                menu = menu.item(
                                    PopupMenuItem::element(move |_, _| {
                                        div()
                                            .id(SharedString::from(option_id.clone()))
                                            .debug_selector({
                                                let id = option_id.clone();
                                                move || id.clone()
                                            })
                                            .child(label.clone())
                                    })
                                    .checked(selected)
                                    .on_click(move |_, _, cx| {
                                        let profile_id = profile_id.clone();
                                        let value = value.to_string();
                                        let _ = this.clone().update(cx, |view, cx| {
                                            view.save_mcp_datasource_policy(
                                                &profile_id,
                                                connection_id,
                                                value,
                                                revision,
                                                cx,
                                            );
                                        });
                                    }),
                                );
                            }
                            menu
                        }
                    }),
                ),
        )
        .child(
            div()
                .w(px(56.))
                .flex()
                .items_center()
                .justify_end()
                .child(
                    Button::new(SharedString::from(format!(
                        "ai-mcp-datasource-remove:{connection_id}"
                    )))
                    .debug_selector({
                        let id = connection_id;
                        move || format!("ai-mcp-datasource-remove:{id}")
                    })
                    .small()
                    .ghost()
                    .cursor_pointer()
                    .child(tr("app.ai.mcp.remove"))
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let profile_id = profile_id.clone();
                            let _ = this.clone().update(cx, |view, cx| {
                                view.remove_mcp_datasource(&profile_id, connection_id, cx);
                            });
                        }
                    }),
                ),
        )
        .into_any_element()
}


/// HTTP 文件夹数据源面板：列出已授权文件夹，每行写入策略 + 新增/移除入口。
fn ai_mcp_http_sources_panel(
    state: &AppState,
    folders: &[fluxdb_core::HttpFolder],
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> GroupBox {
    let global = state.ai_execution_policy.mcp_default;
    let sources = state
        .ai_mcp_http_sources
        .iter()
        .filter(|source| source.profile_id == fluxdb_app::DEFAULT_MCP_PROFILE_ID)
        .collect::<Vec<_>>();
    let mut panel = settings_panel_group(tr("app.ai.mcp.http_sources"), colors).child(
        div()
            .px_4()
            .py_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(tr("app.ai.mcp.http_source_help")),
            )
            .child(ai_mcp_http_source_add_button(
                state,
                folders,
                fluxdb_app::DEFAULT_MCP_PROFILE_ID,
                colors,
                cx,
            )),
    );
    if sources.is_empty() {
        panel = panel.child(
            div()
                .px_4()
                .py_3()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.ai.mcp.no_http_source")),
        );
    }
    for source in sources {
        panel = panel.child(ai_mcp_http_source_row(
            source,
            global,
            colors,
            cx.entity().downgrade(),
        ));
    }
    panel
}

fn ai_mcp_http_source_label(folder_id: &str, folder_path: &str) -> SharedString {
    if folder_id == fluxdb_app::HTTP_TOOL_ROOT_ID {
        tr("app.ai.mcp.http_root")
    } else if folder_path.is_empty() {
        SharedString::from(folder_id.to_string())
    } else {
        SharedString::from(folder_path.to_string())
    }
}

/// 「新增文件夹」下拉：列出尚未授权的文件夹（含集合根），点选即以「默认」策略授权。
fn ai_mcp_http_source_add_button(
    state: &AppState,
    folders: &[fluxdb_core::HttpFolder],
    profile_id: &str,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> gpui::AnyElement {
    let existing: std::collections::HashSet<&str> = state
        .ai_mcp_http_sources
        .iter()
        .filter(|source| source.profile_id == profile_id)
        .map(|source| source.folder_id.as_str())
        .collect();
    let mut candidates: Vec<(String, SharedString)> = Vec::new();
    if !existing.contains(fluxdb_app::HTTP_TOOL_ROOT_ID) {
        candidates.push((
            fluxdb_app::HTTP_TOOL_ROOT_ID.to_string(),
            tr("app.ai.mcp.http_root"),
        ));
    }
    for folder in folders {
        if existing.contains(folder.id.as_str()) {
            continue;
        }
        let path = fluxdb_app::http_tool_folder_path(folders, Some(&folder.id));
        let label = if path.is_empty() {
            SharedString::from(folder.id.clone())
        } else {
            SharedString::from(path)
        };
        candidates.push((folder.id.clone(), label));
    }
    candidates.sort_by(|left, right| left.1.cmp(&right.1));
    let has_candidates = !candidates.is_empty();
    let owner = cx.entity().downgrade();
    let profile_id = profile_id.to_string();
    Button::new("ai-mcp-http-source-new")
        .debug_selector(|| "ai-mcp-http-source-new".into())
        .small()
        .ghost()
        .cursor_pointer()
        .disabled(!has_candidates)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(app_icon(AppIcon::Plus, 12., colors.muted))
                .child(tr("app.ai.mcp.add_http_source")),
        )
        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
            if candidates.is_empty() {
                return menu.item(
                    PopupMenuItem::element(|_, _| {
                        div()
                            .px_3()
                            .py_2()
                            .text_size(ui_text_size(11.))
                            .child(tr("app.ai.mcp.no_http_candidate"))
                    })
                    .disabled(true),
                );
            }
            let mut menu = menu.min_w(px(260.));
            for (folder_id, label) in &candidates {
                let folder_id = folder_id.clone();
                let owner = owner.clone();
                let profile_id = profile_id.clone();
                let label = label.clone();
                let option_id = format!("ai-mcp-http-source-add:{folder_id}");
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        div()
                            .id(SharedString::from(option_id.clone()))
                            .debug_selector({
                                let id = option_id.clone();
                                move || id.clone()
                            })
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(label.clone())
                    })
                    .on_click(move |_, _, cx| {
                        let profile_id = profile_id.clone();
                        let folder_id = folder_id.clone();
                        let _ = owner.update(cx, |this, cx| {
                            this.save_mcp_http_source_policy(
                                &profile_id,
                                &folder_id,
                                "default".to_string(),
                                None,
                                cx,
                            );
                        });
                    }),
                );
            }
            menu
        })
        .into_any_element()
}

/// 一行已授权的 HTTP 文件夹：标签 + 写入策略下拉 + 移除。
fn ai_mcp_http_source_row(
    source: &fluxdb_app::AiMcpHttpSourceItem,
    global: fluxdb_core::McpWritePolicy,
    colors: UiColors,
    this: WeakEntity<NavicatMain>,
) -> gpui::AnyElement {
    let selected = source.write_policy.clone();
    let profile_id = source.profile_id.clone();
    let folder_id = source.folder_id.clone();
    let revision = source.revision;
    let label = ai_mcp_http_source_label(&source.folder_id, &source.folder_path);
    let effective = if selected == "read_only" {
        tr("app.ai.mcp.policy.read_only")
    } else if selected == "read_write" {
        tr("app.ai.mcp.policy.read_write")
    } else if global.allows_write() {
        tr("app.ai.mcp.policy.default_read_write")
    } else {
        tr("app.ai.mcp.policy.default_read_only")
    };
    let is_root = source.folder_id == fluxdb_app::HTTP_TOOL_ROOT_ID;
    let row_id = source.folder_id.clone();
    div()
        .border_t_1()
        .border_color(colors.border_soft)
        .px_4()
        .py_3()
        .min_h(px(56.))
        .flex()
        .items_center()
        .gap_3()
        .child(app_icon_box(
            if is_root { AppIcon::Globe } else { AppIcon::Folder },
            26.,
            15.,
            colors.muted,
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.ai.mcp.current_policy").replace(
                            "%{resource}",
                            "HTTP",
                        ).replace("%{policy}", &effective)),
                ),
        )
        .child(
            div()
                .w(px(150.))
                .flex()
                .items_center()
                .justify_end()
                .child(
                    Button::new(SharedString::from(format!(
                        "ai-mcp-http-source-policy:{row_id}"
                    )))
                    .debug_selector({
                        let id = row_id.clone();
                        move || format!("ai-mcp-http-source-policy:{id}")
                    })
                    .small()
                    .cursor_pointer()
                    .min_w(px(130.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(ai_mcp_write_policy_label(&selected))
                            .child(app_icon(AppIcon::ChevronDown, 12., colors.muted)),
                    )
                    .dropdown_menu_with_anchor(gpui::Anchor::TopRight, {
                        let this = this.clone();
                        let profile_id = profile_id.clone();
                        let folder_id = folder_id.clone();
                        move |menu, _, _| {
                            let mut menu = menu.min_w(px(180.));
                            for (value, label) in [
                                ("default", tr("app.ai.mcp.policy.default_follow")),
                                ("read_only", tr("app.ai.mcp.policy.read_only")),
                                ("read_write", tr("app.ai.mcp.policy.read_write")),
                            ] {
                                let this = this.clone();
                                let profile_id = profile_id.clone();
                                let folder_id = folder_id.clone();
                                let option_id = format!(
                                    "ai-mcp-http-source-policy-option:{folder_id}:{value}"
                                );
                                let selected = selected == value;
                                menu = menu.item(
                                    PopupMenuItem::element(move |_, _| {
                                        div()
                                            .id(SharedString::from(option_id.clone()))
                                            .debug_selector({
                                                let id = option_id.clone();
                                                move || id.clone()
                                            })
                                            .child(label.clone())
                                    })
                                    .checked(selected)
                                    .on_click(move |_, _, cx| {
                                        let profile_id = profile_id.clone();
                                        let folder_id = folder_id.clone();
                                        let value = value.to_string();
                                        let _ = this.clone().update(cx, |view, cx| {
                                            view.save_mcp_http_source_policy(
                                                &profile_id,
                                                &folder_id,
                                                value,
                                                Some(revision),
                                                cx,
                                            );
                                        });
                                    }),
                                );
                            }
                            menu
                        }
                    }),
                ),
        )
        .child(
            div()
                .w(px(56.))
                .flex()
                .items_center()
                .justify_end()
                .child(
                    Button::new(SharedString::from(format!(
                        "ai-mcp-http-source-remove:{row_id}"
                    )))
                    .debug_selector({
                        let id = row_id.clone();
                        move || format!("ai-mcp-http-source-remove:{id}")
                    })
                    .small()
                    .ghost()
                    .cursor_pointer()
                    .child(tr("app.ai.mcp.remove"))
                    .on_click({
                        let this = this.clone();
                        move |_, _, cx| {
                            let profile_id = profile_id.clone();
                            let folder_id = folder_id.clone();
                            let _ = this.clone().update(cx, |view, cx| {
                                view.remove_mcp_http_source(&profile_id, &folder_id, cx);
                            });
                        }
                    }),
                ),
        )
        .into_any_element()
}

include!("ai_mcp_control.rs");
