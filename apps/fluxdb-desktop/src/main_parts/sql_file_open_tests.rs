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
        // 首页默认隐藏侧边栏；展开数据库模块后才有拖入目标。
        cx.update(|_, cx| {
            view.update(cx, |this, cx| {
                this.home_sidebar_visible = true;
                cx.notify();
            });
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

    /// 拖入本地 CSV/JSON：自动创建内存 DuckDB 连接、打开可编辑数据页并写回文件。
    #[gpui::test]
    fn dropping_local_data_files_opens_editable_duckdb_data_tabs(cx: &mut TestAppContext) {
        use fluxdb_app::TabKind;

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
        let csv_path = temp.path().join("people.csv");
        fs::write(&csv_path, "name,age\nalice,30\nbob,41\n").expect("csv fixture");

        let mut controller = AppController::new();
        controller.dispatch(fluxdb_app::AppCommand::SaveSettings(settings));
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
        // 首页默认隐藏侧边栏；展开数据库模块后才有拖入目标。
        cx.update(|_, cx| {
            view.update(cx, |this, cx| {
                this.home_sidebar_visible = true;
                cx.notify();
            });
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let drop_point = cx
            .debug_bounds("connection-browser")
            .expect("connection browser")
            .center();
        cx.simulate_input("x");
        let paths = ExternalPaths(vec![csv_path.clone()].into());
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

        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            cx.background_executor.advance_clock(Duration::from_millis(16));
            cx.run_until_parked();
            let finished = cx.update(|_, cx| {
                let app = view.read(cx);
                app.controller.state().tabs.iter().any(|tab| {
                    let TabKind::DataEditor(editor) = &tab.kind else {
                        return false;
                    };
                    editor.local_file.as_deref() == Some(csv_path.as_path())
                        && !editor.loading
                        && (editor.page.is_some() || editor.error.is_some())
                })
            });
            if finished {
                break;
            }
            assert!(Instant::now() < deadline, "csv data tab did not finish loading");
            std::thread::yield_now();
        }
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let tab_id = cx.update(|_, cx| {
            let app = view.read(cx);
            let (tab, editor) = app
                .controller
                .state()
                .tabs
                .iter()
                .find_map(|tab| match &tab.kind {
                    TabKind::DataEditor(editor)
                        if editor.local_file.as_deref() == Some(csv_path.as_path()) =>
                    {
                        Some((tab, editor))
                    }
                    _ => None,
                })
                .expect("data tab opened from dropped csv file");
            assert_eq!(tab.title, "people.csv");
            assert!(editor.error.is_none(), "data load failed: {:?}", editor.error);
            let page = editor.page.as_ref().expect("csv data page");
            let names: Vec<_> = page.columns.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["name", "age"]);
            assert_eq!(page.rows.len(), 2);
            assert_eq!(page.rows[0].values[0].display_label(), "alice");
            assert_eq!(page.rows[1].values[0].display_label(), "bob");
            assert!(app.data_tab_supports_edit(tab.id));
            let context = app.capture_ai_active_context(cx);
            assert!(context.target.is_empty());
            assert!(context.selected_text.is_none());
            assert!(context.excerpt.is_none());
            assert!(!app.capture_ai_context_json(cx).contains("alice"));
            let connection = app
                .controller
                .state()
                .connections
                .iter()
                .find(|connection| connection.config.id == editor.object.connection_id)
                .expect("duckdb connection");
            assert_eq!(connection.config.kind, DatabaseKind::DuckDb);
            assert_eq!(
                connection.config.endpoint,
                Endpoint::DuckDbFile {
                    path: ":memory:".into()
                }
            );
            let saved = storage.load_connections().expect("saved connections");
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].kind, DatabaseKind::DuckDb);
            tab.id
        });
        cx.update(|_, cx| {
            view.update(cx, |this, cx| this.set_data_auto_commit(tab_id, true, cx));
        });
        cx.update(|_, cx| {
            view.update(cx, |this, cx| {
                let event = this.dispatch(
                    fluxdb_app::AppCommand::EditDataCell {
                        tab_id,
                        row: 0,
                        column: 1,
                        value: fluxdb_core::CellValue::I64(31),
                    },
                    cx,
                );
                assert!(
                    matches!(event, fluxdb_app::AppEvent::TabActivated(_)),
                    "{event:?}"
                );
            });
        });
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            cx.background_executor
                .advance_clock(Duration::from_millis(16));
            cx.run_until_parked();
            let file_saved = fs::read_to_string(&csv_path).ok().as_deref()
                == Some("name,age\nalice,31\nbob,41\n");
            let settled = cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .is_some_and(|tab| match &tab.kind {
                        TabKind::DataEditor(editor) => {
                            editor.changes.is_none()
                                && editor.page.as_ref().is_some_and(|page| {
                                    page.rows.first().is_some_and(|row| {
                                        row.values.get(1)
                                            == Some(&fluxdb_core::CellValue::I64(31))
                                    })
                                })
                        }
                        _ => false,
                    })
            });
            if file_saved && settled {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "csv edit was not saved: file_saved={file_saved}, settled={settled}"
            );
            std::thread::yield_now();
        }

        let json_path = temp.path().join("people.jsonl");
        fs::write(
            &json_path,
            "{\"name\": \"alice\", \"age\": 30}\n{\"name\": \"bob\", \"age\": 41}\n",
        )
        .expect("json fixture");
        let paths = ExternalPaths(vec![json_path.clone()].into());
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
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            cx.background_executor.advance_clock(Duration::from_millis(16));
            cx.run_until_parked();
            let finished = cx.update(|_, cx| {
                let app = view.read(cx);
                app.controller.state().tabs.iter().any(|tab| {
                    let TabKind::DataEditor(editor) = &tab.kind else {
                        return false;
                    };
                    editor.local_file.as_deref() == Some(json_path.as_path())
                        && !editor.loading
                        && (editor.page.is_some() || editor.error.is_some())
                })
            });
            if finished {
                break;
            }
            assert!(Instant::now() < deadline, "json data tab did not finish loading");
            std::thread::yield_now();
        }
        let json_tab_id = cx.update(|_, cx| {
            let app = view.read(cx);
            let (tab, editor) = app
                .controller
                .state()
                .tabs
                .iter()
                .find_map(|tab| match &tab.kind {
                    TabKind::DataEditor(editor)
                        if editor.local_file.as_deref() == Some(json_path.as_path()) =>
                    {
                        Some((tab, editor))
                    }
                    _ => None,
                })
                .expect("data tab opened from dropped json file");
            assert_eq!(tab.title, "people.jsonl");
            assert!(editor.error.is_none(), "json data load failed: {:?}", editor.error);
            let page = editor.page.as_ref().expect("json data page");
            let names: Vec<_> = page.columns.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["name", "age"]);
            assert_eq!(page.rows.len(), 2);
            assert_eq!(page.rows[0].values[0].display_label(), "alice");
            assert!(app.data_tab_supports_edit(tab.id));
            tab.id
        });
        cx.update(|_, cx| {
            view.update(cx, |this, cx| this.set_data_auto_commit(json_tab_id, true, cx));
        });
        cx.update(|_, cx| {
            view.update(cx, |this, cx| {
                let event = this.dispatch(
                    fluxdb_app::AppCommand::EditDataCell {
                        tab_id: json_tab_id,
                        row: 0,
                        column: 1,
                        value: fluxdb_core::CellValue::I64(31),
                    },
                    cx,
                );
                assert!(
                    matches!(event, fluxdb_app::AppEvent::TabActivated(_)),
                    "{event:?}"
                );
            });
        });
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            cx.background_executor
                .advance_clock(Duration::from_millis(16));
            cx.run_until_parked();
            let file_saved = fs::read_to_string(&json_path).ok().as_deref()
                == Some("{\"name\":\"alice\",\"age\":31}\n{\"name\": \"bob\", \"age\": 41}\n");
            let settled = cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == json_tab_id)
                    .is_some_and(|tab| match &tab.kind {
                        TabKind::DataEditor(editor) => {
                            editor.changes.is_none()
                                && editor.page.as_ref().is_some_and(|page| {
                                    page.rows.first().is_some_and(|row| {
                                        row.values.get(1)
                                            == Some(&fluxdb_core::CellValue::I64(31))
                                    })
                                })
                        }
                        _ => false,
                    })
            });
            if file_saved && settled {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "json edit was not saved: file_saved={file_saved}, settled={settled}"
            );
            std::thread::yield_now();
        }
    }
}
