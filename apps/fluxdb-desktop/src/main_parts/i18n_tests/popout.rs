/// SQL 编辑器标签弹出：真实生产视图驱动，覆盖右键菜单与快捷键两种入口，验证标签
/// 从主窗口摘除、弹出窗口持有同一标签，以及关闭弹出窗口后窗口被移除。
#[gpui::test]
fn popout_context_menu_moves_query_tab_to_new_window(cx: &mut TestAppContext) {
    use fluxdb_app::AppCommand;
    use fluxdb_core::{ConnectionConfig, ConnectionId, DatabaseKind, Endpoint};
    use gpui::{AnyWindowHandle, AppContext as _, KeyBinding, Modifiers, MouseButton};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    let settings = Settings {
        locale: "en".into(),
        ..Default::default()
    };
    storage.save_settings(&settings).expect("settings");
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::SaveSettings(settings));
    controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
        id: ConnectionId(1),
        name: "popout-sqlite".into(),
        kind: DatabaseKind::Sqlite,
        endpoint: Endpoint::SqliteFile {
            path: temp.path().join("popout.sqlite"),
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
    controller.dispatch(AppCommand::OpenQueryEditorInDatabase {
        connection_id: ConnectionId(1),
        database: Some("main".into()),
        schema: None,
    });
    controller.dispatch(AppCommand::OpenQueryEditorInDatabase {
        connection_id: ConnectionId(1),
        database: Some("main".into()),
        schema: None,
    });

    cx.update(|cx| {
        extend_component_i18n();
        gpui_component::init(cx);
    });
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| {
            let mut app = navicat_main_new(
                window,
                cx,
                controller,
                storage,
                gpui_component::ThemeMode::Light,
            );
            app.ai_chat.recovery_pending = false;
            app
        });
        Root::new(view, window, cx)
    });
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    let popout_shortcut = if cfg!(target_os = "macos") {
        "cmd-shift-n"
    } else {
        "ctrl-shift-n"
    };
    cx.update(|_, cx| {
        cx.bind_keys([KeyBinding::new(popout_shortcut, crate::OpenInNewWindow, None)]);
    });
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
    cx.run_until_parked();

    let (tab_id, second_tab_id) = cx.update(|_, cx| {
        let tabs = &view.read(cx).controller.state().tabs;
        (tabs[0].id, tabs[1].id)
    });
    let tab = cx
        .debug_bounds("workspace-tab:1")
        .expect("query tab rendered");
    cx.simulate_mouse_down(tab.center(), MouseButton::Right, Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let popout_item = cx
        .debug_bounds("tab-menu-popout")
        .expect("open in new window menu item");
    cx.simulate_click(popout_item.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    let read_window = |handle: AnyWindowHandle, cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            let root = window
                .root::<Root>()
                .expect("root")
                .expect("typed root");
            let view = root
                .read(cx)
                .view()
                .clone()
                .downcast::<NavicatMain>()
                .expect("production view");
            let main = view.read(cx);
            (
                main.popout_window,
                main.controller
                    .state()
                    .tabs
                    .iter()
                    .map(|tab| tab.id)
                    .collect::<Vec<_>>(),
            )
        })
        .expect("window readable")
    };

    let main_tabs = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        main_tabs(cx),
        vec![second_tab_id],
        "context menu detaches only the popped tab"
    );

    let windows = cx.windows();
    assert_eq!(windows.len(), 2, "popout adds a window");
    let popout = windows
        .into_iter()
        .find(|handle| read_window(*handle, cx).0)
        .expect("popout window present");
    assert_eq!(read_window(popout, cx).1, vec![tab_id]);

    // 快捷键弹出剩余的活动标签。
    cx.update(|window, cx| {
        view.update(cx, |app, cx| app.focus_handle.focus(window, cx));
        window.draw(cx).clear(cx);
    });
    cx.simulate_keystrokes(popout_shortcut);
    cx.run_until_parked();
    assert!(main_tabs(cx).is_empty(), "shortcut detaches active tab");
    assert_eq!(cx.windows().len(), 3, "shortcut adds another window");
    let popout_handles = cx
        .windows()
        .into_iter()
        .filter(|handle| read_window(*handle, cx).0)
        .collect::<Vec<_>>();
    assert_eq!(popout_handles.len(), 2);
    let mut popped_ids = popout_handles
        .iter()
        .map(|handle| read_window(*handle, cx).1[0].0)
        .collect::<Vec<_>>();
    popped_ids.sort_unstable();
    assert_eq!(popped_ids, vec![tab_id.0, second_tab_id.0]);

    for handle in popout_handles {
        let mut popout_cx = VisualTestContext::from_window(handle, cx);
        assert!(
            !popout_cx.simulate_close(),
            "popout close is intercepted to dispatch CloseTab"
        );
        popout_cx.run_until_parked();
    }
    assert_eq!(cx.windows().len(), 1, "empty popout windows removed");
}
