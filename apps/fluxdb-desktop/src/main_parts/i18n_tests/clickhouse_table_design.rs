/// ClickHouse 真实库 UI 端到端：表单连接 → 新建表 → 设计表改列 → 保存 → 重新打开确认。
///
/// 由 `FLUXDB_CLICKHOUSE_E2E=host:port:user:password:database` 提供参数，缺失时跳过。
#[gpui::test]
fn clickhouse_create_and_design_round_trip_through_ui(cx: &mut TestAppContext) {
    use fluxdb_app::{
        AppCommand, AppEvent, CreateTableColumnField, CreateTableColumnFlag, CreateTableField,
        ForeignKeyCheckMode, QueryPaneId,
    };
    use fluxdb_core::{CellValue, DatabaseKind, ObjectKind, ObjectPath, SqlDialect as _};

    let Some(settings) = clickhouse_e2e_settings() else {
        return;
    };
    let _guard = locale_guard();
    let (cx, view, _temp) = redis_e2e_view(cx);

    // 连接表单走真实生产视图与真实保存链路。
    redis_e2e_click(cx, "home-new-connection");
    redis_e2e_click(cx, "new-connection-kind-clickhouse");
    let save_band = cx
        .debug_bounds("new-connection-save")
        .map(|bounds| bounds.origin.y.as_f32() - 8.)
        .unwrap_or(1120.);
    let scroll_into_view = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
        for _ in 0..40 {
            if let Some(bounds) = cx.debug_bounds(selector) {
                let top = bounds.origin.y.as_f32();
                let bottom = top + bounds.size.height.as_f32();
                if bottom <= save_band {
                    return;
                }
            }
            redis_e2e_scroll(cx, -4.);
        }
        panic!("无法滚动到可视区: {selector}");
    };
    redis_e2e_fill(cx, "connection-name", "ClickHouse E2E");
    redis_e2e_fill(cx, "connection-host", &settings.host);
    redis_e2e_fill(cx, "connection-port", &settings.port.to_string());
    scroll_into_view(cx, "connection-username");
    redis_e2e_fill(cx, "connection-username", &settings.user);
    scroll_into_view(cx, "connection-password");
    redis_e2e_fill(cx, "connection-password", &settings.password);
    scroll_into_view(cx, "connection-database");
    redis_e2e_fill(cx, "connection-database", &settings.database);
    redis_e2e_click(cx, "new-connection-save");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        cx.run_until_parked();
        redis_e2e_redraw(cx);
        let (saved, failure) = cx.update(|_, cx| {
            let this = view.read(cx);
            (
                this.controller.state().connections.len(),
                match this.new_connection_form.test_status.as_ref() {
                    Some(crate::ConnectionTestStatus::Error(text)) => Some(text.clone()),
                    _ => None,
                },
            )
        });
        if saved == 1 {
            break;
        }
        if let Some(text) = failure {
            panic!("ClickHouse 连接失败: {text}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待 ClickHouse 连接超时"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let connection_id = cx.update(|_, cx| {
        let this = view.read(cx);
        let connection = &this.controller.state().connections[0];
        assert_eq!(connection.config.kind, DatabaseKind::ClickHouse);
        connection.config.id
    });

    let dispatch = |cx: &mut gpui::VisualTestContext, command: AppCommand| {
        cx.update(|_, cx| view.update(cx, |this, cx| this.dispatch(command, cx)))
    };

    let database = settings.database.clone();
    let table = format!(
        "ui_e2e_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs()
    );
    let object = ObjectPath {
        connection_id,
        database: Some(database.clone()),
        schema: None,
        name: table.clone(),
        kind: ObjectKind::Table,
    };
    let create_tab = match dispatch(
        cx,
        AppCommand::OpenCreateTable {
            connection_id,
            database: Some(database.clone()),
            schema: None,
        },
    ) {
        AppEvent::TabOpened(tab_id) => tab_id,
        _ => panic!("新建表页签没有打开"),
    };
    dispatch(
        cx,
        AppCommand::SetCreateTableField {
            tab_id: create_tab,
            field: CreateTableField::TableName,
            value: table.clone(),
        },
    );
    for (column_id, name, data_type) in [(1, "id", "UInt64"), (2, "payload", "Array(Nullable(String))")]
    {
        if column_id == 2 {
            dispatch(cx, AppCommand::AddCreateTableColumn(create_tab));
        }
        dispatch(
            cx,
            AppCommand::SetCreateTableColumnField {
                tab_id: create_tab,
                column_id,
                field: CreateTableColumnField::Name,
                value: name.into(),
            },
        );
        dispatch(
            cx,
            AppCommand::SetCreateTableColumnField {
                tab_id: create_tab,
                column_id,
                field: CreateTableColumnField::DataType,
                value: data_type.into(),
            },
        );
    }
    // 新列默认可空；Array 不能使用 Nullable，必须先取消可空才能保存。
    dispatch(
        cx,
        AppCommand::ToggleCreateTableColumnFlag {
            tab_id: create_tab,
            column_id: 2,
            flag: CreateTableColumnFlag::Nullable,
        },
    );
    cx.update(|_, cx| {
        let this = view.read(cx);
        let tab = this
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == create_tab)
            .expect("create tab");
        let fluxdb_app::TabKind::CreateTable(create) = &tab.kind else {
            panic!("create tab kind");
        };
        assert_eq!(create.table_name, table);
        assert_eq!(create.engine, "MergeTree");
        assert!(create.columns[0].primary_key, "id column is the sort key");
    });
    redis_e2e_redraw(cx);
    redis_e2e_click(cx, "create-table-save");
    clickhouse_e2e_wait_apply(cx, &view, create_tab);
    dispatch(cx, AppCommand::CloseTab(create_tab));

    // 重新从服务端读取 DDL，确认保存结果和类型归一化。
    let design_tab = match dispatch(cx, AppCommand::OpenDesignTable(object.clone())) {
        AppEvent::TabOpened(tab_id) => tab_id,
        AppEvent::Failed(error) => panic!("打开设计表失败: {}", error.message),
        _ => panic!("设计表页签没有打开"),
    };
    let columns = clickhouse_e2e_design_columns(cx, &view, design_tab);
    assert_eq!(
        columns,
        vec![
            ("id".into(), "UInt64".into()),
            ("payload".into(), "Array(Nullable(String))".into()),
        ]
    );

    // 真实 ALTER：修改已有列 + 新增列 + 改名，保存后再开一次确认刷新。
    let renamed = format!("{table}_r");
    dispatch(
        cx,
        AppCommand::SetCreateTableField {
            tab_id: design_tab,
            field: CreateTableField::TableName,
            value: renamed.clone(),
        },
    );
    dispatch(
        cx,
        AppCommand::SetCreateTableColumnField {
            tab_id: design_tab,
            column_id: 2,
            field: CreateTableColumnField::DataType,
            value: "String".into(),
        },
    );
    dispatch(cx, AppCommand::AddCreateTableColumn(design_tab));
    dispatch(
        cx,
        AppCommand::SetCreateTableColumnField {
            tab_id: design_tab,
            column_id: 3,
            field: CreateTableColumnField::Name,
            value: "score".into(),
        },
    );
    dispatch(
        cx,
        AppCommand::SetCreateTableColumnField {
            tab_id: design_tab,
            column_id: 3,
            field: CreateTableColumnField::DataType,
            value: "Float64".into(),
        },
    );
    redis_e2e_redraw(cx);
    redis_e2e_click(cx, "create-table-save");
    clickhouse_e2e_wait_apply(cx, &view, design_tab);
    dispatch(cx, AppCommand::CloseTab(design_tab));

    let renamed_object = ObjectPath {
        name: renamed.clone(),
        ..object.clone()
    };
    let design_tab = match dispatch(cx, AppCommand::OpenDesignTable(renamed_object.clone())) {
        AppEvent::TabOpened(tab_id) => tab_id,
        AppEvent::Failed(error) => panic!("重新打开设计表失败: {}", error.message),
        _ => panic!("设计表页签没有重新打开"),
    };
    assert_eq!(
        clickhouse_e2e_design_columns(cx, &view, design_tab),
        vec![
            ("id".into(), "UInt64".into()),
            ("payload".into(), "String".into()),
            ("score".into(), "Float64".into()),
        ]
    );
    dispatch(cx, AppCommand::CloseTab(design_tab));

    // 查询结果网格：ClickHouse 无主键，用整行值定位；真实提交后再查询确认。
    let query_tab = match dispatch(cx, AppCommand::OpenQueryEditor(connection_id)) {
        AppEvent::TabOpened(tab_id) => tab_id,
        _ => panic!("查询页签没有打开"),
    };
    let table_name = format!(
        "{}.{}",
        fluxdb_core::ClickHouseDialect.quote_identifier(&database),
        fluxdb_core::ClickHouseDialect.quote_identifier(&renamed)
    );
    let insert = format!(
        "INSERT INTO {table_name} (`id`, `payload`, `score`) VALUES (1, 'alpha', 1.5), (2, 'beta', 2.5)"
    );
    let execution = match dispatch(
        cx,
        AppCommand::ExecuteQueryText {
            tab_id: query_tab,
            pane_id: QueryPaneId(1),
            text: insert,
        },
    ) {
        AppEvent::QueryFinished(_, _, execution) => execution,
        AppEvent::Failed(error) => panic!("插入测试数据失败: {}", error.message),
        _ => panic!("插入测试数据没有返回执行结果"),
    };
    assert!(
        execution.summaries.iter().all(|summary| summary.success),
        "插入失败: {:?}",
        execution.summaries
    );

    let select = format!("SELECT `id`, `payload`, `score` FROM {table_name} ORDER BY `id`");
    let execution = match dispatch(
        cx,
        AppCommand::ExecuteQueryText {
            tab_id: query_tab,
            pane_id: QueryPaneId(1),
            text: select.clone(),
        },
    ) {
        AppEvent::QueryFinished(_, _, execution) => execution,
        AppEvent::Failed(error) => panic!("查询测试数据失败: {}", error.message),
        _ => panic!("查询测试数据没有返回执行结果"),
    };
    assert!(
        execution.summaries.iter().all(|summary| summary.success),
        "查询失败: {:?}",
        execution.summaries
    );
    let (has_editor, row_count) = cx.update(|_, cx| {
        let this = view.read(cx);
        let tab = this
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == query_tab)
            .expect("query tab");
        let fluxdb_app::TabKind::QueryEditor(editor) = &tab.kind else {
            panic!("query tab kind");
        };
        let pane = editor.pane(QueryPaneId(1)).expect("query pane");
        (
            pane.result_editors.contains_key(&0),
            pane.results.first().map(|page| page.rows.len()).unwrap_or(0),
        )
    });
    assert!(has_editor, "ClickHouse 查询结果应允许网格编辑");
    assert_eq!(row_count, 2, "查询结果应有两条测试数据");

    dispatch(
        cx,
        AppCommand::EditDataCell {
            tab_id: query_tab,
            row: 0,
            column: 1,
            value: CellValue::Text("changed".into()),
        },
    );
    dispatch(cx, AppCommand::StartApplyDataChanges(query_tab));
    let apply_event = dispatch(
        cx,
        AppCommand::RunApplyDataChanges {
            tab_id: query_tab,
            sort: Vec::new(),
            filters: Vec::new(),
        },
    );
    assert!(
        !matches!(apply_event, AppEvent::Failed(_)),
        "提交查询结果编辑失败: {apply_event:?}"
    );

    let verify = match dispatch(
        cx,
        AppCommand::ExecuteQueryText {
            tab_id: query_tab,
            pane_id: QueryPaneId(1),
            text: select,
        },
    ) {
        AppEvent::QueryFinished(_, _, execution) => execution,
        AppEvent::Failed(error) => panic!("复核查询失败: {}", error.message),
        _ => panic!("复核查询没有返回执行结果"),
    };
    let payload = verify
        .results
        .first()
        .and_then(|page| page.rows.first())
        .and_then(|row| row.values.get(1))
        .map(|value| value.display_label())
        .unwrap_or_default();
    assert_eq!(payload, "changed", "查询结果网格编辑应写回 ClickHouse");
    dispatch(cx, AppCommand::CloseTab(query_tab));

    // 导出预览走真实控制器与连接器：行数来自 count()，SQL 只含已选字段。
    let preview = cx
        .update(|_, cx| {
            view.read(cx).controller.preview_data_export(
                &renamed_object,
                &["id".to_string(), "payload".to_string()],
                &[],
                &[],
            )
        })
        .unwrap_or_else(|error| panic!("导出预览失败: {}", error.message));
    assert_eq!(preview.row_count, 2, "导出预览行数应为两条测试数据");
    assert!(
        preview.sql.contains("SELECT `id`, `payload`"),
        "导出预览 SQL 字段不正确: {}",
        preview.sql
    );

    let _ = dispatch(
        cx,
        AppCommand::DropTable {
            object: renamed_object,
            foreign_key_check: ForeignKeyCheckMode::Default,
        },
    );
}

