fn tree(
    arrow: impl IntoElement,
    glyph: &'static str,
    text: String,
    indent: u8,
    selected: bool,
    star: bool,
    accent_color: Option<gpui::Rgba>,
    colors: UiColors,
) -> Div {
    tree_with_highlight(
        arrow,
        glyph,
        text,
        indent,
        selected,
        star,
        accent_color,
        None,
        None,
        None,
        colors,
    )
}

#[allow(clippy::too_many_arguments)]
fn tree_with_highlight(
    arrow: impl IntoElement,
    glyph: &'static str,
    text: String,
    indent: u8,
    selected: bool,
    star: bool,
    accent_color: Option<gpui::Rgba>,
    selected_bg: Option<gpui::Rgba>,
    highlight_query: Option<&str>,
    trailing: Option<String>,
    colors: UiColors,
) -> Div {
    let selected_bg = selected_bg.unwrap_or(colors.tree_selected);
    let row_bg = if selected {
        selected_bg
    } else {
        colors.tree_bg
    };
    let hover_bg = if selected { selected_bg } else { colors.hover };

    // 行背景撑满整行：虚拟化列表不提供外层全宽容器（旧整树由外层 w_full 约束），
    // 故行根必须自身 w_full，否则 selected/hover 背景只包内容宽度。
    div()
        .w_full()
        .h(px(26.))
        .mx_1()
        .rounded(colors.radius_lg)
        .pl(px(6. + indent as f32 * 16.))
        .pr_2()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(13.))
        .text_color(colors.text)
        .bg(row_bg)
        .hover(move |style| style.bg(hover_bg))
        .child(
            div()
                .w(px(18.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(arrow),
        )
        .child(
            div()
                .w(px(20.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(match glyph {
                    "database" => rgb(0xf0b400),
                    "schema" => rgb(0x2f80ed),
                    "table" | "tables" => rgb(0x10b85f),
                    "refreshing" => rgb(0x10b85f),
                    "view" | "views" => rgb(0x9333ea),
                    "procedures" => rgb(0x2087ff),
                    "functions" => rgb(0xf59e0b),
                    "▦" => rgb(0x12b826),
                    "#" => rgb(0xf59e0b),
                    "⌁" => rgb(0x2588ff),
                    "⚡" => rgb(0xff8a00),
                    "┃" => rgb(0x12b826),
                    _ => rgb(0x3b4048),
                })
                .child(tree_icon(glyph)),
        )
        .when_some(accent_color, |this, color| {
            this.child(div().size(px(7.)).rounded_full().bg(color))
        })
        .child(
            div()
                .flex_1()
                .h_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .flex()
                .items_center()
                .child(highlighted_tree_label(&text, highlight_query, colors)),
        )
        .when_some(trailing, |this, trailing| {
            // 表名先截断，大小列保持完整；弱化色避免和表名抢注意力。
            this.child(
                div()
                    .flex_none()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(trailing),
            )
        })
        .when(star, |this| {
            this.child(div().w(px(18.)).text_color(rgb(0xffc400)).child("★"))
        })
}

fn highlighted_tree_label(text: &str, query: Option<&str>, colors: UiColors) -> Div {
    let mut label = div()
        .flex()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_color(colors.text);
    let Some(query) = query.filter(|query| !query.is_empty()) else {
        return label.child(text.to_string());
    };
    let lower_text = text.to_ascii_lowercase();
    let Some(first_match) = lower_text.find(query) else {
        return label.child(text.to_string());
    };

    let highlight_bg = if colors.is_dark {
        rgb(0x5b4513)
    } else {
        rgb(0xffe7a3)
    };
    let highlight_text = if colors.is_dark {
        rgb(0xffd166)
    } else {
        rgb(0x8a4b00)
    };
    let mut cursor = 0;
    let mut search_from = first_match;
    while let Some(relative_start) = lower_text[search_from..].find(query) {
        let start = search_from + relative_start;
        let end = start + query.len();
        if start > cursor {
            label = label.child(text[cursor..start].to_string());
        }
        label = label.child(
            div()
                .rounded(colors.radius * 0.5)
                .px(px(1.5))
                .bg(highlight_bg)
                .text_color(highlight_text)
                .child(text[start..end].to_string()),
        );
        cursor = end;
        search_from = end;
    }
    if cursor < text.len() {
        label = label.child(text[cursor..].to_string());
    }
    label
}

fn tree_icon(glyph: &'static str) -> gpui::AnyElement {
    if glyph == "refreshing" {
        return refreshing_icon_with_color(16., rgb(0x10b85f)).into_any_element();
    }

    if matches!(glyph, "query" | "queries") {
        return app_icon(AppIcon::FileSql, 16., rgb(0x2588ff));
    }

    if matches!(glyph, "backup") {
        return app_icon(AppIcon::Save, 16., rgb(0x3b4048));
    }

    if matches!(glyph, "er") {
        return app_icon(AppIcon::Schema, 16., rgb(0x8b5cf6));
    }

    if let Some(path) = tree_icon_path(glyph) {
        img(path).size(px(16.)).into_any_element()
    } else {
        div()
            .text_size(ui_text_size(15.))
            .text_color(match glyph {
                "▦" => rgb(0x12b826),
                "#" => rgb(0xf59e0b),
                "⌁" => rgb(0x2588ff),
                "⚡" => rgb(0xff8a00),
                "┃" => rgb(0x12b826),
                _ => rgb(0x3b4048),
            })
            .child(glyph)
            .into_any_element()
    }
}

fn tree_icon_path(glyph: &str) -> Option<&'static str> {
    match glyph {
        "database" => Some("tree/database.svg"),
        "schema" => Some("tree/schema.svg"),
        "table" | "tables" => Some("tree/table.svg"),
        // 暂无字典图标，复用表图标；分组/对象名本身已能区分。
        "dictionary" | "dictionaries" => Some("tree/table.svg"),
        "view" | "views" => Some("tree/view.svg"),
        "collection" => Some("tree/collection.svg"),
        "procedures" => Some("tree/procedure.svg"),
        "functions" => Some("tree/function.svg"),
        "folder" => Some("tree/folder.svg"),
        "folder-open" => Some("tree/folder-open.svg"),
        _ => None,
    }
}

fn arrow_element(expanded: bool, colors: UiColors) -> gpui::AnyElement {
    app_icon(
        if expanded {
            AppIcon::ChevronDown
        } else {
            AppIcon::ChevronRight
        },
        12.,
        colors.muted,
    )
}

fn empty_arrow_element() -> gpui::AnyElement {
    div().size(px(12.)).into_any_element()
}

fn loading_spinner(size: f32) -> impl IntoElement {
    loading_spinner_with_color(size, rgb(0x667085))
}

fn loading_spinner_with_color(size: f32, color: gpui::Rgba) -> impl IntoElement {
    svg()
        .size(px(size))
        .path("spinner.svg")
        .text_color(color)
        .with_animation(
            "tree_loading_spinner",
            Animation::new(Duration::from_secs_f64(0.75))
                .repeat()
                .with_easing(ease_in_out),
            |this, delta| this.with_transformation(Transformation::rotate(percentage(delta))),
        )
}

fn refreshing_icon_with_color(size: f32, color: gpui::Rgba) -> impl IntoElement {
    svg()
        .size(px(size))
        .path(app_icon_path(AppIcon::Refresh))
        .text_color(color)
        .with_animation(
            "tree_refreshing_icon",
            Animation::new(Duration::from_secs_f64(0.75))
                .repeat()
                .with_easing(ease_in_out),
            |this, delta| this.with_transformation(Transformation::rotate(percentage(delta))),
        )
}

/// 数据库节点整行点击是否应触发展开/加载子节点。
/// Redis 数据库节点整行点击只负责打开数据库，key 列表不放进侧边栏。
fn database_row_click_expands(database_kind: ObjectKind) -> bool {
    database_kind != ObjectKind::RedisDb
}

fn database_tree(
    connection_id: ConnectionId,
    database_path: ObjectPath,
    indent: u8,
    expanded: bool,
    loading: bool,
    has_loaded_children: bool,
    selected: bool,
    pinned: bool,
    connection_color_hex: &str,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let database = database_path
        .database
        .clone()
        .unwrap_or_else(|| database_path.name.clone());
    let database_for_click = database_path.clone();
    let database_for_open = database_path.clone();
    let database_for_menu = database_path.clone();
    let is_redis_db = database_path.kind == ObjectKind::RedisDb;
    // Redis 数据库节点不展开子树，整行点击直接打开 Redis 数据页。
    let arrow: gpui::AnyElement = if !database_row_click_expands(database_path.kind) {
        empty_arrow_element()
    } else if loading {
        loading_spinner(13.).into_any_element()
    } else {
        arrow_element(expanded, colors)
    };
    tree_with_highlight(
        arrow,
        "database",
        database,
        indent,
        selected,
        pinned,
        selected.then_some(connection_color_rgba(connection_color_hex)),
        Some(connection_color_row_bg(connection_color_hex, colors)),
        None,
        None,
        colors,
    )
    .debug_selector(move || {
        let database = database_path
            .database
            .clone()
            .unwrap_or_else(|| database_path.name.clone());
        format!("database-row:{database}")
    })
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            this.close_context_menus(cx);
            if is_redis_db {
                // 单击打开 Redis 数据浏览（键浏览器）；双击打开 Redis Workbench 命令执行器。
                let db_number = database_for_open
                    .database
                    .as_deref()
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(0);
                if event.click_count >= 2 {
                    this.dispatch(
                        AppCommand::OpenRedisWorkbench {
                            connection_id,
                            database: db_number,
                        },
                        cx,
                    );
                } else {
                    this.dispatch(AppCommand::OpenDataEditor(database_for_open.clone()), cx);
                }
            } else {
                // 其他数据库类型保持原行为：整行点击展开/加载子节点。
                this.toggle_database_tree(
                    connection_id,
                    database_for_click.clone(),
                    has_loaded_children,
                    cx,
                );
            }
            cx.stop_propagation();
        }),
    )
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            this.show_database_context_menu(
                DatabaseContextMenu {
                    connection_id,
                    database_path: database_for_menu.clone(),
                    database: database_for_menu
                        .database
                        .clone()
                        .unwrap_or_else(|| database_for_menu.name.clone()),
                    position: event.position,
                    expanded,
                    backup_only: false,
                },
                window,
                cx,
            );
            cx.stop_propagation();
        }),
    )
}

