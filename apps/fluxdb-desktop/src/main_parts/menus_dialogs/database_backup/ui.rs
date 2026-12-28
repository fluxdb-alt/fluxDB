// 备份配置弹框渲染（Navicat 风格四页签：常规 / 对象选择 / 高级 / 消息日志）。
// 纯 UI + 页签/选项的 setter；执行逻辑在 database_backup.rs。

impl NavicatMain {
    fn set_backup_tab(&mut self, tab: BackupTab, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.tab = tab;
            cx.notify();
        }
    }

    fn set_backup_include_views(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.include_views = value;
            cx.notify();
        }
    }

    /// 对象选择：切换「整库备份（全部对象）」与「按对象清单备份」。
    fn set_backup_scope_all(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.scope_all = value;
            cx.notify();
        }
    }

    fn set_backup_lock_tables(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.lock_tables = value;
            if value {
                form.single_transaction = false;
            }
            cx.notify();
        }
    }

    fn set_backup_single_transaction(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.single_transaction = value;
            if value {
                form.lock_tables = false;
            }
            cx.notify();
        }
    }

    fn set_backup_include_routines(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.include_routines = value;
            cx.notify();
        }
    }

    fn set_backup_include_schema(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.include_schema = value;
            cx.notify();
        }
    }

    fn set_backup_include_data(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.include_data = value;
            cx.notify();
        }
    }

    fn set_backup_pg_include_owner(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.pg_include_owner = value;
            cx.notify();
        }
    }

    fn set_backup_pg_include_acl(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            form.pg_include_acl = value;
            cx.notify();
        }
    }

    /// 对象选择：勾选/取消勾选一张表（空集合表示不选择任何表）。
    fn toggle_backup_table(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Some(form) = &mut self.pending_backup_modal {
            if !form.selected_tables.insert(name.to_string()) {
                form.selected_tables.remove(name);
            }
            cx.notify();
        }
    }

    /// 对象选择：全选/清空「当前筛选结果」里的表（不触碰未显示的对象，视图由 include_views 独立控制）。
    fn set_backup_filtered_tables(&mut self, selected: bool, cx: &mut Context<Self>) {
        let Some(form) = &mut self.pending_backup_modal else {
            return;
        };
        let query = normalized_sidebar_search(&form.object_search);
        for name in form
            .all_table_names
            .iter()
            .filter(|name| search_matches_text(name, &query))
        {
            if selected {
                form.selected_tables.insert(name.clone());
            } else {
                form.selected_tables.remove(name);
            }
        }
        cx.notify();
    }
}

fn database_backup_modal(
    form: BackupForm,
    file_name_input: Entity<InputState>,
    target_dir_input: Entity<InputState>,
    note_input: Entity<InputState>,
    object_search_input: Entity<InputState>,
    objects_scroll: &VirtualListScrollHandle,
    tasks: &[BackupTaskState],
    pg_client_missing: bool,
    mysql_client_missing: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    // 「开始备份」可用条件：SQLite 整库快照、整库备份、或已选任一对象（表或包含视图）。
    let can_start = form.database_kind == DatabaseKind::Sqlite
        || form.scope_all
        || !form.selected_tables.is_empty()
        || form.include_views;
    let panel = database_backup_modal_panel(colors, cx)
        .child(database_backup_modal_header(colors, cx))
        .child(database_backup_tabs(form.tab, colors, cx))
        .child(database_backup_modal_body(
            &form,
            file_name_input,
            target_dir_input,
            note_input,
            object_search_input,
            objects_scroll,
            pg_client_missing,
            mysql_client_missing,
            colors,
            cx,
        ))
        .child(database_backup_modal_footer(
            can_start, None, tasks, colors, cx,
        ));
    database_backup_modal_shell(panel, colors, cx)
}

/// 任务日志弹框：任务已提交后（form 已关闭）展示执行进度、跳过项与取消/清除操作。
fn database_backup_log_modal(
    task: BackupTaskState,
    all_tasks: &[BackupTaskState],
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    let panel = database_backup_modal_panel(colors, cx)
        .child(database_backup_modal_header(colors, cx))
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .p_5()
                .flex()
                .flex_col()
                .gap_3()
                .child(database_backup_task_card(&task, colors, cx)),
        )
        .child(database_backup_modal_footer(
            false,
            Some(task.id),
            all_tasks,
            colors,
            cx,
        ));
    database_backup_modal_shell(panel, colors, cx)
}