fn clickhouse_e2e_wait_apply(
    cx: &mut gpui::VisualTestContext,
    view: &gpui::Entity<NavicatMain>,
    tab_id: fluxdb_app::TabId,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        cx.run_until_parked();
        redis_e2e_redraw(cx);
        let (done, error) = cx.update(|_, cx| {
            let this = view.read(cx);
            let tab = this
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .expect("save tab should stay open");
            let fluxdb_app::TabKind::CreateTable(create) = &tab.kind else {
                panic!("save tab kind");
            };
            (
                !create.applying && !tab.dirty,
                create.apply_error.as_ref().map(|error| error.message.clone()),
            )
        });
        if let Some(message) = error {
            panic!("保存失败: {message}");
        }
        if done {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待 ClickHouse 保存超时: {:?}",
            cx.update(|_, cx| view.read(cx).controller.state().last_error.clone())
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn clickhouse_e2e_design_columns(
    cx: &mut gpui::VisualTestContext,
    view: &gpui::Entity<NavicatMain>,
    tab_id: fluxdb_app::TabId,
) -> Vec<(String, String)> {
    cx.update(|_, cx| {
        let this = view.read(cx);
        let tab = this
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .expect("design tab");
        let fluxdb_app::TabKind::CreateTable(create) = &tab.kind else {
            panic!("design tab kind");
        };
        assert!(!tab.dirty, "fresh design baseline must not be dirty");
        assert_eq!(create.engine, "MergeTree");
        assert!(
            create.order_by.contains("id"),
            "design reload should keep ORDER BY, got {}",
            create.order_by
        );
        create
            .columns
            .iter()
            .map(|column| (column.name.clone(), column.data_type.clone()))
            .collect()
    })
}

struct ClickHouseE2eSettings {
    host: String,
    port: u16,
    user: String,
    password: String,
    database: String,
}

fn clickhouse_e2e_settings() -> Option<ClickHouseE2eSettings> {
    let raw = std::env::var("FLUXDB_CLICKHOUSE_E2E").ok()?;
    let parts = raw.splitn(5, ':').collect::<Vec<_>>();
    if parts.len() != 5 {
        return None;
    }
    Some(ClickHouseE2eSettings {
        host: parts[0].to_string(),
        port: parts[1].parse().ok()?,
        user: parts[2].to_string(),
        password: parts[3].to_string(),
        database: parts[4].to_string(),
    })
}

#[gpui::test]
fn clickhouse_designer_exposes_sort_options_and_rejects_nullable_composites(
    cx: &mut TestAppContext,
) {
    use fluxdb_app::{AppCommand, AppEvent, CreateTableState, TabKind};
    use fluxdb_core::{
        CompletionColumn, ConnectionConfig, ConnectionId, DatabaseKind, Endpoint, ObjectKind,
        ObjectPath,
    };

    use crate::CreateTableInputKey;

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    let config = ConnectionConfig {
        id: ConnectionId(1),
        name: "ClickHouse designer UI only".into(),
        kind: DatabaseKind::ClickHouse,
        endpoint: Endpoint::Tcp {
            host: "clickhouse-designer.invalid".into(),
            port: 1,
            database: None,
        },
        options: Default::default(),
        redis_profile: None,
        mysql_profile: None,
        postgres_profile: None,
        dameng_profile: None,
        mongo_profile: None,
        sqlserver_profile: None,
        oracle_profile: None,
    };
    controller.dispatch(AppCommand::ReplaceConnections(vec![config.clone()]));
    let object = ObjectPath {
        connection_id: config.id,
        database: Some("default".into()),
        schema: None,
        name: "events".into(),
        kind: ObjectKind::Table,
    };
    let column = |name: &str, type_name: &str, primary_key: bool| CompletionColumn {
        database: Some("default".into()),
        schema: None,
        table: "events".into(),
        name: name.into(),
        type_name: Some(type_name.into()),
        nullable: false,
        primary_key,
        comment: None,
        stable: None,
    };
    let create = CreateTableState::design(
        object,
        DatabaseKind::ClickHouse,
        vec![
            column("id", "UInt64", true),
            column("payload", "String", false),
            column("labels", "Array(Nullable(String))", false),
            column("kind", "LowCardinality(Nullable(String))", false),
            column("amount", "Decimal(18, 4)", false),
            column("created_at", "DateTime64(3)", false),
            column("level", "Enum8('debug' = 1, 'info' = 2)", false),
        ],
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
    );
    let AppEvent::TabOpened(tab_id) = controller
        .dispatch(AppCommand::FinishOpenDesignTable { result: Ok(create) })
    else {
        panic!("design tab");
    };
    cx.update(|cx| {
        extend_component_i18n();
        gpui_component::init(cx);
    });
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| {
            navicat_main_new(
                window,
                cx,
                controller,
                storage,
                gpui_component::ThemeMode::Light,
            )
        });
        Root::new(view, window, cx)
    });
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(1000.)));
    let view = cx.update(|window, cx| {
        window
            .root::<Root>()
            .expect("root")
            .expect("typed root")
            .read(cx)
            .view()
            .clone()
            .downcast::<NavicatMain>()
            .expect("production view")
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });

    // ClickHouse 没有普通索引/外键/触发器，分区与排序键统一进 Options。
    for visible in [
        "create-table-tab:Fields",
        "create-table-tab:Checks",
        "create-table-tab:Options",
        "create-table-tab:SqlPreview",
    ] {
        assert!(cx.debug_bounds(visible).is_some(), "{visible} should render");
    }
    for hidden in [
        "create-table-tab:Indexes",
        "create-table-tab:ForeignKeys",
        "create-table-tab:Triggers",
        "create-table-tab:Partitions",
    ] {
        assert!(
            cx.debug_bounds(hidden).is_none(),
            "{hidden} must be hidden for ClickHouse"
        );
    }

    let sort_key_heading = crate::tr("app.create_table.field.sort_key");
    let sort_key_heading: &'static str =
        Box::leak(format!("create-table-heading:{sort_key_heading}").into_boxed_str());
    assert!(
        cx.debug_bounds(sort_key_heading).is_some(),
        "ClickHouse primary-key column is labelled as sort key"
    );
    let primary_key_heading = crate::tr("app.create_table.field.primary_key");
    let primary_key_heading: &'static str =
        Box::leak(format!("create-table-heading:{primary_key_heading}").into_boxed_str());
    assert!(
        cx.debug_bounds(primary_key_heading).is_none(),
        "ClickHouse must not present a primary-key column"
    );

    cx.update(|_, cx| {
        let view = view.read(cx);
        for (column_id, expected) in [
            (1, "UInt64"),
            (2, "String"),
            (3, "Array(Nullable(String))"),
            (4, "LowCardinality(String)"),
            (5, "Decimal(18, 4)"),
            (6, "DateTime64(3)"),
            (7, "Enum8('debug' = 1, 'info' = 2)"),
        ] {
            assert_eq!(
                view.create_table_type_value_for_test(tab_id, column_id, cx)
                    .as_deref(),
                Some(expected),
                "column {column_id} must keep its ClickHouse type"
            );
        }
    });
    // 参数化/包装类型不拆长度输入，全部保留在类型文本里。
    assert!(
        cx.debug_bounds("create-table-length-0-enabled:false").is_some(),
        "ClickHouse types must not expose the length editor"
    );

    let nullable_id: &'static str = "create-table-nullable-2-enabled:true";
    let composite_nullable: &'static str = "create-table-nullable-3-enabled:false";
    let payload_nullable = cx.debug_bounds(nullable_id).expect("String nullable cell");
    assert!(
        cx.debug_bounds(composite_nullable).is_some(),
        "Array cannot be wrapped in Nullable"
    );
    let composite_bounds = cx
        .debug_bounds(composite_nullable)
        .expect("composite nullable cell");
    cx.simulate_click(composite_bounds.center(), Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    cx.update(|_, cx| {
        let view = view.read(cx);
        let tab = view
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .expect("design tab");
        let TabKind::CreateTable(create) = &tab.kind else {
            panic!("design tab kind");
        };
        assert!(
            !create.columns[2].nullable,
            "clicking a disabled nullable cell must not change the draft"
        );
    });

    cx.simulate_click(payload_nullable.center(), Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    cx.update(|_, cx| {
        let view = view.read(cx);
        let tab = view
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .expect("design tab");
        let TabKind::CreateTable(create) = &tab.kind else {
            panic!("design tab kind");
        };
        assert!(
            create.columns[1].nullable,
            "scalar types keep the nullable toggle"
        );
    });

    let labels_sort_key: &'static str = "create-table-primary-key-3-enabled:true";
    let sort_key_bounds = cx
        .debug_bounds(labels_sort_key)
        .expect("Array sort key cell");
    cx.simulate_click(sort_key_bounds.center(), Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });

    let options_tab = cx.debug_bounds("create-table-tab:Options").expect("options tab");
    cx.simulate_click(options_tab.center(), Modifiers::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    cx.update(|_, cx| {
        let view = view.read(cx);
        let input_value = |key| {
            view.create_table_inputs
                .get(&key)
                .map(|input| input.read(cx).value().to_string())
        };
        assert_eq!(
            input_value(CreateTableInputKey::TableEngineInput(tab_id)).as_deref(),
            Some("MergeTree")
        );
        let order_by =
            input_value(CreateTableInputKey::TableOrderBy(tab_id)).expect("ORDER BY input");
        assert!(
            order_by.contains("labels"),
            "sort-key checkbox updates ORDER BY, got {order_by:?}"
        );
        assert!(input_value(CreateTableInputKey::TablePartitionBy(tab_id)).is_some());
        assert!(input_value(CreateTableInputKey::TableTtl(tab_id)).is_some());
        assert!(input_value(CreateTableInputKey::TableSettings(tab_id)).is_some());
    });
}
