fn create_table_options(
    tab_id: TabId,
    create: &CreateTableState,
    this: &mut NavicatMain,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    if create.database_kind == DatabaseKind::ClickHouse {
        return create_table_clickhouse_options(tab_id, create, this, window, colors, cx);
    }
    if !matches!(create.database_kind, DatabaseKind::MySql | DatabaseKind::TiDb | DatabaseKind::MariaDb) {
        return create_table_empty_state(tr("app.create_table.table_options.unsupported"), colors);
    }

    let engine_select = this.create_table_select(
        CreateTableSelectKey::TableEngine(tab_id),
        create_table_inherit_select_options(create_table_engine_options()),
        &create.engine,
        window,
        cx,
    );
    let charset_select = this.create_table_select(
        CreateTableSelectKey::TableCharset(tab_id),
        create_table_inherit_select_options(create_database_charset_options()),
        &create.charset,
        window,
        cx,
    );
    let collation_charset = if create.charset.trim().is_empty() {
        "utf8mb4"
    } else {
        create.charset.trim()
    };
    let collation_select = this.create_table_select(
        CreateTableSelectKey::TableCollation(tab_id),
        create_table_inherit_select_options(create_database_collation_options(collation_charset)),
        &create.collation,
        window,
        cx,
    );
    let row_format_select = this.create_table_select(
        CreateTableSelectKey::TableRowFormat(tab_id),
        create_table_inherit_select_options(create_table_row_format_options()),
        &create.row_format,
        window,
        cx,
    );

    div()
        .flex_1()
        .min_h(px(0.))
        .overflow_hidden()
        .px_4()
        .py_4()
        .child(
            div().size_full().overflow_y_scrollbar().child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(create_table_table_option_select(
                        tr("app.create_table.table_options.engine"),
                        engine_select,
                        300.,
                        tr("app.create_table.table_options.engine"),
                        window,
                        colors,
                        cx,
                    ).debug_selector(|| "create-table-engine".into()))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.tablespace"),
                        this.create_table_input(
                            CreateTableInputKey::TableTablespace(tab_id),
                            tr("app.create_table.table_options.tablespace"),
                            &create.tablespace,
                            window,
                            cx,
                        ),
                        300.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_select(
                        tr("app.create_table.column.charset"),
                        charset_select,
                        300.,
                        tr("app.create_table.column.charset"),
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_select(
                        tr("app.create_table.column.collation"),
                        collation_select,
                        300.,
                        tr("app.create_table.column.collation"),
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_select(
                        tr("app.create_table.table_options.row_format"),
                        row_format_select,
                        276.,
                        tr("app.create_table.table_options.row_format"),
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.avg_row_length"),
                        this.create_table_input(
                            CreateTableInputKey::TableAvgRowLength(tab_id),
                            "0",
                            &create.avg_row_length,
                            window,
                            cx,
                        ),
                        132.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.max_rows"),
                        this.create_table_input(
                            CreateTableInputKey::TableMaxRows(tab_id),
                            "0",
                            &create.max_rows,
                            window,
                            cx,
                        ),
                        132.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.min_rows"),
                        this.create_table_input(
                            CreateTableInputKey::TableMinRows(tab_id),
                            "0",
                            &create.min_rows,
                            window,
                            cx,
                        ),
                        132.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.key_block_size"),
                        this.create_table_input(
                            CreateTableInputKey::TableKeyBlockSize(tab_id),
                            "0",
                            &create.key_block_size,
                            window,
                            cx,
                        ),
                        132.,
                        window,
                        colors,
                        cx,
                    )),
            ),
        )
}

fn create_table_clickhouse_options(
    tab_id: TabId,
    create: &CreateTableState,
    this: &mut NavicatMain,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let input = |this: &mut NavicatMain,
                 key: CreateTableInputKey,
                 placeholder: SharedString,
                 value: &str,
                 window: &mut Window,
                 cx: &mut Context<NavicatMain>| {
        this.create_table_input(key, placeholder, value, window, cx)
    };
    div()
        .flex_1()
        .min_h(px(0.))
        .overflow_hidden()
        .px_4()
        .py_4()
        .child(
            div().size_full().overflow_y_scrollbar().child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.engine"),
                        input(
                            this,
                            CreateTableInputKey::TableEngineInput(tab_id),
                            "MergeTree".into(),
                            &create.engine,
                            window,
                            cx,
                        ),
                        300.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.order_by"),
                        input(
                            this,
                            CreateTableInputKey::TableOrderBy(tab_id),
                            tr("app.create_table.table_options.order_by_example"),
                            &create.order_by,
                            window,
                            cx,
                        ),
                        420.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.partition_by"),
                        input(
                            this,
                            CreateTableInputKey::TablePartitionBy(tab_id),
                            "toYYYYMM(created_at)".into(),
                            &create.partition_expression,
                            window,
                            cx,
                        ),
                        420.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.ttl"),
                        input(
                            this,
                            CreateTableInputKey::TableTtl(tab_id),
                            "created_at + INTERVAL 30 DAY".into(),
                            &create.ttl,
                            window,
                            cx,
                        ),
                        420.,
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.table_options.settings"),
                        input(
                            this,
                            CreateTableInputKey::TableSettings(tab_id),
                            "index_granularity = 8192".into(),
                            &create.settings,
                            window,
                            cx,
                        ),
                        420.,
                        window,
                        colors,
                        cx,
                    )),
            ),
        )
}