fn database_backup_modal_shell(panel: Div, colors: UiColors, cx: &mut Context<NavicatMain>) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .bg(if colors.is_dark {
            opaque_grey(0.02, 0.58)
        } else {
            opaque_grey(0.75, 0.28)
        })
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.cancel_backup_modal(cx);
                cx.stop_propagation();
            }),
        )
        .child(panel)
}

fn database_backup_modal_panel(colors: UiColors, cx: &mut Context<NavicatMain>) -> Div {
    div()
        .w(px(600.))
        .max_w(px(600.))
        .h(px(480.))
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(menu_surface_bg(colors))
        .shadow(vec![box_shadow(
            px(0.),
            px(18.),
            px(42.),
            px(0.),
            hsla(0., 0., 0., if colors.is_dark { 0.42 } else { 0.18 }),
        )])
        .flex()
        .flex_col()
        .overflow_hidden()
        .text_size(ui_text_size(13.))
        .text_color(colors.text)
        .key_context("DatabaseBackupModal")
        .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
            this.cancel_backup_modal(cx);
            cx.stop_propagation();
        }))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn database_backup_modal_header(
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    div()
        .h(px(56.))
        .flex_none()
        .px_5()
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(app_icon(AppIcon::Save, 18., colors.text))
                .child(
                    div()
                        .text_size(ui_text_size(18.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(tr("app.database_backup.title")),
                ),
        )
        .child(
            div()
                .size(px(30.))
                .rounded(colors.radius)
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .hover(move |style| style.bg(colors.hover))
                .child(app_icon(AppIcon::Close, 16., colors.muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.cancel_backup_modal(cx);
                        cx.stop_propagation();
                    }),
                ),
        )
}

/// 四页签（Navicat 风格），用 gpui-component TabBar 渲染。
fn database_backup_tabs(
    active: BackupTab,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    let _ = colors;
    let selected_index = BackupTab::ALL
        .iter()
        .position(|tab| *tab == active)
        .unwrap_or(0);
    let view = cx.entity();
    BackupTab::ALL
        .iter()
        .map(|tab| Tab::from(tab.label()))
        .fold(
            TabBar::new("backup-tabs")
                .segmented()
                .small()
                .selected_index(selected_index)
                .on_click(move |index, _, cx| {
                    if let Some(tab) = BackupTab::ALL.get(*index) {
                        let _ = view.update(cx, |this, cx| {
                            this.set_backup_tab(*tab, cx);
                        });
                    }
                }),
            |bar, tab| bar.child(tab),
        )
        .into_element()
}

fn database_backup_modal_body(
    form: &BackupForm,
    file_name_input: Entity<InputState>,
    target_dir_input: Entity<InputState>,
    note_input: Entity<InputState>,
    object_search_input: Entity<InputState>,
    objects_scroll: &VirtualListScrollHandle,
    pg_client_missing: bool,
    mysql_client_missing: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_h(px(0.))
        // 常规页增加备份目录输入后，内容可能超过固定高度的弹框；
        // 只滚动中间内容区，避免内容覆盖固定在底部的操作栏。
        .overflow_y_scrollbar()
        .p_5()
        .flex()
        .flex_col()
        .gap_3()
        // 缺少原生客户端时先提示并提供设置入口，避免点了备份才看到启动错误。
        .when(pg_client_missing, |this| {
            this.child(database_backup_client_banner(
                NativeClientKind::Postgres,
                colors,
                cx,
            ))
        })
        .when(mysql_client_missing, |this| {
            this.child(database_backup_client_banner(
                NativeClientKind::MySql,
                colors,
                cx,
            ))
        })
        .child(match form.tab {
            BackupTab::General => database_backup_general_body(
                form,
                target_dir_input,
                file_name_input,
                note_input,
                colors,
                cx,
            ),
            BackupTab::Objects => {
                database_backup_objects_body(form, object_search_input, objects_scroll, colors, cx)
            }
            BackupTab::Advanced => database_backup_advanced_body(form, colors, cx),
            BackupTab::Log => database_backup_log_placeholder(colors),
        })
}

