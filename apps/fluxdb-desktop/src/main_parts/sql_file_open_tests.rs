mod sql_file_open_e2e_tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use fluxdb_app::AppController;
    use fluxdb_core::{ConnectionConfig, ConnectionId, DatabaseKind, Endpoint, Settings};
    use fluxdb_storage::{FileStorage, Storage as _};
    use gpui::{AppContext as _, ExternalPaths, FileDropEvent, PlatformInput, TestAppContext};
    use gpui_component::Root;

    use crate::{NavicatMain, init_i18n, navicat_main_new, app_assets_base_path};

    /// 系统文件拖入必须由真实窗口事件命中根视图的 drop hitbox，并最终打开查询页签。
    #[gpui::test]
    fn dropping_sql_file_opens_query_tab(cx: &mut TestAppContext) {
        use fluxdb_app::{QueryOrigin, TabKind};

        cx.background_executor.allow_parking();
        let temp = tempfile::tempdir().expect("isolated profile");
        let storage = FileStorage::new(temp.path().join("profile"));
        let settings = Settings {
            locale: "en".into(),
            show_sidebar: true,
            ..Default::default()
        };
        storage.save_settings(&settings).expect("settings");
        init_i18n(
            &app_assets_base_path().join("locales"),
            &storage.root_dir().join("locales"),
            "en",
        );
        let sql_path = temp.path().join("dropped.sql");
        // 单行约 1MB：覆盖「超长单行不得让语句切分退化成平方级」的回归。
        let long_line = format!("SELECT 1{};\n", ",1".repeat(350_000));
        fs::write(&sql_path, long_line).expect("sql fixture");

        let mut controller = AppController::new();
        controller.dispatch(fluxdb_app::AppCommand::SaveSettings(settings));
        controller.dispatch(fluxdb_app::AppCommand::ReplaceConnections(vec![
            ConnectionConfig {
                id: ConnectionId(1),
                name: "drop target".into(),
                kind: DatabaseKind::Sqlite,
                endpoint: Endpoint::SqliteFile {
                    path: temp.path().join("drop.sqlite"),
                    read_only: false,
                },
                options: Default::default(),
                redis_profile: None,
                mysql_profile: None,
                postgres_profile: None,
                dameng_profile: None,
                mongo_profile: None,
                sqlserver_profile: None,
                oracle_profile: None,
            },
        ]));
        cx.update(|cx| {
            crate::extend_component_i18n();
            gpui_component::init(cx);
        });
        let profile = storage.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let view = cx.new(|cx| {
                navicat_main_new(
                    window,
                    cx,
                    controller,
                    profile,
                    gpui_component::ThemeMode::Light,
                )
            });
            Root::new(view, window, cx)
        });
        cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(900.)));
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

        // 落到侧边栏上：即使下方全是可交互子元素也必须命中。
        let drop_point = cx
            .debug_bounds("connection-browser")
            .expect("connection browser")
            .center();
        // 先制造键盘输入模态：上游 FileDrop 转 MouseMove 不更新模态，回归点就在这里。
        cx.simulate_input("x");
        let paths = ExternalPaths(vec![sql_path.clone()].into());
        cx.update(|window, cx| {
            for event in [
                FileDropEvent::Entered {
                    position: drop_point,
                    paths,
                },
                FileDropEvent::Pending {
                    position: drop_point,
                },
                FileDropEvent::Submit {
                    position: drop_point,
                },
            ] {
                window.dispatch_event(PlatformInput::FileDrop(event), cx);
            }
        });

        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            cx.background_executor.advance_clock(Duration::from_millis(16));
            cx.run_until_parked();
            if !cx.update(|_, cx| view.read(cx).query_files.loading) {
                break;
            }
            assert!(Instant::now() < deadline, "sql file open did not finish");
            std::thread::yield_now();
        }
        // 打开后必须能完成一次真实渲染：此前工具栏每帧重新切分全文，这里会卡死。
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        cx.update(|_, cx| {
            let app = view.read(cx);
            let opened = app
                .controller
                .state()
                .tabs
                .iter()
                .find_map(|tab| match &tab.kind {
                    TabKind::QueryEditor(query)
                        if query.origin
                            == Some(QueryOrigin::File {
                                path: sql_path.clone(),
                            }) =>
                    {
                        Some(query)
                    }
                    _ => None,
                })
                .expect("query tab opened from dropped sql file");
            assert_eq!(opened.connection_id, ConnectionId(1));
        });
    }
}