fn schema_tree(
    connection_id: ConnectionId,
    schema_path: ObjectPath,
    schema: String,
    indent: u8,
    expanded: bool,
    loading: bool,
    has_loaded_children: bool,
    selected: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let schema_for_click = schema_path.clone();
    let database_for_menu = schema_path.clone();
    let schema_name_for_menu = schema.clone();
    let arrow: gpui::AnyElement = if loading {
        loading_spinner(13.).into_any_element()
    } else {
        arrow_element(expanded, colors)
    };
    let schema_selector = schema.clone();
    tree_with_highlight(
        arrow, "schema", schema, indent, selected, false, None, None, None, None, colors,
    )
    .debug_selector(move || format!("schema-row:{schema_selector}"))
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, _, _, cx| {
            this.close_context_menus(cx);
            this.toggle_schema_tree(
                connection_id,
                schema_for_click.clone(),
                has_loaded_children,
                cx,
            );
            cx.stop_propagation();
        }),
    )
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            let database = database_for_menu
                .database
                .clone()
                .unwrap_or_else(|| database_for_menu.name.clone());
            this.show_schema_context_menu(
                SchemaContextMenu {
                    connection_id,
                    database,
                    schema: schema_name_for_menu.clone(),
                    position: event.position,
                },
                window,
                cx,
            );
            cx.stop_propagation();
        }),
    )
}