fn database_backup_general_body(
    form: &BackupForm,
    target_dir_input: Entity<InputState>,
    file_name_input: Entity<InputState>,
    note_input: Entity<InputState>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let _ = cx; // 本页无交互监听，保留签名用于空占位。
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .gap_3()
        .child(database_backup_target_input(
            form.database.clone().unwrap_or_default(),
            colors,
        ))
        .child(database_backup_dir_row(target_dir_input, colors, cx))
        .child(database_backup_mode_info(colors))
        .child(database_backup_file_name_row(file_name_input, colors))
        .child(div().text_size(ui_text_size(12.)).text_color(colors.muted).child(format!(
            "{}{}",
            tr("app.database_backup.output_file")
                .replace("%{name}", &resolve_backup_file_name(form)),
            if form.database_kind == DatabaseKind::Sqlite {
                tr("app.database_backup.sqlite_snapshot_note")
            } else if form.database_kind == DatabaseKind::Oracle {
                // Oracle 没有可用的本机原生备份：产出是逻辑导出，不能让人误以为可完整恢复。
                tr("app.database_backup.oracle_logical_note")
            } else {
                "".into()
            }
        )))
        .child(database_backup_note_row(note_input, colors))
        .child(div().flex_1())
}

/// 备份目录输入行：默认填充设置 backup_dir，可在此更换本次备份的输出目录。
fn database_backup_dir_row(
    input: Entity<InputState>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(120.)).flex_none().child(sql_file_section_label(
            tr("app.database_backup.directory"),
            colors,
        )))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "backup-target-dir".into())
                        .flex_1()
                        .min_w(px(0.))
                        .h(px(34.))
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.input_bg)
                        .overflow_hidden()
                        .child(
                            Input::new(&input)
                                .appearance(false)
                                .focus_bordered(false)
                                .w_full()
                                .h_full()
                                .text_size(ui_text_size(13.)),
                        ),
                )
                .child(
                    Button::new("backup-select-target-dir")
                        .label(tr("app.common.choose"))
                        .small()
                        .rounded(colors.radius)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.choose_backup_target_dir(window, cx);
                        })),
                ),
        )
}

/// 常规页「备注」输入行：随备份成功写入 {文件}.sql.meta.json，可在备份 tab 内继续编辑。
fn database_backup_note_row(input: Entity<InputState>, colors: UiColors) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(120.)).flex_none().child(sql_file_section_label(
            tr("app.database_backup.note"),
            colors,
        )))
        .child(
            div()
                .debug_selector(|| "backup-note".into())
                .flex_1()
                .min_w(px(0.))
                .h(px(34.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .overflow_hidden()
                .child(
                    Input::new(&input)
                        .appearance(false)
                        .focus_bordered(false)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        )
}

fn database_backup_target_input(database: String, colors: UiColors) -> Div {
    div()
        .text_size(ui_text_size(13.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(colors.muted)
        .child(
            tr("app.database_backup.database")
                .replace("%{database}", &database),
        )
}

/// 备份方式只读说明：统一自动选择（按库类型与工具自动判断原生或逻辑），不提供手动三选一。
/// 缺少数据库客户端工具时的横幅：说明影响 + 直接跳到设置里下载或指定目录。
fn database_backup_client_banner(
    kind: NativeClientKind,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let accent = ComponentTheme::global(cx).warning;
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(
            div().flex_1().min_w(px(0.)).child(
                Alert::new(
                    match kind {
                        NativeClientKind::Postgres => "backup-pg-client-missing",
                        NativeClientKind::MySql => "backup-mysql-client-missing",
                    },
                    match kind {
                        NativeClientKind::Postgres => tr("app.database_backup.pg_client_missing"),
                        NativeClientKind::MySql => tr("app.database_backup.mysql_client_missing"),
                    },
                )
                .with_variant(AlertVariant::Warning)
                .bg(alert_tint(accent, colors)),
            ),
        )
        .child(
            Button::new(match kind {
                NativeClientKind::Postgres => "backup-pg-client-settings",
                NativeClientKind::MySql => "backup-mysql-client-settings",
            })
                .label(tr("app.database_backup.go_settings"))
                .small()
                .rounded(colors.radius)
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.cancel_backup_modal(cx);
                    this.settings_panel_section = SettingsPanelSection::Data;
                    this.dispatch(AppCommand::OpenSettings, cx);
                    this.detect_native_client_tools(kind, cx);
                })),
        )
}

fn database_backup_mode_info(colors: UiColors) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(120.)).flex_none().child(sql_file_section_label(
            tr("app.database_backup.mode"),
            colors,
        )))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(ui_text_size(13.))
                .text_color(colors.text)
                .child(tr("app.database_backup.auto_select")),
        )
}

