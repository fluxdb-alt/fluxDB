// 数据页键盘导航：方向键移动当前格、Shift+方向键扩展选区、Esc 清筛选。
// 走真实生产视图的点击/按键事件，不直接调选区处理函数。

#[gpui::test]
fn arrow_keys_move_selection_and_escape_clears_filter(cx: &mut TestAppContext) {
    use std::collections::BTreeSet;

    use fluxdb_app::{AppCommand, AppEvent};
    use gpui::MouseButton;
    use fluxdb_core::{
        CellValue, Column, ConnectionConfig, ConnectionId, DataPage, DatabaseKind, Endpoint,
        FilterCombinator, ObjectKind, ObjectPath, Row,
    };

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    let connection_id = ConnectionId(12);
    controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
        id: connection_id,
        name: "keyboard".into(),
        kind: DatabaseKind::Sqlite,
        endpoint: Endpoint::SqliteFile {
            path: temp.path().join("keyboard.sqlite"),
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
        columns: ["id", "name"]
            .into_iter()
            .map(|name| Column {
                name: name.into(),
                type_name: Some("text".into()),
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
        cx.bind_keys([gpui::KeyBinding::new("escape", crate::CancelDialog, None)]);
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
    cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(700.)));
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
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let selected_cell = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let table = view
                .read(cx)
                .data_table_states
                .get(&tab_id)
                .expect("table state")
                .read(cx);
            table.delegate().selected_cell
        })
    };
    let selected_cells = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let table = view
                .read(cx)
                .data_table_states
                .get(&tab_id)
                .expect("table state")
                .read(cx);
            table.delegate().effective_selected_cells()
        })
    };

    // 单击单元格把焦点交给表格，方向键从这里开始移动。
    let first = cx.debug_bounds("data-cell:0:1").expect("first cell");
    cx.simulate_click(first.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(selected_cell(cx), Some((0, 1)));

    cx.simulate_keystrokes("down");
    assert_eq!(selected_cell(cx), Some((1, 1)));
    cx.simulate_keystrokes("down");
    assert_eq!(selected_cell(cx), Some((2, 1)));
    // 已在最后一行，继续向下不越界。
    cx.simulate_keystrokes("down");
    assert_eq!(selected_cell(cx), Some((2, 1)));
    cx.simulate_keystrokes("right");
    assert_eq!(selected_cell(cx), Some((2, 2)));

    // Shift+Up 从锚点 (2,2) 扩到 (1,2)。
    cx.simulate_keystrokes("shift-up");
    assert_eq!(
        selected_cells(cx),
        BTreeSet::from([(1, 2), (2, 2)])
    );
    // 普通方向键把锚点收回到当前格。
    cx.simulate_keystrokes("left");
    assert_eq!(selected_cell(cx), Some((1, 1)));
    assert_eq!(selected_cells(cx), BTreeSet::from([(1, 1)]));

    // Enter 进入当前格内联编辑，Esc 取消。
    let editing = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| view.read(cx).data_cell_editing)
    };
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(editing(cx).is_some(), "Enter must start inline editing");
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(editing(cx).is_none(), "Esc must cancel inline editing");

    // 右键菜单「编辑」同样进入内联编辑。
    let cell = cx.debug_bounds("data-cell:1:1").expect("edit cell");
    cx.simulate_click(cell.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_mouse_down(cell.center(), MouseButton::Right, Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let edit_item = cx
        .debug_bounds("data-cell-edit")
        .expect("edit menu item");
    cx.simulate_click(edit_item.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        editing(cx).is_some(),
        "context menu Edit must start inline editing"
    );
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(editing(cx).is_none());

    // Shift+Enter 打开全量/多行编辑器（数据页详情抽屉）。
    cx.simulate_click(cell.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_keystrokes("shift-enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (open, active) = cx.update(|_, cx| {
        let state = view.read(cx).controller.state();
        let fluxdb_app::TabKind::DataEditor(editor) =
            &state.tabs.iter().find(|tab| tab.id == tab_id).unwrap().kind
        else {
            panic!("data editor tab");
        };
        (editor.cell_detail_panel.open, editor.cell_detail_panel.active_cell)
    });
    assert!(open, "Shift+Enter must open the full cell editor");
    assert_eq!(
        active.map(|cell| (cell.row, cell.column)),
        Some((1, 0)),
        "detail editor targets the selected cell"
    );

    // 设置一条已生效筛选，Esc 应只清筛选。
    cx.update(|_, cx| {
        view.update(cx, |this, _| {
            this.data_filter_rules.insert(
                tab_id,
                vec![crate::DataFilterRule {
                    enabled: true,
                    field: Some("id".into()),
                    operator: crate::DataFilterOperator::Eq,
                    values: vec!["1".into()],
                    advanced_expression: None,
                    typed_values: None,
                    connector: FilterCombinator::And,
                    group_depth: 0,
                    group_end: 0,
                }],
            );
        });
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(
            !view.read(cx).data_filter_rules.contains_key(&tab_id),
            "Escape must clear the active data filter"
        );
    });
}