fn object_group_tree(
    connection_id: ConnectionId,
    database_path: ObjectPath,
    database: String,
    // PG 下为所属 schema；非 schema 分桶数据库为 `None`。展开态 key 与右键菜单作用域都要用。
    schema: Option<String>,
    group: ObjectGroup,
    indent: u8,
    expanded: bool,
    refreshing: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    // 备份节点单击开 tab 需要 ObjectPath 的独立副本（右键闭包已消费 database_path）。
    let database_path_for_open = database_path.clone();
    let schema_for_toggle = schema.clone();
    let schema_for_menu = schema.clone();
    let glyph = if refreshing {
        "refreshing"
    } else {
        group.icon_key()
    };
    tree(
        arrow_element(expanded, colors),
        glyph,
        group.label().to_string(),
        indent,
        false,
        false,
        None,
        colors,
    )
    .debug_selector({
        let database = database.clone();
        move || format!("object-group-row:{}:{database}", group.key())
    })
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            this.close_context_menus(cx);
            // 备份节点单击：打开该库的备份列表 tab（不再展开子行）。
            // 新建备份入口保留在右键菜单；运行中任务在备份 tab 内展示。
            if group == ObjectGroup::Backup {
                this.dispatch(
                    AppCommand::OpenBackupList(database_path_for_open.clone()),
                    cx,
                );
            } else if group == ObjectGroup::ErDiagram {
                // ER 图节点单击：打开整库 ER 关系图 tab（画布原型），不展开子行。
                this.dispatch(
                    AppCommand::OpenErDiagram(database_path_for_open.clone()),
                    cx,
                );
            } else {
                this.toggle_object_group_tree(
                    connection_id,
                    database.clone(),
                    schema_for_toggle.as_deref(),
                    group,
                    cx,
                );
                // 双击「表」分组：展开态已由两次单击恢复原状，再打开表概览。
                if group == ObjectGroup::Tables && event.click_count >= 2 {
                    let parent = match &schema_for_toggle {
                        // PG 的表按 schema 分桶；概览父对象必须是 schema 路径。
                        Some(schema) => ObjectPath {
                            connection_id,
                            database: Some(database.clone()),
                            schema: Some(schema.clone()),
                            name: schema.clone(),
                            kind: ObjectKind::Schema,
                        },
                        None => database_path_for_open.clone(),
                    };
                    this.open_object_list(parent, cx);
                }
            }
            cx.stop_propagation();
        }),
    )
    .when(
        group == ObjectGroup::Tables || group == ObjectGroup::Backup,
        |this| {
            this.on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if group == ObjectGroup::Backup {
                        // 备份节点右键弹出该库的菜单（内含「备份」→ 新建备份），
                        // 而非单击就打开弹框。
                        this.show_database_context_menu(
                            DatabaseContextMenu {
                                connection_id,
                                database_path: database_path.clone(),
                                database: database_path
                                    .database
                                    .clone()
                                    .unwrap_or_else(|| database_path.name.clone()),
                                position: event.position,
                                expanded,
                                backup_only: true,
                            },
                            window,
                            cx,
                        );
                    } else {
                        this.show_table_group_context_menu(
                            TableGroupContextMenu {
                                connection_id,
                                database_path: database_path.clone(),
                                database: database_path
                                    .database
                                    .clone()
                                    .unwrap_or_else(|| database_path.name.clone()),
                                schema: schema_for_menu.clone(),
                                position: event.position,
                            },
                            window,
                            cx,
                        );
                    }
                    cx.stop_propagation();
                }),
            )
        },
    )
}

fn table_folder_tree(
    parent_key: String,
    name: &str,
    indent: u8,
    expanded: bool,
    selected_table_folder: Option<&(String, String)>,
    pending_rename_table_folder: Option<&PendingRenameTableFolder>,
    rename_input: Entity<InputState>,
    search_query: Option<&str>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let name = name.to_string();
    let selected = selected_table_folder.is_some_and(|(selected_parent, selected_name)| {
        selected_parent == &parent_key && selected_name == &name
    });
    let renaming = pending_rename_table_folder
        .is_some_and(|pending| pending.parent_key == parent_key && pending.original_name == name);
    let row_bg = if selected || renaming {
        colors.tree_selected
    } else {
        colors.tree_bg
    };
    let hover_bg = if selected || renaming {
        colors.tree_selected
    } else {
        colors.hover
    };
    let click_parent_key = parent_key.clone();
    let click_name = name.clone();
    let menu_parent_key = parent_key.clone();
    let menu_name = name.clone();

    // 行背景撑满整行：虚拟化列表不提供外层全宽容器（旧整树由外层 w_full 约束），
    // 故行根必须自身 w_full，否则 selected/hover 背景只包内容宽度。
    div()
        .w_full()
        .h(px(26.))
        .mx_1()
        .rounded(colors.radius_lg)
        .pl(px(6. + indent as f32 * 16.))
        .pr_2()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(13.))
        .text_color(colors.text)
        .bg(row_bg)
        .hover(move |style| style.bg(hover_bg))
        .when(!renaming, |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.close_context_menus(cx);
                    this.toggle_table_folder_tree(click_parent_key.clone(), click_name.clone(), cx);
                    cx.stop_propagation();
                }),
            )
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.select_table_folder(menu_parent_key.clone(), menu_name.clone(), cx);
                this.show_table_folder_context_menu(
                    TableFolderContextMenu {
                        parent_key: menu_parent_key.clone(),
                        name: menu_name.clone(),
                        position: event.position,
                    },
                    window,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(18.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(arrow_element(expanded, colors)),
        )
        .child(
            div()
                .w(px(20.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(tree_icon(if expanded { "folder-open" } else { "folder" })),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .flex()
                .items_center()
                .when(renaming, |this| {
                    this.child(
                        div()
                            .w_full()
                            .h(px(22.))
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(if colors.is_dark {
                                rgb(0x5e6673)
                            } else {
                                rgb(0x9ca3af)
                            })
                            .bg(colors.input_bg)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Input::new(&rename_input)
                                    .small()
                                    .appearance(false)
                                    .focus_bordered(false)
                                    .w_full()
                                    .h_full()
                                    .px_1()
                                    .text_size(ui_text_size(13.)),
                            ),
                    )
                })
                .when(!renaming, |this| {
                    this.child(highlighted_tree_label(&name, search_query, colors))
                }),
        )
}

/// 表大小标签：窄侧边栏、未知大小、0 字节都不占用行宽。
/// 0 在 MySQL/PG 里既可能是空表，也可能是统计未更新，展示「0 B」会误导。
fn table_size_label(object: &ObjectSummary, show: bool) -> Option<String> {
    show.then_some(object.size_bytes)
        .flatten()
        .filter(|bytes| *bytes > 0)
        .map(fluxdb_core::format_byte_length)
}

/// 表行悬停提示：完整表名 + 表注释（无注释时只显示表名）。
/// 表名在窄侧边栏会被截断，注释不占用行高，用悬停补充最合适。
fn table_row_tooltip(object: &ObjectSummary) -> String {
    match object
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|comment| !comment.is_empty())
    {
        Some(comment) => format!("{} — {comment}", object.path.name),
        None => object.path.name.clone(),
    }
}