fn database_backup_file_name_row(input: Entity<InputState>, colors: UiColors) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(120.)).flex_none().child(sql_file_section_label(
            tr("app.database_backup.filename_template"),
            colors,
        )))
        .child(
            div()
                .debug_selector(|| "backup-file-name".into())
                .flex_1()
                .min_w(px(0.))
                .h(px(34.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .overflow_hidden()
                .child(
                    Input::new(&input)
                        .appearance(false)
                        .focus_bordered(false)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        )
}

include!("objects.rs");

fn database_backup_advanced_body(
    form: &BackupForm,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .gap_2()
        .child(sql_file_section_label(tr("app.database_backup.advanced"), colors))
        .child(database_backup_checkbox_row(
            "backup-lock-tables",
            tr("app.database_backup.lock_tables"),
            form.lock_tables,
            BackupCheckboxField::LockTables,
            colors,
            cx,
        ))
        .child(database_backup_checkbox_row(
            "backup-single-transaction",
            tr("app.database_backup.single_transaction"),
            form.single_transaction,
            BackupCheckboxField::SingleTransaction,
            colors,
            cx,
        ))
        .child(database_backup_checkbox_row(
            "backup-include-routines",
            tr("app.database_backup.include_routines"),
            form.include_routines,
            BackupCheckboxField::IncludeRoutines,
            colors,
            cx,
        ))
        .child(database_backup_checkbox_row(
            "backup-include-schema",
            tr("app.database_backup.include_schema"),
            form.include_schema,
            BackupCheckboxField::IncludeSchema,
            colors,
            cx,
        ))
        .child(database_backup_checkbox_row(
            "backup-include-data",
            tr("app.database_backup.include_data"),
            form.include_data,
            BackupCheckboxField::IncludeData,
            colors,
            cx,
        ))
        .child(database_backup_checkbox_row(
            "backup-pg-owner",
            tr("app.database_backup.include_owner"),
            form.pg_include_owner,
            BackupCheckboxField::PgIncludeOwner,
            colors,
            cx,
        ))
        .child(database_backup_checkbox_row(
            "backup-pg-acl",
            tr("app.database_backup.include_acl"),
            form.pg_include_acl,
            BackupCheckboxField::PgIncludeAcl,
            colors,
            cx,
        ))
        .child(div().flex_1())
        .child(
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(tr("app.backup.native_option_hint")),
        )
}

#[derive(Clone, Copy)]
enum BackupCheckboxField {
    LockTables,
    SingleTransaction,
    IncludeRoutines,
    IncludeSchema,
    IncludeData,
    /// 仅 PG 原生 pg_dump：导出属主（OWNER）。
    PgIncludeOwner,
    /// 仅 PG 原生 pg_dump：导出 ACL 权限。
    PgIncludeAcl,
}

fn database_backup_checkbox_row(
    id: &'static str,
    label: impl Into<SharedString>,
    checked: bool,
    field: BackupCheckboxField,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let label = label.into().to_string();
    let view = cx.entity();
    div()
        .h(px(30.))
        .rounded(colors.radius)
        .flex()
        .items_center()
        .gap_2()
        .child(
            Checkbox::new(id)
                .checked(checked)
                .on_click(move |new_checked, _, cx| {
                    let value = *new_checked;
                    let field = field;
                    let _ = view.update(cx, |this, cx| match field {
                        BackupCheckboxField::LockTables => this.set_backup_lock_tables(value, cx),
                        BackupCheckboxField::SingleTransaction => {
                            this.set_backup_single_transaction(value, cx)
                        }
                        BackupCheckboxField::IncludeRoutines => {
                            this.set_backup_include_routines(value, cx)
                        }
                        BackupCheckboxField::IncludeSchema => {
                            this.set_backup_include_schema(value, cx)
                        }
                        BackupCheckboxField::IncludeData => this.set_backup_include_data(value, cx),
                        BackupCheckboxField::PgIncludeOwner => {
                            this.set_backup_pg_include_owner(value, cx)
                        }
                        BackupCheckboxField::PgIncludeAcl => {
                            this.set_backup_pg_include_acl(value, cx)
                        }
                    });
                }),
        )
        .child(
            div()
                .text_size(ui_text_size(13.))
                .text_color(colors.text)
                .child(label),
        )
}

fn database_backup_log_placeholder(colors: UiColors) -> Div {
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_size(ui_text_size(13.))
                .text_color(colors.muted)
                .child(tr("app.database_backup.log_empty")),
        )
}

fn elapsed_seconds(started_at: Instant, finished_at: Option<Instant>) -> u64 {
    finished_at
        .unwrap_or_else(Instant::now)
        .saturating_duration_since(started_at)
        .as_secs()
}

fn database_backup_task_card(
    task: &BackupTaskState,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let filename = task
        .output_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let status = if task.canceled {
        tr("app.backup.status.canceled").to_string()
    } else if let Some(error) = &task.error {
        tr("app.database_backup.task.failed").replace("%{error}", &error.to_string())
    } else if task.running() {
        tr("app.database_backup.task.running").replace("%{stage}", &task.stage)
    } else if task.skipped.is_empty() {
        tr("app.database_backup.status.completed").to_string()
    } else {
        tr("app.database_backup.task.completed_skipped")
            .replace("%{count}", &task.skipped.len().to_string())
    };
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .flex_none()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .when(!filename.is_empty(), |this| {
                    this.child(
                        div()
                            .w_full()
                            .min_w(px(0.))
                            // 文件名是卡片的首行，必须保留完整的行盒高度。
                            // 在 flex 列中如果允许收缩，GPUI 会把文本元素压到小于字体实际高度，
                            // overflow_hidden 随后会裁掉文字的下半部分（完成状态时最明显）。
                            .h(px(22.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(ui_text_size(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(filename),
                    )
                })
                // 状态独占受约束的一行；超长错误在区域内滚动，保留日志区的可用高度。
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .flex_none()
                        .max_h(px(120.))
                        .overflow_y_scrollbar()
                        .child(
                            div()
                                .w_full()
                                .text_size(ui_text_size(12.))
                                .whitespace_normal()
                                .text_color(if task.error.is_some() {
                                    rgb(0xd64545)
                                } else {
                                    colors.muted
                                })
                                .child(status),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(format!(
                            "{} · {}",
                            task.database.clone().unwrap_or_default(),
                            task.mode.label()
                        ))
                        .child("·")
                        .child(tr("app.database_backup.elapsed").replace(
                            "%{seconds}",
                            &elapsed_seconds(task.started_at, task.finished_at).to_string(),
                        )),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .overflow_y_scrollbar()
                .child(database_backup_log_list(task, colors, cx)),
        )
}

/// 备份日志列表：长文本（如 mysqldump 报错）自动换行；每行可复制，顶部可复制全部。
/// gpui-component 无 selectable 文本控件，复制走剪贴板按钮（与仓库其他模块一致）。
fn database_backup_log_list(
    task: &BackupTaskState,
    colors: UiColors,
    _cx: &mut Context<NavicatMain>,
) -> Div {
    // 单行复制格式与展示一致：`[阶段] 消息`；全部复制按行拼接。
    let format_entry = |stage: &str, message: &str| format!("[{stage}] {message}");
    let all_text = task
        .logs
        .iter()
        .map(|entry| format_entry(&entry.stage, &entry.message))
        .chain(
            task.skipped
                .iter()
                .map(|skipped| format_entry(&tr("app.database_backup.skipped"), skipped)),
        )
        .collect::<Vec<_>>()
        .join("\n");
    let mut list = div().flex().flex_col().gap_1().p_3();
    if task.logs.is_empty() && task.skipped.is_empty() {
        list = list.child(
            div()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.database_backup.running_log")),
        );
    } else {
        // 顶部工具行：复制全部日志（含失败原因与跳过项）。
        list = list.child(div().flex().justify_end().pb_1().child(backup_text_button(
            "backup-log-copy-all",
            tr("app.database_backup.copy_all"),
            colors,
            {
                let all_text = all_text.clone();
                move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(all_text.clone()));
                }
            },
        )));
        let hidden_count = task.logs.len().saturating_sub(BACKUP_VISIBLE_LOG_LIMIT);
        if hidden_count > 0 {
            list = list.child(
                div()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(
                        tr("app.database_backup.log_hidden")
                            .replace("%{count}", &hidden_count.to_string()),
                    ),
            );
        }
        // 日志行：阶段列固定宽度、消息列弹性并允许换行、行尾复制按钮。
        for entry in task.logs.iter().skip(hidden_count) {
            let copy_text = format_entry(&entry.stage, &entry.message);
            list = list.child(backup_log_row(
                entry.stage.clone(),
                entry.message.clone(),
                entry.success,
                copy_text,
                colors,
            ));
        }
        for skipped in &task.skipped {
            let copy_text = format_entry(&tr("app.database_backup.skipped"), skipped);
            list = list.child(backup_log_row(
                tr("app.database_backup.skipped").to_string(),
                skipped.clone(),
                false,
                copy_text,
                colors,
            ));
        }
    }
    list
}

/// 单条日志行：`[阶段] 消息`，消息超长自动换行，行尾提供复制到剪贴板。
fn backup_log_row(
    stage: String,
    message: String,
    success: bool,
    copy_text: String,
    colors: UiColors,
) -> Div {
    div()
        .flex()
        .items_start()
        .gap_2()
        .text_size(ui_text_size(12.))
        .text_color(if success { colors.text } else { rgb(0xd64545) })
        .child(div().flex_none().child(format!("[{stage}]")))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .whitespace_normal()
                .child(message),
        )
        .child(
            div()
                .flex_none()
                .child(backup_text_button("backup-log-copy", tr("app.database_backup.copy"), colors, move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                })),
        )
}

fn database_backup_modal_footer(
    can_start: bool,
    log_task: Option<u64>,
    tasks: &[BackupTaskState],
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let mut footer = div()
        .h(px(54.))
        .flex_none()
        .px_5()
        .border_t_1()
        .border_color(colors.border)
        .flex()
        .items_center()
        .justify_end()
        .gap_2()
        .child(
            agent_surface::surface_button(
                "backup-close",
                tr("app.common.close"),
                |this, _, cx| {
                    this.cancel_backup_modal(cx);
                    cx.stop_propagation();
                },
                cx,
            )
            .debug_selector(|| "backup-close".into())
            .small()
            .w(px(78.)),
        );
    if let Some(task_id) = log_task {
        let task = tasks.iter().find(|task| task.id == task_id);
        let finished = task.map(|task| !task.running()).unwrap_or(true);
        let cancel_requested = task.map(|task| task.cancel_requested).unwrap_or(false);
        if !finished {
            footer = footer.child(
                Button::new("backup-cancel-task")
                    .label(if cancel_requested {
                        tr("app.database_backup.stopping")
                    } else {
                        tr("app.database_backup.cancel_task")
                    })
                    .small()
                    .w(px(92.))
                    .disabled(cancel_requested)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cancel_backup_task(task_id, cx);
                        cx.stop_propagation();
                    })),
            );
        } else {
            // 任务已完成：保留在菜单里的同时，提供「再次备份」直接回到新建表单（开始备份按钮）。
            if let Some(task) = task {
                let reconn = task.connection_id;
                let redb = task.database.clone();
                footer = footer.child(
                    Button::new("backup-again")
                        .label(tr("app.database_backup.again"))
                        .small()
                        .w(px(92.))
                        .primary()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_backup_modal(Some(reconn), redb.clone(), window, cx);
                            cx.stop_propagation();
                        })),
                );
            }
            footer = footer.child(
                Button::new("backup-clear-task")
                    .label(tr("app.database_backup.clear_task"))
                    .small()
                    .w(px(92.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.clear_backup_task(task_id, cx);
                        cx.stop_propagation();
                    })),
            );
        }
    } else {
        let running = tasks.iter().any(|task| task.running());
        footer = footer.child(
            Button::new("backup-start")
                .debug_selector(|| "backup-start".into())
                .label(tr("app.database_backup.start"))
                .primary()
                .small()
                .w(px(96.))
                .disabled(!can_start || running)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.confirm_backup(cx);
                    cx.stop_propagation();
                })),
        );
    }
    footer
}