fn create_table_partitions(
    tab_id: TabId,
    create: &CreateTableState,
    this: &mut NavicatMain,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    if create.database_kind == DatabaseKind::Dameng {
        return create_table_empty_state(tr("app.create_table.partition.dameng_read_only"), colors)
            .debug_selector(|| "create-table-dameng-partitions-read-only".to_string());
    }
    if !matches!(create.database_kind, DatabaseKind::MySql | DatabaseKind::TiDb | DatabaseKind::MariaDb) {
        create_table_empty_state(tr("app.create_table.partition.unsupported"), colors)
    } else {
        let method_select = this.create_table_select(
            CreateTableSelectKey::TablePartitionMethod(tab_id),
            create_table_partition_method_options(),
            &create.partition_method,
            window,
            cx,
        );
        let expression_input = this.create_table_input(
            CreateTableInputKey::TablePartitionExpression(tab_id),
            tr("app.create_table.partition.expression_example"),
            &create.partition_expression,
            window,
            cx,
        );
        let sql_input = this.create_table_input(
            CreateTableInputKey::TablePartitionSql(tab_id),
            "PARTITION BY RANGE (created_at)",
            &create.partition_sql,
            window,
            cx,
        );
        let view = cx.entity().downgrade();

        div()
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_3()
                    .border_b_1()
                    .border_color(colors.border_soft)
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.dispatch(
                                        AppCommand::ToggleCreateTablePartitionEnabled(tab_id),
                                        cx,
                                    );
                                });
                                cx.stop_propagation();
                            })
                            .child(
                                Checkbox::new(("create-table-partition-enabled", tab_id.0))
                                    .checked(create.partition_enabled),
                            )
                            .child(
                                div()
                                    .text_size(ui_text_size(13.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(colors.text)
                                    .child(tr("app.create_table.partition.enable")),
                            ),
                    )
                    .child(create_table_table_option_select(
                        tr("app.create_table.partition.method"),
                        method_select,
                        170.,
                        tr("app.create_table.partition.method_placeholder"),
                        window,
                        colors,
                        cx,
                    ))
                    .child(create_table_table_option_input(
                        tr("app.create_table.partition.expression"),
                        expression_input,
                        420.,
                        window,
                        colors,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(34.))
                            .flex_none()
                            .px_3()
                            .border_b_1()
                            .border_color(colors.border_soft)
                            .flex()
                            .items_center()
                            .text_size(ui_text_size(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(tr("app.create_table.definition")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .p_3()
                            .child(
                                Input::new(&sql_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .focus_bordered(false)
                                    .text_size(ui_text_size(12.))
                                    .font_family(EDITOR_FONT)
                                    .size_full(),
                            ),
                    ),
            )
    }
}

fn create_table_partition_method_options() -> Vec<String> {
    ["RANGE", "LIST", "HASH", "KEY"]
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn create_table_table_option_input(
    label: impl Into<SharedString>,
    input: Entity<InputState>,
    width: f32,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(create_table_table_option_label(label, colors))
        .child(create_table_input_box(input, width, window, colors, cx))
}

fn create_table_table_option_select(
    label: impl Into<SharedString>,
    select: Entity<SelectState<SearchableVec<CreateTableSelectOption>>>,
    width: f32,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(create_table_table_option_label(label, colors))
        .child(create_table_option_select_box(
            select,
            width,
            placeholder,
            window,
            colors,
            cx,
        ))
}

fn create_table_table_option_label(label: impl Into<SharedString>, colors: UiColors) -> Div {
    let label: SharedString = label.into();
    div()
        .debug_selector({
            let label = label.clone();
            move || format!("create-table-heading:{label}")
        })
        .w(px(84.))
        .text_size(ui_text_size(13.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(colors.text)
        .child(label)
}

fn create_table_engine_options() -> Vec<String> {
    [
        "InnoDB",
        "MyISAM",
        "MEMORY",
        "CSV",
        "ARCHIVE",
        "BLACKHOLE",
        "FEDERATED",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn create_table_row_format_options() -> Vec<String> {
    [
        "DEFAULT",
        "DYNAMIC",
        "FIXED",
        "COMPRESSED",
        "REDUNDANT",
        "COMPACT",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}