/// `is_mongo` 由调用方按连接类型给出：Mongo 集合走集合工作台，其余走数据编辑器。
#[allow(clippy::too_many_arguments)]
fn table_tree(
    object: &ObjectSummary,
    indent: u8,
    active_object_path: Option<&ObjectPath>,
    connection_color_hex: &str,
    pinned: bool,
    search_query: Option<&str>,
    is_mongo: bool,
    show_size: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let path = object.path.clone();
    let menu_path = object.path.clone();
    let is_table = object.path.kind == ObjectKind::Table;
    let is_dictionary = object.path.kind == ObjectKind::Dictionary;
    let size_label = table_size_label(object, show_size);
    let is_routine = matches!(
        object.path.kind,
        ObjectKind::Procedure | ObjectKind::Function
    );
    let mongo_read_only = object.path.kind == ObjectKind::View;
    let selected = active_object_path == Some(&object.path);
    tree_with_highlight(
        empty_arrow_element(),
        object_glyph(object.path.kind),
        object.path.name.clone(),
        indent,
        selected,
        pinned,
        selected.then_some(connection_color_rgba(connection_color_hex)),
        Some(connection_color_row_bg(connection_color_hex, colors)),
        search_query,
        size_label,
        colors,
    )
    .debug_selector({
        let name = object.path.name.clone();
        move || {
            if is_routine {
                format!("routine-tree-row:{name}")
            } else {
                format!("table-tree-row:{name}")
            }
        }
    })
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, _event: &MouseDownEvent, _, cx| {
            this.close_context_menus(cx);
            if is_routine || is_dictionary {
                // 字典没有可编辑的数据页；直接打开对象 DDL。
                this.open_routine_ddl(path.clone(), cx);
            } else if is_mongo {
                this.dispatch(
                    AppCommand::OpenMongoCollection {
                        object: path.clone(),
                        read_only: mongo_read_only,
                    },
                    cx,
                );
            } else {
                this.dispatch(AppCommand::OpenDataEditor(path.clone()), cx);
            }
            cx.stop_propagation();
        }),
    )
    .when(is_table || is_mongo, |this| {
        let mongo_menu_path = menu_path.clone();
        this.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                if is_mongo {
                    this.show_collection_context_menu(
                        CollectionContextMenu {
                            object_path: mongo_menu_path.clone(),
                            position: event.position,
                            read_only: mongo_read_only,
                        },
                        window,
                        cx,
                    );
                } else {
                    this.show_table_context_menu(
                        TableContextMenu {
                            object_path: menu_path.clone(),
                            position: event.position,
                            submenu: None,
                        },
                        window,
                        cx,
                    );
                }
                cx.stop_propagation();
            }),
        )
    })
}

fn saved_query_tree(
    query: &SavedQuery,
    indent: u8,
    search_query: Option<&str>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let query_id = query.id;
    tree_with_highlight(
        empty_arrow_element(),
        "query",
        query.name.clone(),
        indent,
        false,
        false,
        None,
        None,
        search_query,
        None,
        colors,
    )
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, _, _, cx| {
            this.close_context_menus(cx);
            this.open_saved_query(query_id, cx);
            cx.stop_propagation();
        }),
    )
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            this.show_saved_query_context_menu(query_id, event.position, window, cx);
            cx.stop_propagation();
        }),
    )
    .debug_selector(move || format!("saved-query-row:{query_id}"))
}

