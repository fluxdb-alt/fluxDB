// 数据页左键按住拖动：从起点单元格拖到终点应选中整个矩形区域，
// 松开后不再随指针扩展。随后对选区做批量填充，验证同一列选中行一次写入。
// 走真实生产视图与单元格/菜单/输入框事件，不直接改委托状态或调处理函数。

#[gpui::test]
fn drag_selection_and_batch_fill_apply_to_selected_rows(cx: &mut TestAppContext) {
    use std::collections::BTreeSet;

    use fluxdb_app::{AppCommand, AppEvent};
    use gpui::MouseButton;
    use fluxdb_core::{
        CellValue, Column, ConnectionConfig, ConnectionId, DataPage, DatabaseKind, Endpoint,
        ObjectKind, ObjectPath, Row,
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
    let connection_id = ConnectionId(11);
    controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
        id: connection_id,
        name: "drag selection".into(),
        kind: DatabaseKind::Sqlite,
        endpoint: Endpoint::SqliteFile {
            path: temp.path().join("drag.sqlite"),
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

    // 第 0 列是行号列；从 (0,1) 拖到 (2,2) 应得到 3×2 的矩形选区。
    let start = cx.debug_bounds("data-cell:0:1").expect("start cell");
    let end = cx.debug_bounds("data-cell:2:2").expect("end cell");
    cx.simulate_mouse_down(start.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        gpui::point((start.center().x + end.center().x) / 2., start.center().y),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    cx.simulate_mouse_move(
        end.center(),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    cx.simulate_mouse_up(end.center(), MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let selected = cx.update(|_, cx| {
        let table = view
            .read(cx)
            .data_table_states
            .get(&tab_id)
            .expect("table state")
            .read(cx);
        table.delegate().effective_selected_cells()
    });
    assert_eq!(
        selected,
        BTreeSet::from([(0, 1), (0, 2), (1, 1), (1, 2), (2, 1), (2, 2)])
    );

    // 松开后指针移动不应再改选区。
    let outside = cx.debug_bounds("data-cell:0:1").expect("first cell");
    cx.simulate_mouse_move(outside.center(), None, Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let selected_after_release = cx.update(|_, cx| {
        let table = view
            .read(cx)
            .data_table_states
            .get(&tab_id)
            .expect("table state")
            .read(cx);
        table.delegate().effective_selected_cells()
    });
    assert_eq!(selected_after_release.len(), 6);

    // 批量填充：右键选区内的单元格，点菜单项，在复用内联输入框里追加值并回车。
    let anchor = cx.debug_bounds("data-cell:1:1").expect("anchor cell");
    cx.simulate_mouse_down(
        anchor.center(),
        MouseButton::Right,
        Modifiers::default(),
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let batch_item = cx
        .debug_bounds("data-cell-batch-fill")
        .expect("batch fill menu item");
    cx.simulate_click(batch_item.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    // 列 1 是第一个数据列 id；输入框预填当前值 "1"，追加后应写入所有选中行。
    cx.simulate_input("done");
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (ids, names) = cx.update(|_, cx| {
        use fluxdb_app::TabKind;
        let state = view.read(cx).controller.state();
        let TabKind::DataEditor(editor) =
            &state.tabs.iter().find(|tab| tab.id == tab_id).unwrap().kind
        else {
            panic!("data editor tab");
        };
        let rows = &editor.page.as_ref().expect("page").rows;
        (
            rows.iter()
                .map(|row| row.values[0].display_label())
                .collect::<Vec<_>>(),
            rows.iter()
                .map(|row| row.values[1].display_label())
                .collect::<Vec<_>>(),
        )
    });
    assert_eq!(ids, vec!["1done"; 3]);
    assert_eq!(names, vec!["row 0", "row 1", "row 2"]);
}
