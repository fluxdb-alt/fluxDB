// 定位字段：快捷键/工具栏按钮打开真实生产视图的浮层，输入过滤后 Enter 跳转，
// 隐藏列必须自动恢复可见并选中目标列。

#[gpui::test]
fn field_jump_locates_and_reveals_hidden_column(cx: &mut TestAppContext) {
    use fluxdb_app::{AppCommand, AppEvent};
    use fluxdb_core::{
        CellValue, Column, ConnectionConfig, ConnectionId, DataPage, DatabaseKind, Endpoint,
        ObjectKind, ObjectPath, Row,
    };
    use gpui::KeyBinding;

    use crate::{FieldJumpCancel, FieldJumpConfirm, FieldJumpNext, FieldJumpPrevious, GoToField};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    let connection_id = ConnectionId(21);
    controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
        id: connection_id,
        name: "field-jump".into(),
        kind: DatabaseKind::Sqlite,
        endpoint: Endpoint::SqliteFile {
            path: temp.path().join("field_jump.sqlite"),
            read_only: true,
        },
        options: Default::default(),
        redis_profile: None,
        mysql_profile: None,
        postgres_profile: None,
        dameng_profile: None,
        mongo_profile: None,
        sqlserver_profile: None,
        oracle_profile: None,
    }]));
    let AppEvent::TabOpened(tab_id) =
        controller.dispatch(AppCommand::OpenDataEditor(ObjectPath {
            connection_id,
            database: Some("main".into()),
            schema: None,
            name: "records".into(),
            kind: ObjectKind::Table,
        }))
    else {
        panic!("open data editor tab")
    };

    let page = DataPage {
        columns: [
            ("id", "text"),
            ("name", "text"),
            ("email", "text"),
            (
                "status",
                "Enum8('pending' = 0, 'paid' = 1, 'shipped' = 2, 'cancelled' = 3)",
            ),
        ]
        .into_iter()
        .map(|(name, type_name)| Column {
            name: name.into(),
            type_name: Some(type_name.into()),
            nullable: false,
            primary_key: false,
            comment: None,
        })
        .collect(),
        rows: (0..3)
            .map(|row| Row {
                values: vec![
                    CellValue::Text(format!("{row}")),
                    CellValue::Text(format!("row {row}")),
                    CellValue::Text(format!("user{row}@example.com")),
                    CellValue::Text("pending".into()),
                ],
            })
            .collect(),
        offset: 0,
        limit: 100,
        has_more: false,
        incomplete: None,
    };
    assert!(matches!(
        controller.dispatch(AppCommand::FinishDataPageLoad {
            tab_id,
            generation: 0,
            result: Ok(page.clone()),
        }),
        AppEvent::DataLoaded(..)
    ));

    cx.update(|cx| {
        extend_component_i18n();
        gpui_component::init(cx);
    });
    let page_for_view = page.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| {
            let mut view = navicat_main_new(
                window,
                cx,
                controller,
                storage,
                gpui_component::ThemeMode::Light,
            );
            view.data_table_state(tab_id, &page_for_view, window, cx);
            view
        });
        Root::new(view, window, cx)
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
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

    let shortcut = if cfg!(target_os = "macos") {
        "cmd-shift-g"
    } else {
        "ctrl-shift-g"
    };
    cx.update(|_, cx| {
        cx.bind_keys([
            KeyBinding::new(shortcut, GoToField, None),
            KeyBinding::new("up", FieldJumpPrevious, Some("FieldJump")),
            KeyBinding::new("down", FieldJumpNext, Some("FieldJump")),
            KeyBinding::new("enter", FieldJumpConfirm, Some("FieldJump")),
            KeyBinding::new("escape", FieldJumpCancel, Some("FieldJump")),
        ]);
    });

    let hide_email = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            view.update(cx, |this, cx| {
                this.dispatch(AppCommand::ActivateTab(tab_id), cx);
                this.visible_table_fields.insert(
                    tab_id,
                    ["id".to_string(), "name".to_string()].into_iter().collect(),
                );
                this.refresh_visible_fields_table(tab_id, cx);
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    };
    let email_visible = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            view.read(cx)
                .visible_table_fields
                .get(&tab_id)
                .is_some_and(|fields| fields.contains("email"))
        })
    };
    let selected_column = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            view.read(cx)
                .data_table_states
                .get(&tab_id)
                .expect("table state")
                .read(cx)
                .delegate()
                .selected_cell
                .map(|(_, column)| column)
        })
    };
    let jump_open = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).field_jump_popover == Some(tab_id))
    };

    cx.update(|window, cx| {
        view.update(cx, |this, cx| this.focus_handle.focus(window, cx));
        window.draw(cx).clear(cx);
    });

    // 快捷键打开 → 输入过滤 → Enter 跳转；隐藏列自动恢复可见。
    hide_email(cx);
    assert!(!email_visible(cx));
    cx.simulate_keystrokes(shortcut);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(jump_open(cx), "shortcut must open the field jump popover");

    // 超长类型名只截断类型提示，字段名仍须完整占位。
    let label = cx
        .debug_bounds("field-jump-label:status")
        .expect("status label");
    let type_hint = cx
        .debug_bounds("field-jump-type:status")
        .expect("status type hint");
    assert!(label.size.width > gpui::px(0.), "field label must stay visible");
    assert!(
        type_hint.size.width <= gpui::px(150.),
        "long type hint must be capped"
    );

    cx.simulate_keystrokes("e m a");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| view.read(cx).field_jump_search.clone()),
        "ema"
    );
    assert!(
        jump_open(cx),
        "preview must keep the command palette open"
    );
    assert_eq!(
        selected_column(cx),
        Some(3),
        "typing must preview the target column"
    );
    assert!(
        cx.debug_bounds("field-jump-palette").is_some(),
        "field jump uses a centered command palette"
    );

    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(!jump_open(cx), "Enter must close the popover");
    assert!(email_visible(cx), "hidden target column must be revealed");
    assert_eq!(
        selected_column(cx),
        Some(3),
        "email is table column 3 because column 0 is the row index"
    );

    // 工具栏按钮同样打开浮层并完成跳转。
    hide_email(cx);
    assert!(!email_visible(cx));
    let toggle = cx.debug_bounds("field-jump-toggle").expect("toolbar button");
    cx.simulate_click(toggle.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(jump_open(cx), "toolbar button must open the popover");

    cx.simulate_keystrokes("e m a");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(!jump_open(cx));
    assert!(email_visible(cx));
    assert_eq!(selected_column(cx), Some(3));

    // Esc 取消预览：恢复打开前的隐藏列，不留下预览状态。
    hide_email(cx);
    cx.simulate_keystrokes(shortcut);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("e m a");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(email_visible(cx), "preview reveals the target column");
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(!jump_open(cx), "Esc must close the command palette");
    assert!(!email_visible(cx), "Esc must restore hidden columns");
}