fn group_tree(
    group_id: ConnectionGroupId,
    name: &str,
    collapsed: bool,
    renaming: bool,
    rename_input: Entity<InputState>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let name = name.to_string();

    div()
        .w_full()
        .h(px(30.))
        .mx_1()
        .rounded(colors.radius_lg)
        .border_l_4()
        .border_color(hsla(0., 0., 0., 0.))
        .pl(px(10.))
        .pr_2()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(13.))
        .text_color(colors.text)
        .when(renaming, |this| {
            this.bg(if colors.is_dark {
                rgb(0x202326)
            } else {
                rgb(0xf0f2f5)
            })
        })
        .hover(move |style| style.bg(colors.hover))
        .drag_over::<DraggedConnection>(move |style, _, _, _| {
            style.bg(colors.tree_selected).border_color(rgb(0xf5a400))
        })
        .on_drop(cx.listener(move |this, drag: &DraggedConnection, _, cx| {
            this.move_connection_into_group(drag.connection_id, group_id, cx);
            cx.stop_propagation();
        }))
        .when(!renaming, |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.close_context_menus(cx);
                    let _ = this
                        .controller
                        .dispatch(AppCommand::ToggleConnectionGroup(group_id));
                    this.persist_sidebar_layout();
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.show_group_context_menu(group_id, event.position, window, cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(TREE_ARROW_COL_WIDTH))
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .child(arrow_element(!collapsed, colors)),
        )
        .child(
            div()
                .size(px(TREE_ICON_COL_WIDTH))
                .flex()
                .items_center()
                .justify_center()
                .child(tree_icon(if collapsed { "folder" } else { "folder-open" })),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .flex()
                .items_center()
                .when(renaming, |this| {
                    this.child(
                        div()
                            .w_full()
                            .h(px(24.))
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(if colors.is_dark {
                                rgb(0x5e6673)
                            } else {
                                rgb(0x9ca3af)
                            })
                            .bg(if colors.is_dark {
                                rgb(0x22262c)
                            } else {
                                rgb(0xffffff)
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                Input::new(&rename_input)
                                    .small()
                                    .appearance(false)
                                    .focus_bordered(false)
                                    .w_full()
                                    .h_full()
                                    .px_1()
                                    .text_size(ui_text_size(13.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            ),
                    )
                })
                .when(!renaming, |this| {
                    this.font_weight(gpui::FontWeight::SEMIBOLD).child(name)
                }),
        )
}

fn connection_tree(
    connection: &ConnectionState,
    settings: &Settings,
    connecting: bool,
    indent: u8,
    group_id: Option<ConnectionGroupId>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    let color_hex = connection_config_color_hex(&connection.config.options);
    let color = connection_color_rgba(color_hex);
    let row_bg = connection_color_row_bg(color_hex, colors);
    let connection_id = connection.config.id;
    let connected = connection.connected;
    let level = connection
        .config
        .access_level_id()
        .and_then(|id| settings.access_level(id));
    let read_only = fluxdb_app::connection_is_read_only(&connection.config);
    let dragged_connection = DraggedConnection {
        connection_id,
        name: connection.config.name.clone(),
    };

    div()
        .id(("connection-tree", connection_id.0))
        .debug_selector(move || format!("connection-row:{}", connection_id.0))
        .w_full()
        .h(px(30.))
        .mx_1()
        .rounded(colors.radius_lg)
        .border_l_4()
        .border_color(color)
        .bg(row_bg)
        .pl(px(10. + indent as f32 * 16.))
        .pr_2()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .hover(move |style| style.bg(colors.hover))
        .on_drag(dragged_connection, |drag, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| drag.clone())
        })
        .drag_over::<DraggedConnection>(move |style, _, _, _| {
            style.bg(colors.tree_selected).border_color(rgb(0xf5a400))
        })
        .on_drop(cx.listener(move |this, drag: &DraggedConnection, _, cx| {
            this.move_connection_after(drag.connection_id, connection_id, group_id, cx);
            cx.stop_propagation();
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.close_context_menus(cx);
                if this.connecting_connections.contains(&connection_id) {
                    cx.stop_propagation();
                    return;
                }

                if connected {
                    this.dispatch(AppCommand::ToggleConnectionExpanded(connection_id), cx);
                } else if event.click_count >= 2 {
                    this.open_connection_from_sidebar(connection_id, cx);
                }
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.show_connection_context_menu(connection_id, event.position, window, cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(TREE_ARROW_COL_WIDTH))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .child(if connecting {
                    loading_spinner(13.).into_any_element()
                } else if connection.expanded {
                    arrow_element(true, colors)
                } else {
                    arrow_element(false, colors)
                }),
        )
        .child(
            div()
                .size(px(TREE_ICON_COL_WIDTH))
                .rounded(colors.radius)
                // 品牌 logo 自带留白差异大，用主题色底板统一轮廓，避免透底后大小参差。
                .bg(colors.panel_alt)
                .border_1()
                .border_color(colors.border_soft)
                .flex()
                .items_center()
                .justify_center()
                .child(img(database_kind_icon_path(connection.config.kind)).size(px(15.))),
        )
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(ui_text_size(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .child(connection.config.name.clone()),
        )
        .when_some(level, move |this, level| {
            let level_color = connection_color_rgba(&level.color);
            this.child(
                div()
                    .debug_selector(move || format!("connection-level:{}", connection_id.0))
                    .flex_none()
                    .h(px(18.))
                    .px(px(5.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgba_with_alpha(level_color, 0.45))
                    .bg(rgba_with_alpha(level_color, 0.14))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(ui_text_size(10.))
                    .text_color(colors.text)
                    .child(div().size(px(6.)).rounded_full().bg(level_color))
                    .child(level.name.clone()),
            )
        })
        .when(level.is_none() && read_only, |this| {
            this.child(
                div()
                    .px(px(5.))
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .text_size(ui_text_size(10.))
                    .text_color(colors.muted)
                    .child(tr("app.sidebar.read_only")),
            )
        })
        .when(connection.connected, |this| {
            this.child(div().size(px(7.)).rounded_full().bg(rgb(0x16a34a)))
        })
}

fn connection_config_color_hex(options: &BTreeMap<String, String>) -> &str {
    options
        .get(CONNECTION_COLOR_OPTION)
        .map(String::as_str)
        .unwrap_or(DEFAULT_CONNECTION_COLOR)
}

fn connection_color_rgba(hex: &str) -> gpui::Rgba {
    CONNECTION_COLOR_PALETTE
        .iter()
        .find(|(candidate, _)| *candidate == hex)
        .map(|(_, value)| rgb(*value))
        .or_else(|| {
            let raw = hex.trim().trim_start_matches('#');
            (raw.len() == 6)
                .then(|| u32::from_str_radix(raw, 16).ok())
                .flatten()
                .map(rgb)
        })
        .unwrap_or_else(|| rgb(0x202124))
}

/// 连接绑定的访问级别颜色；未绑定或级别已删除时返回 `None`。
fn connection_level_color_hex<'a>(
    settings: &'a Settings,
    config: &ConnectionConfig,
) -> Option<&'a str> {
    let level_id = config.access_level_id()?;
    settings
        .access_level(level_id)
        .map(|level| level.color.as_str())
}

/// 页签/编辑器头部优先使用访问级别颜色，回退到连接自身颜色。
fn connection_title_color_hex<'a>(
    settings: &'a Settings,
    config: &'a ConnectionConfig,
) -> &'a str {
    connection_level_color_hex(settings, config)
        .unwrap_or_else(|| connection_config_color_hex(&config.options))
}

fn connection_color_row_bg(hex: &str, colors: UiColors) -> gpui::Rgba {
    if colors.is_dark {
        match hex {
            "#12c95b" => rgb(0x173225),
            "#fbbc04" => rgb(0x302914),
            "#ff7a00" => rgb(0x362516),
            "#ff3b45" => rgb(0x371d23),
            "#3478f6" => rgb(0x172a42),
            "#a142f4" => rgb(0x2c1d3a),
            _ => colors.panel_alt,
        }
    } else {
        match hex {
            "#12c95b" => rgb(0xe8f8ee),
            "#fbbc04" => rgb(0xfff6d9),
            "#ff7a00" => rgb(0xffeddc),
            "#ff3b45" => rgb(0xffe6e8),
            "#3478f6" => rgb(0xe7f0ff),
            "#a142f4" => rgb(0xf1e7ff),
            _ => rgb(0xe9ecef),
        }
    }
}

fn object_glyph(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Table => "table",
        ObjectKind::View => "view",
        ObjectKind::Dictionary => "dictionary",
        ObjectKind::Procedure => "procedures",
        ObjectKind::Function => "functions",
        ObjectKind::Column => "┃",
        ObjectKind::Index => "#",
        ObjectKind::Collection => "collection",
        ObjectKind::RedisKey => "●",
        ObjectKind::Schema => "schema",
        ObjectKind::Database | ObjectKind::RedisDb => "database",
    }
}

fn group_objects<'a>(
    connection: &'a ConnectionState,
    database: &str,
    schema: Option<&str>,
    group: ObjectGroup,
) -> Vec<&'a ObjectSummary> {
    connection
        .objects
        .iter()
        .filter(|object| object.path.database.as_deref().unwrap_or("main") == database)
        // PG 按 schema 分桶；非 schema 数据库传 `None` 不额外过滤。
        .filter(|object| match schema {
            Some(schema) => object.path.schema.as_deref() == Some(schema),
            None => true,
        })
        .filter(|object| match group {
            ObjectGroup::Tables => object.path.kind == ObjectKind::Table,
            ObjectGroup::Views => object.path.kind == ObjectKind::View,
            ObjectGroup::Dictionaries => object.path.kind == ObjectKind::Dictionary,
            ObjectGroup::Procedures => object.path.kind == ObjectKind::Procedure,
            ObjectGroup::Functions => object.path.kind == ObjectKind::Function,
            // Mongo 库里视图也是只读集合，与集合同列；其余连接不会出现该分组。
            ObjectGroup::Collections => matches!(
                object.path.kind,
                ObjectKind::Collection | ObjectKind::View
            ),
            ObjectGroup::Queries
            | ObjectGroup::Backup
            // ER 图节点单击开 tab、不展开子行，故不从对象目录取行。
            | ObjectGroup::ErDiagram => false,
        })
        .collect()
}

fn sorted_group_objects<'a>(
    connection: &'a ConnectionState,
    database: &str,
    schema: Option<&str>,
    group: ObjectGroup,
    pinned_tables: &BTreeSet<String>,
) -> Vec<&'a ObjectSummary> {
    let mut objects = group_objects(connection, database, schema, group);
    objects.sort_by_key(|object| {
        (
            !pinned_tables.contains(&table_tree_key(&object.path)),
            &object.path.name,
        )
    });
    objects
}

fn sorted_unassigned_group_objects<'a>(
    connection: &'a ConnectionState,
    database: &str,
    schema: Option<&str>,
    group: ObjectGroup,
    pinned_tables: &BTreeSet<String>,
    table_folder_assignments: &BTreeMap<String, (String, String)>,
) -> Vec<&'a ObjectSummary> {
    sorted_group_objects(connection, database, schema, group, pinned_tables)
        .into_iter()
        .filter(|object| !table_folder_assignments.contains_key(&table_tree_key(&object.path)))
        .collect()
}

fn sorted_folder_table_objects<'a>(
    connection: &'a ConnectionState,
    database: &str,
    folder_parent_key: &str,
    folder: &str,
    pinned_tables: &BTreeSet<String>,
    table_folder_assignments: &BTreeMap<String, (String, String)>,
) -> Vec<&'a ObjectSummary> {
    sorted_group_objects(
        connection,
        database,
        None,
        ObjectGroup::Tables,
        pinned_tables,
    )
    .into_iter()
    .filter(|object| {
        table_folder_assignments
            .get(&table_tree_key(&object.path))
            .is_some_and(|(parent_key, assigned_folder)| {
                parent_key == folder_parent_key && assigned_folder == folder
            })
    })
    .collect()
}

fn table_folder_parent_key(connection_id: ConnectionId, database: &str) -> String {
    format!("{}:{database}:tables", connection_id.0)
}

fn table_folder_tree_key(parent_key: &str, folder: &str) -> String {
    format!("{parent_key}:folder:{folder}")
}

fn table_folder_parent_key_for_object(path: &ObjectPath) -> String {
    table_folder_parent_key(path.connection_id, object_path_database_name(path))
}

fn sorted_table_folders<'a>(
    table_folders: &'a BTreeMap<String, Vec<String>>,
    connection_id: ConnectionId,
    database: &str,
) -> Vec<&'a String> {
    sorted_table_folders_for_parent(
        table_folders,
        &table_folder_parent_key(connection_id, database),
    )
}

fn sorted_table_folders_for_parent<'a>(
    table_folders: &'a BTreeMap<String, Vec<String>>,
    parent_key: &str,
) -> Vec<&'a String> {
    table_folders
        .get(parent_key)
        .map(|folders| folders.iter().collect::<Vec<_>>())
        .unwrap_or_default()
}

fn move_table_folder_name(folders: &mut [String], name: &str, direction: isize) {
    let Some(index) = folders.iter().position(|folder| folder == name) else {
        return;
    };
    let next = index.saturating_add_signed(direction);
    if next < folders.len() {
        folders.swap(index, next);
    }
}

fn next_table_folder_name(existing: &[String]) -> String {
    let mut name = tr("app.tree.new_folder").to_string();
    let mut index = 1;
    while existing.iter().any(|existing| existing == &name) {
        name = tr("app.tree.new_folder_indexed").replace("%{index}", &index.to_string());
        index += 1;
    }
    name
}

fn saved_queries_for_database<'a>(
    queries: &'a [SavedQuery],
    connection_id: ConnectionId,
    database: &str,
) -> Vec<&'a SavedQuery> {
    queries
        .iter()
        .filter(|query| query.connection_id == connection_id)
        .filter(|query| query.database.as_deref().unwrap_or("main") == database)
        .collect()
}

/// MySQL 实际连接时会用哪个默认库，规则和真正建立连接时一致。
fn effective_mysql_default_database(config: &ConnectionConfig) -> Option<String> {
    if !config.kind.is_mysql_family() {
        return None;
    }
    let resolved = config.mysql_resolved();
    connection_default_database(&resolved).filter(|database| !database.is_empty())
}

fn connection_databases(connection: &ConnectionState, include_system: bool) -> Vec<ObjectSummary> {
    let visible_databases = configured_visible_databases(&connection.config.options);
    // 用户还没选过要显示哪些库时，MySQL 类连接只显示默认库。
    // 空字符串表示用户选了“显示全部”，不能再按默认库筛。
    let mysql_default_database = if include_system
        || connection
            .config
            .options
            .contains_key(VISIBLE_DATABASES_OPTION)
    {
        None
    } else {
        effective_mysql_default_database(&connection.config)
    };
    let mut databases: BTreeMap<String, ObjectSummary> = BTreeMap::new();
    for object in &connection.objects {
        match object.path.kind {
            ObjectKind::Database | ObjectKind::Schema | ObjectKind::RedisDb => {
                let database = object
                    .path
                    .database
                    .clone()
                    .unwrap_or_else(|| object.path.name.clone());
                databases.entry(database).or_insert_with(|| object.clone());
            }
            ObjectKind::Table
            | ObjectKind::View
            | ObjectKind::Dictionary
            | ObjectKind::Procedure
            | ObjectKind::Function
            | ObjectKind::Collection
            | ObjectKind::RedisKey => {
                let database = object
                    .path
                    .database
                    .clone()
                    .unwrap_or_else(|| "main".to_string());
                databases
                    .entry(database.clone())
                    .or_insert_with(|| ObjectSummary {
                        path: ObjectPath {
                            connection_id: connection.config.id,
                            database: Some(database.clone()),
                            schema: None,
                            name: database,
                            kind: ObjectKind::Database,
                        },
                        rows: None,
                        size_bytes: None,
                        modified_at: None,
                        comment: None,
                        stable: None,
                    });
            }
            ObjectKind::Column | ObjectKind::Index => {}
        }
    }

    databases
        .into_values()
        .filter(|database| {
            let name = database_display_name(database);
            if let Some(visible) = &visible_databases {
                // 用户显式保存的可见库集合（可能已勾选系统库）原样展示。
                include_system || visible.contains(&name)
            } else if let Some(default_database) = &mysql_default_database {
                name == *default_database
            } else {
                // 未设置可见库筛选时，默认隐藏系统库；include_system=true（如“显示数据库”弹框
                // 的候选列表）则保留系统库，交由弹框内“显示系统库”开关控制展示。
                include_system
                    || !connection
                        .config
                        .kind
                        .is_system_database_name(&name)
            }
        })
        .collect()
}

/// 该库已加载的表/视图按 schema 分桶的升序 schema 名；无 schema（MySQL/SQLite/Redis）返回空。
///
/// PG 对象 `path.schema` 为 `Some`；空 schema / "main" 等非 schema 数据库视为未分桶。
///
/// schema 名两个来源都要纳入：schema 子对象本身（`kind=Schema`，名字在 `path.name`，
/// 展开库后即出现，无需先加载表）；以及已加载的表/视图（`kind=Table|View`，名字在
/// `path.schema`）。漏掉前者会导致库下面的 schema 层永远为空，表因此列不出来。
fn database_schemas(connection: &ConnectionState, database: &str) -> Vec<String> {
    let mut schemas: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for object in &connection.objects {
        let matches_db = object.path.database.as_deref().unwrap_or("main") == database;
        if !matches_db {
            continue;
        }
        match object.path.kind {
            ObjectKind::Schema => {
                // PG 的 schema 子对象：名字在 `path.name`（见 pg_list_schemas）。
                let schema = object.path.name.as_str();
                if !schema.is_empty() {
                    schemas.insert(schema.to_string());
                }
            }
            ObjectKind::Table
            | ObjectKind::View
            | ObjectKind::Procedure
            | ObjectKind::Function => {
                if let Some(schema) = object.path.schema.as_deref() {
                    if !schema.is_empty() {
                        schemas.insert(schema.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    schemas.into_iter().collect()
}

fn all_connection_database_names(connection: &ConnectionState) -> Vec<String> {
    let mut names = connection_databases_unfiltered(connection)
        .into_iter()
        .map(|database| database_display_name(&database))
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

fn connection_databases_unfiltered(connection: &ConnectionState) -> Vec<ObjectSummary> {
    let mut connection = connection.clone();
    connection.config.options.remove(VISIBLE_DATABASES_OPTION);
    // 候选列表需要包含系统库（供“显示系统库”开关勾选后加入可见库集合），
    // 与侧边栏默认隐藏系统库的展示策略分离。
    connection_databases(&connection, true)
}

fn database_display_name(database: &ObjectSummary) -> String {
    database
        .path
        .database
        .clone()
        .unwrap_or_else(|| database.path.name.clone())
}

fn configured_visible_databases(options: &BTreeMap<String, String>) -> Option<BTreeSet<String>> {
    options.get(VISIBLE_DATABASES_OPTION).and_then(|value| {
        let databases = value
            .lines()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>();
        (!databases.is_empty()).then_some(databases)
    })
}

/// 打开“选择显示数据库”时先勾哪些库。数据库已加载就看当前显示；
/// 没加载时从保存的选择或 MySQL 默认库来补，避免一次保存清空原来的选择。
fn initial_display_database_selection(connection: &ConnectionState) -> BTreeSet<String> {
    if !connection.objects.is_empty() {
        return connection_databases(connection, false)
            .iter()
            .map(database_display_name)
            .collect();
    }
    let visible_databases = configured_visible_databases(&connection.config.options);
    if let Some(visible_databases) = visible_databases {
        return visible_databases;
    }
    // 空字符串表示“显示全部”，这里不再补 MySQL 默认库。
    if connection
        .config
        .options
        .contains_key(VISIBLE_DATABASES_OPTION)
    {
        return BTreeSet::new();
    }
    effective_mysql_default_database(&connection.config)
        .into_iter()
        .collect()
}

fn connection_has_loaded_children(connection: &ConnectionState, database: &str) -> bool {
    connection.objects.iter().any(|object| {
        matches!(
            object.path.kind,
            ObjectKind::Table
            | ObjectKind::View
            | ObjectKind::Dictionary
            | ObjectKind::Procedure
            | ObjectKind::Function
            | ObjectKind::Collection
            | ObjectKind::RedisKey
        ) && object.path.database.as_deref().unwrap_or("main") == database
    })
}

fn database_tree_key(connection_id: ConnectionId, database: &str) -> String {
    format!("{}:{database}", connection_id.0)
}

/// 分组子项加载作用域 key：PG 表/视图按 schema 加载，其余数据库按库加载。
fn object_group_children_key(
    connection_id: ConnectionId,
    database: &str,
    schema: Option<&str>,
) -> String {
    match schema {
        Some(schema) => schema_tree_key(connection_id, database, schema),
        None => database_tree_key(connection_id, database),
    }
}

fn table_tree_key(path: &ObjectPath) -> String {
    format!(
        "{}:{}:{}:{}",
        path.connection_id.0,
        path.database.as_deref().unwrap_or("main"),
        path.schema.as_deref().unwrap_or(""),
        path.name.as_str()
    )
}

fn object_group_tree_key(
    connection_id: ConnectionId,
    database: &str,
    group: ObjectGroup,
) -> String {
    format!("{}:{database}:{}", connection_id.0, group.key())
}

/// 分组在 schema 作用域下的 key：PG 按 schema 分桶后，同一数据库不同 schema 的
/// “Tables/Views” 分组必须互不共享展开态，故 key 带 schema。
fn object_group_tree_key_scoped(
    connection_id: ConnectionId,
    database: &str,
    schema: Option<&str>,
    group: ObjectGroup,
) -> String {
    match schema {
        Some(schema) => {
            object_group_tree_key(connection_id, &format!("{database}.{schema}"), group)
        }
        None => object_group_tree_key(connection_id, database, group),
    }
}

/// PostgreSQL schema 行 key：连接 + 库 + schema，保证同名 schema 分属不同库时唯一。
fn schema_tree_key(connection_id: ConnectionId, database: &str, schema: &str) -> String {
    format!("{}:{database}:{schema}", connection_id.0)
}

fn database_kind_count(state: &AppState) -> usize {
    let mut kinds = Vec::new();
    for connection in &state.connections {
        if !kinds.contains(&connection.config.kind) {
            kinds.push(connection.config.kind);
        }
    }
    kinds.len()
}

fn connection_summary(config: &ConnectionConfig) -> String {
    match &config.endpoint {
        Endpoint::Tcp {
            host,
            port,
            database,
        } => format!(
            "{} · {}:{}{}",
            database_kind_name(config.kind),
            host,
            port,
            database
                .as_deref()
                .filter(|database| !database.is_empty())
                .map(|database| format!(" / {database}"))
                .unwrap_or_default()
        ),
        Endpoint::SqliteFile { path, .. } | Endpoint::DuckDbFile { path } => {
            format!("{} · {}", database_kind_name(config.kind), path.display())
        }
        Endpoint::Uri { uri } => format!("{} · {}", database_kind_name(config.kind), uri),
    }
}

fn database_kind_name(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::MySql => "MySQL",
        DatabaseKind::TiDb => "TiDB",
        DatabaseKind::MariaDb => "MariaDB",
        DatabaseKind::Sqlite => "SQLite",
        DatabaseKind::DuckDb => "DuckDB",
        DatabaseKind::MongoDb => "MongoDB",
        DatabaseKind::Redis => "Redis",
        DatabaseKind::Postgres => "PostgreSQL",
        DatabaseKind::Kingbase => "Kingbase",
        DatabaseKind::Dameng => "DM8",
        DatabaseKind::SqlServer => "SQL Server",
        DatabaseKind::Oracle => "Oracle",
        DatabaseKind::ClickHouse => "ClickHouse",
    }
}

#[cfg(target_os = "macos")]
fn set_dock_icon() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApp, NSImage};
    use objc2_foundation::NSData;

    const APP_ICON: &[u8] = include_bytes!("../../assets/app-icon.icns");

    // Dock 图标只能在主线程设置；其他线程（如启动前被调度的场景）跳过即可。
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(APP_ICON);
    let Some(image) = NSImage::initWithData(mtm.alloc(), &data) else {
        return;
    };

    unsafe {
        NSApp(mtm).setApplicationIconImage(Some(&image));
    }
}

#[cfg(not(target_os = "macos"))]
fn set_dock_icon() {}

/// 调试用：从 `FLUXDB_DEBUG_WINDOW=WxH` 解析启动窗口尺寸（仅 debug 构建）。
fn debug_window_size_override() -> Option<Size<Pixels>> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let raw = std::env::var("FLUXDB_DEBUG_WINDOW").ok()?;
    let (w, h) = raw.split_once('x')?;
    Some(size(px(w.trim().parse().ok()?), px(h.trim().parse().ok()?)))
}

fn startup_window_bounds(cx: &App) -> Bounds<Pixels> {
    // 调试用（仅 debug）：`FLUXDB_DEBUG_WINDOW=900x700` 覆写启动尺寸，用于窄窗口还原度核对。
    if let Some(size_override) = debug_window_size_override() {
        return Bounds::centered(None, size_override, cx);
    }
    let desired_size = size(px(2048.), px(1024.));
    let Some(display) = cx.primary_display() else {
        return Bounds::centered(None, desired_size, cx);
    };

    let display_bounds = display.bounds();
    let margin = px(32.);
    let max_width = if display_bounds.size.width > margin * 2.0 {
        display_bounds.size.width - margin * 2.0
    } else {
        display_bounds.size.width
    };
    let max_height = if display_bounds.size.height > margin * 2.0 {
        display_bounds.size.height - margin * 2.0
    } else {
        display_bounds.size.height
    };
    let window_size: Size<Pixels> = size(
        desired_size.width.min(max_width),
        desired_size.height.min(max_height),
    );

    Bounds::centered_at(display_bounds.center(), window_size)
}

fn theme_mode_from_app_theme(theme: AppTheme) -> ThemeMode {
    match theme {
        AppTheme::Dark => ThemeMode::Dark,
        AppTheme::System | AppTheme::Light => ThemeMode::Light,
    }
}

fn app_theme_from_mode(mode: ThemeMode) -> AppTheme {
    match mode {
        ThemeMode::Dark => AppTheme::Dark,
        ThemeMode::Light => AppTheme::Light,
    }
}

/// sidebar 虚拟化拉平：连接浏览器树的行种类。
use fluxdb_core::SidebarLayout;

#[cfg(test)]
mod database_visibility_tests {
    use super::*;

    fn database_summary(name: &str) -> ObjectSummary {
        ObjectSummary {
            path: ObjectPath {
                connection_id: ConnectionId(1),
                database: Some(name.to_string()),
                schema: None,
                name: name.to_string(),
                kind: ObjectKind::Database,
            },
            rows: None,
            size_bytes: None,
            modified_at: None,
            comment: None,
            stable: None,
        }
    }

    fn mysql_connection() -> ConnectionState {
        ConnectionState {
            config: ConnectionConfig {
                id: ConnectionId(1),
                name: "database-visibility-test".into(),
                kind: DatabaseKind::MySql,
                endpoint: Endpoint::Tcp {
                    host: "127.0.0.1".into(),
                    port: 3306,
                    database: Some("app".into()),
                },
                options: BTreeMap::new(),
                redis_profile: None,
                mysql_profile: None,
                postgres_profile: None,
                dameng_profile: None,
                mongo_profile: None,
                sqlserver_profile: None,
                oracle_profile: None,
            },
            connected: true,
            expanded: true,
            objects: ["analytics", "app", "mysql"]
                .into_iter()
                .map(database_summary)
                .collect(),
            server_version: None,
            redis_overview: Default::default(),
        }
    }

    fn visible_names(connection: &ConnectionState) -> Vec<String> {
        connection_databases(connection, false)
            .iter()
            .map(database_display_name)
            .collect()
    }

    #[test]
    fn mysql_default_database_is_shown_until_the_user_chooses_others() {
        let mut connection = mysql_connection();

        assert_eq!(visible_names(&connection), ["app"]);
        assert_eq!(
            initial_display_database_selection(&connection)
                .into_iter()
                .collect::<Vec<_>>(),
            ["app"]
        );
        assert_eq!(
            all_connection_database_names(&connection),
            ["analytics", "app", "mysql"]
        );

        let mut disconnected = mysql_connection();
        disconnected.objects.clear();
        assert_eq!(
            initial_display_database_selection(&disconnected)
                .into_iter()
                .collect::<Vec<_>>(),
            ["app"]
        );

        connection
            .config
            .options
            .insert(VISIBLE_DATABASES_OPTION.into(), "analytics".into());
        assert_eq!(visible_names(&connection), ["analytics"]);

        connection
            .config
            .options
            .insert(VISIBLE_DATABASES_OPTION.into(), String::new());
        assert_eq!(visible_names(&connection), ["analytics", "app"]);
    }
}
