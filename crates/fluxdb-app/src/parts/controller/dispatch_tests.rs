#[cfg(test)]
mod controller_dispatch_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn sqlite_draft(name: &str) -> ConnectionDraft {
        ConnectionDraft {
            name: name.into(),
            kind: DatabaseKind::Sqlite,
            endpoint: Endpoint::SqliteFile {
                path: ":memory:".into(),
            },
            options: BTreeMap::new(),
            redis_profile: None,
            mysql_profile: None,
            postgres_profile: None,
            dameng_profile: None,
            sqlserver_profile: None,
            mongo_profile: None,
            oracle_profile: None,
        }
    }

    #[test]
    fn connection_commands_preserve_grouping_and_remove_only_owned_tabs() {
        let mut controller = AppController::new();
        let AppEvent::ConnectionCreated(mut first) =
            controller.dispatch(AppCommand::CreateConnection(sqlite_draft("first")))
        else {
            panic!("first connection must be created");
        };
        let AppEvent::ConnectionCreated(second) =
            controller.dispatch(AppCommand::CreateConnection(sqlite_draft("second")))
        else {
            panic!("second connection must be created");
        };
        assert_ne!(first.id, second.id);
        let AppEvent::ConnectionGroupCreated(group) =
            controller.dispatch(AppCommand::CreateConnectionGroup("local".into()))
        else {
            panic!("connection group must be created");
        };
        controller.dispatch(AppCommand::MoveConnectionToGroup {
            connection_id: first.id,
            group_id: group.id,
        });
        controller.dispatch(AppCommand::RenameConnectionGroup {
            group_id: group.id,
            name: "renamed".into(),
        });
        controller.dispatch(AppCommand::ToggleConnectionGroup(group.id));
        let layout = &controller.state().sidebar_layout;
        assert_eq!(layout.groups[0].name, "renamed");
        assert!(layout.groups[0].collapsed);
        assert!(layout.order.iter().any(|entry| matches!(
            entry,
            fluxdb_core::SidebarOrderEntry::Group { id, connection_ids }
                if *id == group.id && connection_ids == &[first.id]
        )));

        controller.dispatch(AppCommand::OpenQueryEditor(first.id));
        let AppEvent::TabOpened(second_tab) =
            controller.dispatch(AppCommand::OpenQueryEditor(second.id))
        else {
            panic!("second query tab must open");
        };
        first.name = "updated".into();
        assert_eq!(
            controller.dispatch(AppCommand::UpdateConnection(first.clone())),
            AppEvent::ConnectionUpdated(first.clone())
        );
        assert_eq!(controller.state().tabs.len(), 2);
        assert_eq!(controller.connection_config(first.id), Some(&first));
        assert_eq!(
            controller.dispatch(AppCommand::DeleteConnection(first.id)),
            AppEvent::ConnectionDeleted(first.id)
        );
        assert!(controller.connection_config(first.id).is_none());
        assert_eq!(controller.connection_config(second.id), Some(&second));
        assert_eq!(controller.state().tabs.len(), 1);
        assert_eq!(controller.state().tabs[0].id, second_tab);
        assert_eq!(controller.state().active_tab, Some(second_tab));
    }

    #[test]
    fn saving_access_level_policy_refreshes_bound_connections() {
        let mut controller = AppController::new();
        let mut draft = sqlite_draft("prod");
        draft.options.insert(
            fluxdb_core::ACCESS_LEVEL_OPTION.to_string(),
            fluxdb_core::DEFAULT_PROD_ACCESS_LEVEL_ID.to_string(),
        );
        let AppEvent::ConnectionCreated(created) =
            controller.dispatch(AppCommand::CreateConnection(draft))
        else {
            panic!("connection must be created");
        };
        assert!(controller.connection_config(created.id).unwrap().is_read_only());

        let mut settings = controller.state().settings.clone();
        settings
            .access_levels
            .iter_mut()
            .find(|level| level.id == fluxdb_core::DEFAULT_PROD_ACCESS_LEVEL_ID)
            .expect("production level")
            .write_access = fluxdb_core::AccessWriteAccess::ReadWrite;
        controller.dispatch(AppCommand::SaveSettings(settings));
        let updated = controller.connection_config(created.id).unwrap();
        assert_eq!(
            updated.write_access(),
            fluxdb_core::AccessWriteAccess::ReadWrite
        );
        assert!(!updated.is_read_only());

        let mut settings = controller.state().settings.clone();
        settings
            .access_levels
            .iter_mut()
            .find(|level| level.id == fluxdb_core::DEFAULT_PROD_ACCESS_LEVEL_ID)
            .expect("production level")
            .write_access = fluxdb_core::AccessWriteAccess::ReadOnly;
        controller.dispatch(AppCommand::SaveSettings(settings));
        assert!(controller.connection_config(created.id).unwrap().is_read_only());
    }

    #[test]
    fn inactive_data_editor_keeps_active_tab_and_allows_initial_ai_query() {
        let mut controller = AppController::new();
        let config = sqlite_draft("lazy-tabs").into_config(ConnectionId(1));
        controller.dispatch(AppCommand::ReplaceConnections(vec![config]));
        let existing_object = ObjectPath {
            connection_id: ConnectionId(1),
            database: Some("main".into()),
            schema: None,
            name: "items".into(),
            kind: ObjectKind::Table,
        };
        let lazy_object = ObjectPath {
            name: "lazy_items".into(),
            ..existing_object.clone()
        };
        let AppEvent::TabOpened(existing_tab) =
            controller.dispatch(AppCommand::OpenDataEditor(existing_object))
        else {
            panic!("data tab must open");
        };
        let AppEvent::TabOpened(lazy_tab) = controller
            .dispatch(AppCommand::OpenDataEditorInactive(lazy_object.clone()))
        else {
            panic!("lazy data tab must open");
        };
        assert_ne!(lazy_tab, existing_tab);
        assert_eq!(controller.state().active_tab, Some(existing_tab));
        assert!(matches!(
            controller.dispatch(AppCommand::OpenDataEditorInactive(lazy_object)),
            AppEvent::TabOpened(tab_id) if tab_id == lazy_tab
        ));
        assert_eq!(controller.state().active_tab, Some(existing_tab));
        let tab = controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == lazy_tab)
            .expect("lazy tab");
        let TabKind::DataEditor(editor) = &tab.kind else {
            panic!("lazy tab must be a data editor");
        };
        assert!(editor.loading);
        assert!(editor.page.is_none());
        assert!(matches!(
            controller.dispatch(AppCommand::BeginAiTableQuery {
                tab_id: lazy_tab,
                limit: 100,
            }),
            AppEvent::DataPageLoadStarted { .. }
        ));
    }

    #[test]
    fn tab_commands_reuse_views_and_keep_dirty_close_confirmation() {
        let mut controller = AppController::new();
        let config = sqlite_draft("tabs").into_config(ConnectionId(1));
        controller.dispatch(AppCommand::ReplaceConnections(vec![config]));
        let object = ObjectPath {
            connection_id: ConnectionId(1),
            database: Some("main".into()),
            schema: None,
            name: "items".into(),
            kind: ObjectKind::Table,
        };
        let AppEvent::TabOpened(data_tab) =
            controller.dispatch(AppCommand::OpenDataEditor(object.clone()))
        else {
            panic!("data tab must open");
        };
        assert_eq!(
            controller.dispatch(AppCommand::OpenDataEditor(object.clone())),
            AppEvent::TabActivated(data_tab)
        );
        let AppEvent::TabOpened(backup_tab) =
            controller.dispatch(AppCommand::OpenBackupList(object.clone()))
        else {
            panic!("backup tab must open");
        };
        assert_eq!(
            controller.dispatch(AppCommand::OpenBackupList(object.clone())),
            AppEvent::TabActivated(backup_tab)
        );
        let AppEvent::TabOpened(er_tab) =
            controller.dispatch(AppCommand::OpenErDiagram(object.clone()))
        else {
            panic!("ER tab must open");
        };
        assert_eq!(
            controller.dispatch(AppCommand::OpenErDiagram(object)),
            AppEvent::TabActivated(er_tab)
        );
        assert_eq!(controller.state().tabs.len(), 3);
        controller.dispatch(AppCommand::SetTabDirty {
            tab_id: data_tab,
            dirty: true,
        });
        assert_eq!(
            controller.dispatch(AppCommand::CloseTab(data_tab)),
            AppEvent::TabCloseRequested(data_tab)
        );
        assert_eq!(controller.state().pending_dirty_tab_close, Some(data_tab));
        assert_eq!(controller.state().tabs.len(), 3);
        assert_eq!(
            controller.dispatch(AppCommand::CancelCloseDirtyTab(data_tab)),
            AppEvent::TabCloseCancelled(data_tab)
        );
        assert!(controller.state().pending_dirty_tab_close.is_none());
        assert!(controller.find_tab(data_tab).unwrap().dirty);
        controller.dispatch(AppCommand::CloseTab(data_tab));
        assert_eq!(
            controller.dispatch(AppCommand::ConfirmCloseDirtyTab(data_tab)),
            AppEvent::TabClosed(data_tab)
        );
        assert!(controller.find_tab(data_tab).is_none());
        assert_eq!(controller.state().active_tab, Some(er_tab));
        assert_eq!(
            controller.dispatch(AppCommand::PinTab(backup_tab)),
            AppEvent::TabActivated(backup_tab)
        );
        assert_eq!(controller.state().tabs[0].id, backup_tab);
        assert_eq!(
            controller.dispatch(AppCommand::DeactivateTab),
            AppEvent::TabActivated(TabId(0))
        );
        assert!(controller.state().active_tab.is_none());
        controller.dispatch(AppCommand::ActivateTab(er_tab));
        assert_eq!(
            controller.dispatch(AppCommand::CloseTabs(vec![backup_tab, backup_tab])),
            AppEvent::TabClosed(backup_tab)
        );
        assert_eq!(controller.state().tabs.len(), 1);
        assert_eq!(controller.state().active_tab, Some(er_tab));
    }

    #[test]
    fn closing_last_tab_in_workspace_returns_home_instead_of_switching_workspace() {
        let mut controller = AppController::new();
        let AppEvent::TabOpened(first_query) =
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)))
        else {
            panic!("first query tab must open");
        };
        let AppEvent::TabOpened(second_query) =
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(2)))
        else {
            panic!("second query tab must open");
        };
        let AppEvent::TabOpened(http_tab) = controller.dispatch(AppCommand::OpenHttpRequest) else {
            panic!("HTTP tab must open");
        };

        // 数据库组还有标签时，关掉活动标签应留在数据库组。
        controller.dispatch(AppCommand::ActivateTab(second_query));
        controller.dispatch(AppCommand::CloseTab(second_query));
        assert_eq!(controller.state().active_tab, Some(first_query));

        // 数据库组已空：即使 API 标签还在，也回首页，不跳去 API 工作区。
        controller.dispatch(AppCommand::CloseTab(first_query));
        assert!(controller.state().active_tab.is_none());
        assert_eq!(controller.state().tabs.len(), 1);

        // API 组最后一个标签关闭后同样回首页。
        controller.dispatch(AppCommand::ActivateTab(http_tab));
        controller.dispatch(AppCommand::CloseTab(http_tab));
        assert!(controller.state().active_tab.is_none());
        assert!(controller.state().tabs.is_empty());
    }

    #[test]
    fn restore_workspace_rebuilds_tabs_and_keeps_drafts() {
        let mut controller = AppController::new();
        let snapshot = fluxdb_core::WorkspaceSnapshot {
            tabs: vec![
                fluxdb_core::WorkspaceTab::Query {
                    connection_id: 7,
                    database: Some("main".into()),
                    schema: None,
                    text: "select 1".into(),
                    title: "Query".into(),
                },
                fluxdb_core::WorkspaceTab::Http {
                    title: "API 请求".into(),
                    name: None,
                    saved_request_id: None,
                    method: "POST".into(),
                    url: "https://example.com".into(),
                    host_override: None,
                    headers: "X-Test: 1".into(),
                    body: "{\"a\":1}".into(),
                    transport: fluxdb_core::HttpTransportSettings::default(),
                },
                fluxdb_core::WorkspaceTab::HttpHome,
            ],
            active: Some(1),
        };

        let event = controller.dispatch(AppCommand::RestoreWorkspace { snapshot });
        let AppEvent::TabOpened(active) = event else {
            panic!("restored active tab must open");
        };
        // 旧快照里的 API 首页占位已废弃，恢复时忽略。
        assert_eq!(controller.state().tabs.len(), 2);
        assert_eq!(controller.state().active_tab, Some(active));
        match &controller.state().tabs[0].kind {
            TabKind::QueryEditor(editor) => {
                assert_eq!(editor.connection_id, ConnectionId(7));
                assert_eq!(editor.active().text, "select 1");
            }
            other => panic!("expected query editor, got {other:?}"),
        }
        match &controller.state().tabs[1].kind {
            TabKind::HttpRequest(request) => {
                assert_eq!(request.method, HttpMethod::Post);
                assert_eq!(request.url, "https://example.com");
                assert_eq!(request.headers, "X-Test: 1");
                assert_eq!(request.body, "{\"a\":1}");
            }
            other => panic!("expected HTTP request, got {other:?}"),
        }
    }

    #[test]
    fn restore_workspace_does_not_replace_existing_tabs() {
        let mut controller = AppController::new();
        controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)));
        controller.dispatch(AppCommand::RestoreWorkspace {
            snapshot: fluxdb_core::WorkspaceSnapshot {
                tabs: vec![fluxdb_core::WorkspaceTab::Query {
                    connection_id: 2,
                    database: None,
                    schema: None,
                    text: "select 2".into(),
                    title: "Restored".into(),
                }],
                active: Some(0),
            },
        });
        assert_eq!(controller.state().tabs.len(), 1);
        match &controller.state().tabs[0].kind {
            TabKind::QueryEditor(editor) => assert_eq!(editor.connection_id, ConnectionId(1)),
            other => panic!("expected existing query editor, got {other:?}"),
        }
    }

    #[test]
    fn popout_fork_and_detach_keep_tab_identity_without_closing_other_tabs() {
        let mut controller = AppController::new();
        let config = sqlite_draft("popout").into_config(ConnectionId(1));
        controller.dispatch(AppCommand::ReplaceConnections(vec![config]));
        let AppEvent::TabOpened(first_tab) =
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)))
        else {
            panic!("first query tab must open");
        };
        let AppEvent::TabOpened(second_tab) =
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)))
        else {
            panic!("second query tab must open");
        };
        controller.dispatch(AppCommand::SetTabDirty {
            tab_id: first_tab,
            dirty: true,
        });
        controller.dispatch(AppCommand::CloseTab(first_tab));
        assert_eq!(controller.state().pending_dirty_tab_close, Some(first_tab));

        let forked = controller
            .fork_tab_for_popout(first_tab)
            .expect("existing tab can be forked");
        assert_eq!(forked.state().tabs.len(), 1);
        assert_eq!(forked.state().tabs[0].id, first_tab);
        assert_eq!(forked.state().active_tab, Some(first_tab));
        assert!(forked.find_tab(first_tab).unwrap().dirty);
        assert!(forked.state().pending_dirty_tab_close.is_none());
        assert_eq!(controller.state().tabs.len(), 2);
        assert_eq!(controller.state().pending_dirty_tab_close, Some(first_tab));

        assert!(controller.detach_tab_for_popout(first_tab));
        assert_eq!(controller.state().tabs.len(), 1);
        assert_eq!(controller.state().tabs[0].id, second_tab);
        assert_eq!(controller.state().active_tab, Some(second_tab));
        assert!(controller.state().pending_dirty_tab_close.is_none());
        assert!(controller.find_tab(first_tab).is_none());
        assert_eq!(forked.state().tabs[0].id, first_tab);

        assert!(controller.fork_tab_for_popout(first_tab).is_none());
        assert!(!controller.detach_tab_for_popout(first_tab));
    }

    #[test]
    fn connection_tree_refresh_still_invalidates_completion_before_routing() {
        let mut controller = AppController::new();
        let config = sqlite_draft("completion").into_config(ConnectionId(1));
        controller.dispatch(AppCommand::ReplaceConnections(vec![config]));
        let key = CompletionIndex::db_key(ConnectionId(1), Some("main"), None);
        controller
            .completion_index
            .lock()
            .unwrap()
            .metas
            .insert(key.clone(), empty_completion_meta(DatabaseKind::Sqlite));
        assert!(!controller.completion_index.lock().unwrap().metas[&key].dirty);

        // 连接未展开，不访问数据库；公共前置处理仍须失效已有 scope。
        assert_eq!(
            controller.dispatch(AppCommand::RefreshConnectionTree),
            AppEvent::ObjectsLoaded(None, Vec::new())
        );
        let index = controller.completion_index.lock().unwrap();
        assert!(index.metas[&key].dirty);
        assert!(index.is_database_dirty(ConnectionId(1), Some("main"), None));
    }

    /// 连接串导入命令必须路由到 Mongo 处理器，而不是兜底落到表处理器报内部错误。
    #[test]
    fn discover_mongo_connection_routes_to_mongo_handler() {
        let mut controller = AppController::new();
        let event = controller.dispatch(AppCommand::DiscoverMongoConnection {
            connection_string:
                "mongodb+srv://user:pass@cluster0.h0l2m0b.mongodb.net".to_string(),
        });
        let AppEvent::MongoConnectionDiscovered(draft) = event else {
            panic!("MongoDB 连接串导入应返回发现事件，实际 {event:?}");
        };
        assert_eq!(draft.kind, DatabaseKind::MongoDb);
        let profile = draft.mongo_profile.expect("应带上解析出的 Mongo 档案");
        assert!(profile.srv);
        assert_eq!(profile.basic.username, "user");
    }

    #[test]
    fn commands_on_small_stack_handle_mysql_handshake_failure() {
        const CHILD_PORT: &str = "FLUXDB_DISPATCH_STACK_TEST_PORT";
        const CHILD_MODE: &str = "FLUXDB_DISPATCH_STACK_TEST_MODE";
        const TEST_NAME: &str =
            "controller_dispatch_tests::commands_on_small_stack_handle_mysql_handshake_failure";

        if let Ok(port) = std::env::var(CHILD_PORT) {
            let mut controller = AppController::new();
            let config = ConnectionConfig {
                id: ConnectionId(1),
                name: "query-stack-test".into(),
                kind: DatabaseKind::MySql,
                endpoint: fluxdb_core::Endpoint::Tcp {
                    host: "127.0.0.1".into(),
                    port: port.parse().unwrap(),
                    database: None,
                },
                options: BTreeMap::new(),
                mysql_profile: None,
                postgres_profile: None,
                dameng_profile: None,
                sqlserver_profile: None,
                mongo_profile: None,
                oracle_profile: None,
                redis_profile: None,
            };
            controller.dispatch(AppCommand::ReplaceConnections(vec![config]));
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)));
            let tab_id = controller.state().active_tab.unwrap();
            let mode = std::env::var(CHILD_MODE).unwrap();
            let is_query = matches!(mode.as_str(), "default" | "explicit");
            if is_query {
                controller.dispatch(AppCommand::StartQueryExecution { tab_id, pane_id: QueryPaneId(1) });
            }
            let object = ObjectPath {
                connection_id: ConnectionId(1),
                database: None,
                schema: None,
                name: "stack_source".into(),
                kind: ObjectKind::Table,
            };
            let command = match mode.as_str() {
                "default" => AppCommand::ExecuteQueryText {
                    tab_id,
                    pane_id: QueryPaneId(1),
                    text: "SELECT 1".into(),
                },
                "explicit" => AppCommand::ExecuteQueryTextWithOptions {
                    tab_id,
                    pane_id: QueryPaneId(1),
                    text: "SELECT 1".into(),
                    options: QueryExecutionOptions::default(),
                },
                "copy" => AppCommand::CopyTable {
                    object,
                    new_name: "stack_target".into(),
                    copy_data: false,
                },
                "drop" => AppCommand::DropTable {
                    object,
                    foreign_key_check: ForeignKeyCheckMode::Default,
                },
                _ => panic!("unexpected command mode"),
            };
            // 与 macOS GCD 一样使用小栈；溢出会终止子进程，不能拖垮其他用例。
            std::thread::Builder::new()
                .stack_size(512 * 1024)
                .spawn(move || {
                    let AppEvent::Failed(error) = controller.dispatch(command) else {
                        panic!("incomplete TLS handshake must report a connection error");
                    };
                    assert_eq!(error.title, "连接失败");
                    assert!(error.retryable);
                    assert_eq!(controller.state().last_error.as_ref(), Some(&error));
                    let TabKind::QueryEditor(editor) =
                        &controller.state().active_tab().unwrap().kind
                    else {
                        panic!("query tab must remain open");
                    };
                    assert!(!editor.running);
                    if is_query {
                        assert_eq!(editor.error.as_ref(), Some(&error));
                    } else {
                        assert!(editor.error.is_none());
                    }
                    assert!(editor.results.is_empty());
                    assert!(editor.summaries.is_empty());
                })
                .unwrap()
                .join()
                .unwrap();
            return;
        }

        for mode in ["default", "explicit", "copy", "drop"] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(
                    CHILD_PORT,
                    listener.local_addr().unwrap().port().to_string(),
                )
                .env(CHILD_MODE, mode)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                            let _ = child.kill();
                            let output = child.wait_with_output().unwrap();
                            panic!("{mode}: no handshake connection: {output:?}");
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("{mode}: accept failed: {error}"),
                }
            };
            // macOS 的 accept 会继承 listener 的非阻塞标志，读包前显式恢复。
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();

            // 仅模拟支持 TLS 的 MySQL greeting；不认证，也不接收或执行 SQL。
            let capabilities: u32 = 1 | 4 | 512 | 2048 | 8192 | 32768 | 131072 | 524288;
            let mut greeting = b"\x0a8.0.36\0\x01\0\0\0abcdefgh\0".to_vec();
            greeting.extend_from_slice(&(capabilities as u16).to_le_bytes());
            greeting.extend_from_slice(b"\x2d\x02\0");
            greeting.extend_from_slice(&((capabilities >> 16) as u16).to_le_bytes());
            greeting.push(21);
            greeting.extend_from_slice(&[0; 10]);
            greeting.extend_from_slice(b"ijklmnopqrst\0mysql_native_password\0");
            let mut packet = (greeting.len() as u32).to_le_bytes();
            packet[3] = 0;
            stream.write_all(&packet).unwrap();
            stream.write_all(&greeting).unwrap();
            let mut ssl_request = [0; 36];
            let handshake = stream.read_exact(&mut ssl_request);
            drop(stream);

            let deadline = Instant::now() + Duration::from_secs(30);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("{mode}: query child timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{mode}: {output:?}");
            handshake.unwrap();
            assert_eq!(&ssl_request[..3], &[32, 0, 0]);
            let flags = u32::from_le_bytes(ssl_request[4..8].try_into().unwrap());
            assert_ne!(flags & 2048, 0, "{mode}: client must request TLS");
        }
    }

    #[test]
    fn query_database_switch_clears_results_and_resets_postgres_schema() {
        let mut controller = AppController::new();
        let mut draft = sqlite_draft("postgres-scope");
        draft.kind = DatabaseKind::Postgres;
        controller.dispatch(AppCommand::ReplaceConnections(vec![
            draft.into_config(ConnectionId(1)),
        ]));
        let AppEvent::TabOpened(tab_id) = controller.dispatch(
            AppCommand::OpenQueryEditorInDatabase {
                connection_id: ConnectionId(1),
                database: Some("app".into()),
                schema: Some("testA".into()),
            },
        ) else {
            panic!("query tab");
        };
        controller.dispatch(AppCommand::UpdateQueryText {
            tab_id,
            pane_id: QueryPaneId(1),
            text: "SELECT 1".into(),
        });
        // 直接塞入结果，避免依赖真实 PG 连接；这里只验证作用域切换的状态迁移。
        if let Some(tab) = controller.find_tab_mut(tab_id)
            && let TabKind::QueryEditor(editor) = &mut tab.kind
        {
            editor.results.push(fluxdb_core::DataPage {
                columns: Vec::new(),
                rows: Vec::new(),
                offset: 0,
                limit: 0,
                has_more: false,
                incomplete: None,
            });
            editor.summaries.push(QueryExecutionSummary {
                sql: "SELECT 1".into(),
                kind: fluxdb_core::QueryStatementKind::ResultSet,
                success: true,
                message: String::new(),
                returned_rows: 1,
                affected_rows: 0,
                elapsed_ms: 0,
            });
        }

        let event = controller.dispatch(AppCommand::SetQueryDatabase {
            tab_id,
            database: Some("other".into()),
        });
        assert_eq!(event, AppEvent::TabActivated(tab_id));
        let Some(tab) = controller.find_tab(tab_id) else {
            panic!("query tab");
        };
        let TabKind::QueryEditor(editor) = &tab.kind else {
            panic!("query editor");
        };
        assert_eq!(editor.database.as_deref(), Some("other"));
        // PostgreSQL schema 只在旧库内有效，必须回到连接默认（None）。
        assert_eq!(editor.schema, None);
        assert!(editor.results.is_empty());
        assert!(editor.summaries.is_empty());
        assert_eq!(editor.text, "SELECT 1");
    }

    #[test]
    fn query_schema_switch_clears_results_and_keeps_database() {
        let mut controller = AppController::new();
        let mut draft = sqlite_draft("schema-scope");
        draft.kind = DatabaseKind::Postgres;
        controller.dispatch(AppCommand::ReplaceConnections(vec![
            draft.into_config(ConnectionId(1)),
        ]));
        let AppEvent::TabOpened(tab_id) = controller.dispatch(
            AppCommand::OpenQueryEditorInDatabase {
                connection_id: ConnectionId(1),
                database: Some("app".into()),
                schema: Some("testA".into()),
            },
        ) else {
            panic!("query tab");
        };
        if let Some(tab) = controller.find_tab_mut(tab_id)
            && let TabKind::QueryEditor(editor) = &mut tab.kind
        {
            editor.results.push(fluxdb_core::DataPage {
                columns: Vec::new(),
                rows: Vec::new(),
                offset: 0,
                limit: 0,
                has_more: false,
                incomplete: None,
            });
        }
        let event = controller.dispatch(AppCommand::SetQuerySchema {
            tab_id,
            schema: None,
        });
        assert_eq!(event, AppEvent::TabActivated(tab_id));
        let Some(tab) = controller.find_tab(tab_id) else {
            panic!("query tab");
        };
        let TabKind::QueryEditor(editor) = &tab.kind else {
            panic!("query editor");
        };
        assert_eq!(editor.database.as_deref(), Some("app"));
        assert_eq!(editor.schema, None);
        assert!(editor.results.is_empty());
    }

    #[test]
    fn query_scope_switch_is_rejected_while_running() {
        let mut controller = AppController::new();
        controller.dispatch(AppCommand::ReplaceConnections(vec![
            sqlite_draft("running-scope").into_config(ConnectionId(1)),
        ]));
        let AppEvent::TabOpened(tab_id) =
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)))
        else {
            panic!("query tab");
        };
        controller.dispatch(AppCommand::StartQueryExecution { tab_id, pane_id: QueryPaneId(1) });
        let event = controller.dispatch(AppCommand::SetQueryDatabase {
            tab_id,
            database: Some("other".into()),
        });
        assert!(matches!(event, AppEvent::Failed(_)));
        let Some(tab) = controller.find_tab(tab_id) else {
            panic!("query tab");
        };
        let TabKind::QueryEditor(editor) = &tab.kind else {
            panic!("query editor");
        };
        assert!(editor.database.is_none());
    }

    #[test]
    fn query_panes_split_independently_and_keep_own_text() {
        let mut controller = AppController::new();
        controller.dispatch(AppCommand::ReplaceConnections(vec![
            sqlite_draft("split-panes").into_config(ConnectionId(1)),
        ]));
        let AppEvent::TabOpened(tab_id) =
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)))
        else {
            panic!("query tab");
        };
        let first_pane = QueryPaneId(1);
        assert!(matches!(
            controller.dispatch(AppCommand::SplitQueryPane {
                tab_id,
                pane_id: first_pane,
                direction: QuerySplitDirection::Columns,
            }),
            AppEvent::TabActivated(id) if id == tab_id
        ));
        let second_pane = {
            let Some(tab) = controller.find_tab(tab_id) else {
                panic!("query tab");
            };
            let TabKind::QueryEditor(editor) = &tab.kind else {
                panic!("query editor");
            };
            assert_eq!(editor.pane_count(), 2);
            assert_ne!(editor.active_pane, first_pane);
            assert!(matches!(
                &editor.layout,
                QueryPaneLayout::Split { direction: QuerySplitDirection::Columns, .. }
            ));
            editor.active_pane
        };
        // 任意一屏都能继续拆分，不限制为两屏。
        controller.dispatch(AppCommand::SplitQueryPane {
            tab_id,
            pane_id: second_pane,
            direction: QuerySplitDirection::Rows,
        });
        let third_pane = {
            let Some(tab) = controller.find_tab(tab_id) else {
                panic!("query tab");
            };
            let TabKind::QueryEditor(editor) = &tab.kind else {
                panic!("query editor");
            };
            assert_eq!(editor.pane_count(), 3);
            editor.active_pane
        };
        controller.dispatch(AppCommand::UpdateQueryText {
            tab_id,
            pane_id: first_pane,
            text: "SELECT 1".into(),
        });
        controller.dispatch(AppCommand::UpdateQueryText {
            tab_id,
            pane_id: third_pane,
            text: "SELECT 3".into(),
        });
        let Some(tab) = controller.find_tab(tab_id) else {
            panic!("query tab");
        };
        let TabKind::QueryEditor(editor) = &tab.kind else {
            panic!("query editor");
        };
        assert_eq!(editor.pane(first_pane).unwrap().text, "SELECT 1");
        assert_eq!(editor.pane(second_pane).unwrap().text, "");
        assert_eq!(editor.pane(third_pane).unwrap().text, "SELECT 3");
        assert!(editor.active_pane == third_pane);
    }

    #[test]
    fn query_pane_close_keeps_sibling_and_last_pane_is_protected() {
        let mut controller = AppController::new();
        controller.dispatch(AppCommand::ReplaceConnections(vec![
            sqlite_draft("close-panes").into_config(ConnectionId(1)),
        ]));
        let AppEvent::TabOpened(tab_id) =
            controller.dispatch(AppCommand::OpenQueryEditor(ConnectionId(1)))
        else {
            panic!("query tab");
        };
        controller.dispatch(AppCommand::SplitQueryPane {
            tab_id,
            pane_id: QueryPaneId(1),
            direction: QuerySplitDirection::Rows,
        });
        let second_pane = QueryPaneId(2);
        controller.dispatch(AppCommand::UpdateQueryText {
            tab_id,
            pane_id: second_pane,
            text: "SELECT 2".into(),
        });

        assert!(matches!(
            controller.dispatch(AppCommand::CloseQueryPane {
                tab_id,
                pane_id: QueryPaneId(1),
            }),
            AppEvent::TabActivated(id) if id == tab_id
        ));
        let Some(tab) = controller.find_tab(tab_id) else {
            panic!("query tab");
        };
        let TabKind::QueryEditor(editor) = &tab.kind else {
            panic!("query editor");
        };
        assert_eq!(editor.pane_count(), 1);
        assert_eq!(editor.pane(second_pane).unwrap().text, "SELECT 2");
        assert_eq!(editor.layout, QueryPaneLayout::Leaf(second_pane));
        // 最后一屏关闭必须失败，标签页本身留给 ⌘W 处理。
        assert!(matches!(
            controller.dispatch(AppCommand::CloseQueryPane {
                tab_id,
                pane_id: second_pane,
            }),
            AppEvent::Failed(_)
        ));
        assert_eq!(
            controller
                .find_tab(tab_id)
                .map(|tab| matches!(tab.kind, TabKind::QueryEditor(_))),
            Some(true)
        );
    }
    /// 外键池命令必须走数据库任务路由；连接缺失时按列返回错误而不是整体失败。
    #[test]
    fn generation_reference_pool_command_is_routed() {
        let mut controller = AppController::new();
        let event = controller.dispatch(AppCommand::LoadGenerationReferencePools {
            connection_id: ConnectionId(404),
            references: vec![(
                "parent_id".to_string(),
                fluxdb_core::GenerationReference {
                    database: None,
                    schema: None,
                    table: "parent".into(),
                    column: "id".into(),
                    label: "parent.id".into(),
                },
            )],
        });
        let AppEvent::GenerationReferencePoolsLoaded { pools, .. } = event else {
            panic!("命令应被路由到外键池读取，实际 {event:?}");
        };
        assert_eq!(pools.len(), 1);
        assert!(pools[0].1.is_err(), "连接不存在时应返回该列的错误");
    }

    fn object_summary(name: &str, kind: ObjectKind) -> ObjectSummary {
        ObjectSummary {
            path: ObjectPath {
                connection_id: ConnectionId(7),
                database: Some("ihs".into()),
                schema: None,
                name: name.into(),
                kind,
            },
            rows: Some(1),
            size_bytes: Some(1024),
            modified_at: None,
            comment: Some("note".into()),
            stable: None,
        }
    }

    /// 表概览：同一父对象只开一个页签；加载态、只保留表、名称排序与本地搜索都要成立。
    #[test]
    fn object_list_tab_dedupes_filters_and_tracks_search() {
        let mut controller = AppController::new();
        let parent = ObjectPath {
            connection_id: ConnectionId(7),
            database: Some("ihs".into()),
            schema: None,
            name: "ihs".into(),
            kind: ObjectKind::Database,
        };

        let AppEvent::TabOpened(tab_id) =
            controller.dispatch(AppCommand::OpenObjectList(Some(parent.clone())))
        else {
            panic!("first open must create a tab");
        };
        let list = controller.object_list_state(tab_id).expect("list tab");
        assert!(list.loading);
        assert!(list.objects.is_empty());

        assert_eq!(
            controller.dispatch(AppCommand::OpenObjectList(Some(parent))),
            AppEvent::TabActivated(tab_id)
        );
        assert_eq!(
            controller
                .state()
                .tabs
                .iter()
                .filter(|tab| matches!(tab.kind, TabKind::ObjectList(_)))
                .count(),
            1
        );

        controller.dispatch(AppCommand::StartObjectListLoad(tab_id));
        controller.dispatch(AppCommand::FinishObjectListLoad {
            tab_id,
            result: Ok(vec![
                object_summary("zeta", ObjectKind::Table),
                object_summary("a_view", ObjectKind::View),
                object_summary("alpha", ObjectKind::Table),
            ]),
        });
        let list = controller.object_list_state(tab_id).expect("list tab");
        assert!(!list.loading);
        assert!(list.error.is_none());
        assert_eq!(
            list.objects
                .iter()
                .map(|object| object.path.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "zeta"]
        );

        controller.dispatch(AppCommand::SetObjectListSearch {
            tab_id,
            search: "alp".into(),
        });
        assert_eq!(
            controller.object_list_state(tab_id).map(|list| list.search.as_str()),
            Some("alp")
        );

        controller.dispatch(AppCommand::StartObjectListLoad(tab_id));
        controller.dispatch(AppCommand::FinishObjectListLoad {
            tab_id,
            result: Err(fluxdb_core::UserFacingError {
                title: "load failed".into(),
                message: "timeout".into(),
                detail: None,
                retryable: true,
            }),
        });
        let list = controller.object_list_state(tab_id).expect("list tab");
        assert!(!list.loading);
        assert_eq!(
            list.error.as_ref().map(|error| error.message.as_str()),
            Some("timeout")
        );
        assert_eq!(list.objects.len(), 2, "失败时保留上次成功的数据");
    }

    #[test]
    fn notebook_connection_persists_per_document() {
        let path = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-connection-{}",
            uuid::Uuid::new_v4()
        ));
        let storage = fluxdb_storage::FileStorage::new(path.clone());
        storage
            .save_settings(&fluxdb_core::Settings::default())
            .expect("settings");
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::OpenKnowledge);

        controller.dispatch(AppCommand::CreateKnowledgeDocument {
            kind: fluxdb_core::KnowledgeDocumentKind::Notebook,
            folder_id: None,
            title: Some("first".into()),
        });
        let first_id = controller
            .state()
            .knowledge
            .selected_id
            .clone()
            .expect("first draft");
        controller.dispatch(AppCommand::SetKnowledgeNotebookConnection {
            connection_id: Some(fluxdb_core::ConnectionId(7)),
        });
        controller.dispatch(AppCommand::SaveKnowledgeDocument { folder_id: None });

        controller.dispatch(AppCommand::CreateKnowledgeDocument {
            kind: fluxdb_core::KnowledgeDocumentKind::Notebook,
            folder_id: None,
            title: Some("second".into()),
        });
        let second_id = controller
            .state()
            .knowledge
            .selected_id
            .clone()
            .expect("second draft");
        controller.dispatch(AppCommand::SetKnowledgeNotebookConnection {
            connection_id: Some(fluxdb_core::ConnectionId(8)),
        });
        controller.dispatch(AppCommand::SaveKnowledgeDocument { folder_id: None });

        controller.dispatch(AppCommand::SelectKnowledgeDocument {
            id: first_id.clone(),
        });
        assert_eq!(
            controller.state().knowledge.notebook_connection_id,
            Some(fluxdb_core::ConnectionId(7))
        );
        controller.dispatch(AppCommand::SelectKnowledgeDocument {
            id: second_id.clone(),
        });
        assert_eq!(
            controller.state().knowledge.notebook_connection_id,
            Some(fluxdb_core::ConnectionId(8))
        );

        // 已落库文档切换连接立即持久化，不依赖正文保存。
        controller.dispatch(AppCommand::SetKnowledgeNotebookConnection {
            connection_id: Some(fluxdb_core::ConnectionId(9)),
        });
        let stored = storage
            .with_ai_connection(|conn| {
                fluxdb_storage::knowledge_store::load_document(conn, &second_id)
            })
            .expect("load")
            .expect("exists");
        assert_eq!(stored.connection_id, Some(fluxdb_core::ConnectionId(9)));
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn knowledge_new_draft_requires_manual_save_and_delete_removes_index() {
        let path = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-controller-{}",
            uuid::Uuid::new_v4()
        ));
        let storage = fluxdb_storage::FileStorage::new(path.clone());
        storage
            .save_settings(&fluxdb_core::Settings::default())
            .expect("settings");
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::OpenKnowledge);
        controller.dispatch(AppCommand::CreateKnowledgeFolder {
            parent_id: None,
            name: "notes".into(),
        });
        let folder_id = controller.state().knowledge.folders[0].id.clone();

        controller.dispatch(AppCommand::CreateKnowledgeDocument {
            kind: fluxdb_core::KnowledgeDocumentKind::Markdown,
            folder_id: Some(folder_id.clone()),
            title: None,
        });
        let draft_id = controller
            .state()
            .knowledge
            .selected_id
            .clone()
            .expect("draft id");
        assert!(controller.state().knowledge.is_new);
        assert!(controller.state().knowledge.dirty);
        assert!(controller.state().knowledge.documents.is_empty());
        let stored = storage
            .with_ai_connection(fluxdb_storage::knowledge_store::list_documents)
            .expect("list documents");
        assert!(stored.is_empty(), "新建草稿在保存前不落库");

        controller.dispatch(AppCommand::SetKnowledgeTitle {
            title: "手动保存".into(),
        });
        controller.dispatch(AppCommand::SetKnowledgeContent {
            content: "# hello".into(),
        });
        controller.dispatch(AppCommand::SaveKnowledgeDocument { folder_id: None });
        let knowledge = &controller.state().knowledge;
        assert!(!knowledge.is_new);
        assert!(!knowledge.dirty);
        assert_eq!(knowledge.documents.len(), 1);
        assert_eq!(knowledge.documents[0].id, draft_id);
        assert_eq!(knowledge.documents[0].folder_id.as_deref(), Some(folder_id.as_str()));
        let saved = storage
            .with_ai_connection(|conn| fluxdb_storage::knowledge_store::load_document(conn, &draft_id))
            .expect("load saved")
            .expect("saved document");
        assert_eq!(saved.folder_id.as_deref(), Some(folder_id.as_str()));

        controller.dispatch(AppCommand::CreateKnowledgeDocument {
            kind: fluxdb_core::KnowledgeDocumentKind::Markdown,
            folder_id: None,
            title: None,
        });
        let unsaved_id = controller
            .state()
            .knowledge
            .selected_id
            .clone()
            .expect("unsaved id");
        assert_ne!(unsaved_id, draft_id);
        assert!(controller.state().knowledge.is_new);
        assert_eq!(controller.state().knowledge.documents.len(), 1);
        controller.dispatch(AppCommand::DiscardKnowledgeDraft);
        assert!(controller.state().knowledge.document.is_none());
        assert_eq!(controller.state().knowledge.documents.len(), 1);

        controller.dispatch(AppCommand::DeleteKnowledgeDocument { id: draft_id });
        assert!(controller.state().knowledge.documents.is_empty());
        assert!(controller.state().knowledge.document.is_none());
        let (documents, sag_documents, sag_chunks) = storage
            .with_ai_connection(|conn| {
                let documents = fluxdb_storage::knowledge_store::list_documents(conn)?;
                let sag_documents: i64 = conn
                    .query_row("SELECT COUNT(*) FROM sag2_documents", [], |row| row.get(0))
                    .map_err(|error| {
                        fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
                    })?;
                let sag_chunks: i64 = conn
                    .query_row("SELECT COUNT(*) FROM sag2_chunks", [], |row| row.get(0))
                    .map_err(|error| {
                        fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
                    })?;
                Ok((documents, sag_documents, sag_chunks))
            })
            .expect("verify delete");
        assert!(documents.is_empty());
        assert_eq!(sag_documents, 0);
        assert_eq!(sag_chunks, 0);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn knowledge_builtin_manual_is_read_only_and_hidden_from_user_lists() {
        let path = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-builtin-{}",
            uuid::Uuid::new_v4()
        ));
        let storage = fluxdb_storage::FileStorage::new(path.clone());
        storage
            .save_settings(&fluxdb_core::Settings::default())
            .expect("settings");
        crate::ensure_bundled_manual(&storage, "0.1.24").expect("ensure manual");
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::OpenKnowledge);
        assert!(controller.state().knowledge.documents.is_empty());

        controller.dispatch(AppCommand::SelectKnowledgeDocument {
            id: fluxdb_core::BUILTIN_USER_GUIDE_ID.to_string(),
        });
        let original_title = controller.state().knowledge.draft_title.clone();
        let original_content = controller.state().knowledge.draft_content.clone();
        assert!(!original_content.is_empty());

        controller.dispatch(AppCommand::SetKnowledgeTitle {
            title: "改写".into(),
        });
        controller.dispatch(AppCommand::SetKnowledgeContent {
            content: "# 改写".into(),
        });
        assert_eq!(controller.state().knowledge.draft_title, original_title);
        assert_eq!(controller.state().knowledge.draft_content, original_content);
        assert!(!controller.state().knowledge.dirty);

        assert!(matches!(
            controller.dispatch(AppCommand::SaveKnowledgeDocument { folder_id: None }),
            AppEvent::Failed(_)
        ));
        assert!(matches!(
            controller.dispatch(AppCommand::ToggleKnowledgeFavorite {
                id: fluxdb_core::BUILTIN_USER_GUIDE_ID.to_string(),
            }),
            AppEvent::Failed(_)
        ));
        assert!(matches!(
            controller.dispatch(AppCommand::SetKnowledgeDocumentSag {
                id: fluxdb_core::BUILTIN_USER_GUIDE_ID.to_string(),
                enabled: false,
            }),
            AppEvent::Failed(_)
        ));
        assert!(matches!(
            controller.dispatch(AppCommand::DeleteKnowledgeDocument {
                id: fluxdb_core::BUILTIN_USER_GUIDE_ID.to_string(),
            }),
            AppEvent::Failed(_)
        ));
        assert!(matches!(
            controller.dispatch(AppCommand::MoveKnowledgeDocument {
                id: fluxdb_core::BUILTIN_USER_GUIDE_ID.to_string(),
                folder_id: None,
            }),
            AppEvent::Failed(_)
        ));
        let stored = storage
            .with_ai_connection(|conn| {
                fluxdb_storage::knowledge_store::load_document(
                    conn,
                    fluxdb_core::BUILTIN_USER_GUIDE_ID,
                )
            })
            .expect("load manual")
            .expect("manual still exists");
        assert_eq!(stored.content, original_content.as_ref());
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn knowledge_folder_actions_and_import_export_roundtrip() {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-folders-{}",
            uuid::Uuid::new_v4()
        ));
        let storage = fluxdb_storage::FileStorage::new(root.join("storage"));
        storage
            .save_settings(&fluxdb_core::Settings::default())
            .expect("settings");
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::OpenKnowledge);

        controller.dispatch(AppCommand::CreateKnowledgeFolder {
            parent_id: None,
            name: "parent".into(),
        });
        let parent_id = controller.state().knowledge.folders[0].id.clone();
        controller.dispatch(AppCommand::CreateKnowledgeFolder {
            parent_id: Some(parent_id.clone()),
            name: "child".into(),
        });
        let child_id = controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.name == "child")
            .expect("child folder")
            .id
            .clone();

        controller.dispatch(AppCommand::RenameKnowledgeFolder {
            id: parent_id.clone(),
            name: "renamed".into(),
        });
        assert_eq!(
            controller
                .state()
                .knowledge
                .folders
                .iter()
                .find(|folder| folder.id == parent_id)
                .map(|folder| folder.name.as_str()),
            Some("renamed")
        );
        assert!(matches!(
            controller.dispatch(AppCommand::MoveKnowledgeFolder {
                id: parent_id.clone(),
                parent_id: Some(child_id.clone()),
            }),
            AppEvent::Failed(_)
        ));
        assert!(matches!(
            controller.dispatch(AppCommand::MoveKnowledgeFolder {
                id: child_id.clone(),
                parent_id: None,
            }),
            AppEvent::KnowledgeChanged
        ));
        assert!(
            controller
                .state()
                .knowledge
                .folders
                .iter()
                .find(|folder| folder.id == child_id)
                .is_some_and(|folder| folder.parent_id.is_none())
        );

        let source = root.join("note.md");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::write(&source, "# imported").expect("write source");
        controller.dispatch(AppCommand::ImportKnowledgeDocuments {
            folder_id: Some(parent_id.clone()),
            paths: vec![source.display().to_string()],
        });
        let imported = controller.state().knowledge.documents.clone();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].title, "note");
        assert_eq!(imported[0].folder_id.as_deref(), Some(parent_id.as_str()));

        let archive_path = root.join("parent.zip");
        controller.dispatch(AppCommand::ExportKnowledgeFolder {
            folder_id: parent_id.clone(),
            path: archive_path.display().to_string(),
        });
        assert!(archive_path.is_file());
        controller.dispatch(AppCommand::DeleteKnowledgeFolder {
            id: parent_id,
        });
        assert!(controller.state().knowledge.documents.is_empty());
        let sag_documents: i64 = storage
            .with_ai_connection(|conn| {
                conn.query_row("SELECT COUNT(*) FROM sag2_documents", [], |row| row.get(0))
                    .map_err(|error| {
                        fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
                    })
            })
            .expect("sag documents");
        assert_eq!(sag_documents, 0);

        controller.dispatch(AppCommand::CreateKnowledgeFolder {
            parent_id: None,
            name: "target".into(),
        });
        let target_id = controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.name == "target")
            .expect("target folder")
            .id
            .clone();
        let import_root = root.join("import-root");
        std::fs::create_dir_all(import_root.join("sub")).expect("import dirs");
        std::fs::create_dir_all(import_root.join(".hidden")).expect("hidden dir");
        std::fs::write(import_root.join("Root.MD"), "# root").expect("write root");
        std::fs::write(import_root.join("ignored.txt"), "skip").expect("write txt");
        std::fs::write(import_root.join("data.json"), "{}").expect("write json");
        std::fs::write(import_root.join("archive.zip"), "not a zip").expect("write zip");
        std::fs::write(import_root.join("sub/Child.Markdown"), "# child")
            .expect("write child");
        std::fs::write(import_root.join("sub/skip.json"), "{}").expect("write nested json");
        std::fs::write(import_root.join(".hidden/secret.md"), "# secret")
            .expect("write hidden");
        controller.dispatch(AppCommand::ImportKnowledgeDocuments {
            folder_id: Some(target_id.clone()),
            paths: vec![
                import_root.display().to_string(),
                archive_path.display().to_string(),
            ],
        });
        let imported = controller.state().knowledge.documents.clone();
        assert_eq!(imported.len(), 2);
        let root_doc = imported
            .iter()
            .find(|document| document.title == "Root")
            .expect("root markdown");
        assert_eq!(root_doc.folder_id.as_deref(), Some(target_id.as_str()));
        let child_doc = imported
            .iter()
            .find(|document| document.title == "Child")
            .expect("child markdown");
        let sub_folder = controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.name == "sub")
            .expect("sub folder");
        assert_eq!(child_doc.folder_id.as_deref(), Some(sub_folder.id.as_str()));
        assert_eq!(sub_folder.parent_id.as_deref(), Some(target_id.as_str()));
        assert!(
            controller
                .state()
                .knowledge
                .folders
                .iter()
                .all(|folder| folder.name != ".hidden")
        );
        controller.dispatch(AppCommand::DeleteKnowledgeFolder { id: target_id });
        assert!(controller.state().knowledge.documents.is_empty());
        assert_eq!(controller.state().knowledge.folders.len(), 1);
        assert_eq!(controller.state().knowledge.folders[0].id, child_id);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn knowledge_import_task_reports_progress_and_honors_cancel() {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-import-task-{}",
            uuid::Uuid::new_v4()
        ));
        let storage = fluxdb_storage::FileStorage::new(root.join("storage"));
        storage
            .save_settings(&fluxdb_core::Settings::default())
            .expect("settings");
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::OpenKnowledge);

        let source = root.join("batch");
        std::fs::create_dir_all(source.join("nested")).expect("source dir");
        for ix in 0..90 {
            std::fs::write(source.join(format!("doc-{ix:02}.md")), format!("# doc {ix}"))
                .expect("write doc");
        }
        std::fs::write(source.join("nested/doc-nested.md"), "# nested").expect("nested doc");
        // 非法 UTF-8 文件读取失败后应被跳过，不中断其余导入。
        std::fs::write(source.join("zz-bad.md"), [0xff, 0xfe]).expect("write bad file");
        let paths = vec![source.display().to_string()];

        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut progress = Vec::new();
        let event = controller.dispatch_knowledge_import_task(
            None,
            paths.clone(),
            &cancel,
            &mut |update| {
                progress.push(update);
                if update.stage == fluxdb_core::KnowledgeImportStage::Importing
                    && update.processed >= 40
                {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
        );
        let AppEvent::KnowledgeImported(summary) = event else {
            panic!("expected import summary");
        };
        assert!(summary.canceled);
        assert_eq!(summary.imported, 40);
        assert_eq!(summary.failed, 0);
        assert_eq!(progress[0].stage, fluxdb_core::KnowledgeImportStage::Scanning);
        let processed: Vec<usize> = progress.iter().map(|update| update.processed).collect();
        assert!(processed.windows(2).all(|window| window[0] <= window[1]));
        assert_eq!(progress.last().map(|update| update.total), Some(92));
        assert!(
            progress
                .last()
                .is_some_and(|update| update.processed == 40)
        );
        let count_imported = |storage: &fluxdb_storage::FileStorage| {
            storage
                .with_ai_connection(|conn| {
                    Ok(fluxdb_storage::knowledge_store::list_documents(conn)?
                        .into_iter()
                        .filter(|document| document.title.starts_with("doc-"))
                        .count())
                })
                .expect("list documents")
        };
        assert_eq!(count_imported(&storage), 40);

        let no_cancel = std::sync::atomic::AtomicBool::new(false);
        let event = controller.dispatch_knowledge_import_task(
            None,
            paths,
            &no_cancel,
            &mut |_| {},
        );
        let AppEvent::KnowledgeImported(summary) = event else {
            panic!("expected import summary");
        };
        assert!(!summary.canceled);
        assert_eq!(summary.imported, 91);
        assert_eq!(summary.failed, 1);
        assert_eq!(count_imported(&storage), 131);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn knowledge_drag_move_reorders_documents_and_folders() {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-drag-{}",
            uuid::Uuid::new_v4()
        ));
        let storage = fluxdb_storage::FileStorage::new(root.clone());
        storage
            .save_settings(&fluxdb_core::Settings::default())
            .expect("settings");
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::OpenKnowledge);

        controller.dispatch(AppCommand::CreateKnowledgeFolder {
            parent_id: None,
            name: "a".into(),
        });
        let folder_a = controller.state().knowledge.folders[0].id.clone();
        controller.dispatch(AppCommand::CreateKnowledgeFolder {
            parent_id: None,
            name: "b".into(),
        });
        let folder_b = controller
            .state()
            .knowledge
            .folders
            .iter()
            .find(|folder| folder.name == "b")
            .expect("folder b")
            .id
            .clone();
        for title in ["doc-1", "doc-2"] {
            controller.dispatch(AppCommand::CreateKnowledgeDocument {
                kind: fluxdb_core::KnowledgeDocumentKind::Markdown,
                folder_id: None,
                title: Some(title.into()),
            });
            controller.dispatch(AppCommand::SaveKnowledgeDocument { folder_id: None });
        }
        let doc1 = controller
            .state()
            .knowledge
            .documents
            .iter()
            .find(|document| document.title == "doc-1")
            .expect("doc-1")
            .id
            .clone();
        let doc2 = controller
            .state()
            .knowledge
            .documents
            .iter()
            .find(|document| document.title == "doc-2")
            .expect("doc-2")
            .id
            .clone();

        let root_order = |controller: &AppController| {
            knowledge_tree_entries(
                &controller.state().knowledge.folders,
                &controller.state().knowledge.documents,
                None,
            )
            .into_iter()
            .map(|entry| entry.id().to_string())
            .collect::<Vec<_>>()
        };
        assert_eq!(
            root_order(&controller),
            vec![
                folder_a.clone(),
                folder_b.clone(),
                doc1.clone(),
                doc2.clone()
            ]
        );

        assert!(matches!(
            controller.dispatch(AppCommand::MoveKnowledgeNode {
                id: doc1.clone(),
                kind: KnowledgeNodeKind::Document,
                target_id: Some(folder_b.clone()),
                position: KnowledgeDropPosition::Before,
            }),
            AppEvent::KnowledgeChanged
        ));
        assert_eq!(
            root_order(&controller),
            vec![
                folder_a.clone(),
                doc1.clone(),
                folder_b.clone(),
                doc2.clone()
            ]
        );

        assert!(matches!(
            controller.dispatch(AppCommand::MoveKnowledgeNode {
                id: doc1.clone(),
                kind: KnowledgeNodeKind::Document,
                target_id: Some(folder_a.clone()),
                position: KnowledgeDropPosition::Inside,
            }),
            AppEvent::KnowledgeChanged
        ));
        assert_eq!(
            root_order(&controller),
            vec![folder_a.clone(), folder_b.clone(), doc2.clone()]
        );
        let in_a = |controller: &AppController| {
            knowledge_tree_entries(
                &controller.state().knowledge.folders,
                &controller.state().knowledge.documents,
                Some(folder_a.as_str()),
            )
            .into_iter()
            .map(|entry| entry.id().to_string())
            .collect::<Vec<_>>()
        };
        assert_eq!(in_a(&controller), vec![doc1.clone()]);

        assert!(matches!(
            controller.dispatch(AppCommand::MoveKnowledgeNode {
                id: folder_b.clone(),
                kind: KnowledgeNodeKind::Folder,
                target_id: Some(doc1.clone()),
                position: KnowledgeDropPosition::After,
            }),
            AppEvent::KnowledgeChanged
        ));
        assert_eq!(in_a(&controller), vec![doc1.clone(), folder_b.clone()]);
        assert!(matches!(
            controller.dispatch(AppCommand::MoveKnowledgeNode {
                id: folder_a.clone(),
                kind: KnowledgeNodeKind::Folder,
                target_id: Some(folder_b.clone()),
                position: KnowledgeDropPosition::Inside,
            }),
            AppEvent::Failed(_)
        ));

        let (folders, documents) = storage
            .with_ai_connection(|conn| {
                Ok::<_, fluxdb_core::Error>((
                    fluxdb_storage::knowledge_store::list_folders(conn)?,
                    fluxdb_storage::knowledge_store::list_documents(conn)?,
                ))
            })
            .expect("load knowledge");
        let saved_doc1 = documents
            .iter()
            .find(|document| document.id == doc1)
            .expect("doc-1 saved");
        assert_eq!(saved_doc1.folder_id.as_deref(), Some(folder_a.as_str()));
        assert_eq!(saved_doc1.sort_order, 0);
        let saved_doc2 = documents
            .iter()
            .find(|document| document.id == doc2)
            .expect("doc-2 saved");
        assert_eq!(saved_doc2.folder_id, None);
        assert_eq!(saved_doc2.sort_order, 1);
        let saved_folder_b = folders
            .iter()
            .find(|folder| folder.id == folder_b)
            .expect("folder b saved");
        assert_eq!(saved_folder_b.parent_id.as_deref(), Some(folder_a.as_str()));
        assert_eq!(saved_folder_b.sort_order, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn knowledge_sag_participation_toggle_updates_summaries_and_index() {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-sag-{}",
            uuid::Uuid::new_v4()
        ));
        let storage = fluxdb_storage::FileStorage::new(root.clone());
        storage
            .save_settings(&fluxdb_core::Settings::default())
            .expect("settings");
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::OpenKnowledge);
        controller.dispatch(AppCommand::CreateKnowledgeDocument {
            kind: fluxdb_core::KnowledgeDocumentKind::Markdown,
            folder_id: None,
            title: Some("SAG 开关".into()),
        });
        controller.dispatch(AppCommand::SetKnowledgeContent {
            content: "alpha beta 检索内容".into(),
        });
        controller.dispatch(AppCommand::SaveKnowledgeDocument { folder_id: None });
        let document_id = controller.state().knowledge.documents[0].id.clone();
        assert!(controller.state().knowledge.documents[0].sag_enabled);
        assert_eq!(controller.state().knowledge.sag_participating_documents().count(), 1);

        assert!(matches!(
            controller.dispatch(AppCommand::SetKnowledgeDocumentSag {
                id: document_id.clone(),
                enabled: false,
            }),
            AppEvent::KnowledgeChanged
        ));
        assert!(!controller.state().knowledge.documents[0].sag_enabled);
        assert_eq!(controller.state().knowledge.sag_participating_documents().count(), 0);
        let hits = storage
            .with_ai_connection(|conn| {
                fluxdb_storage::knowledge_store::search_documents(conn, "alpha", 10)
            })
            .expect("search");
        assert!(hits.is_empty());

        // 保存正文不会把已移出的文档自动加回索引。
        controller.dispatch(AppCommand::SetKnowledgeContent {
            content: "alpha gamma 检索内容".into(),
        });
        controller.dispatch(AppCommand::SaveKnowledgeDocument { folder_id: None });
        assert!(!controller.state().knowledge.documents[0].sag_enabled);
        let hits = storage
            .with_ai_connection(|conn| {
                fluxdb_storage::knowledge_store::search_documents(conn, "gamma", 10)
            })
            .expect("search");
        assert!(hits.is_empty());

        assert!(matches!(
            controller.dispatch(AppCommand::SetKnowledgeDocumentSag {
                id: document_id.clone(),
                enabled: true,
            }),
            AppEvent::KnowledgeChanged
        ));
        assert!(controller.state().knowledge.documents[0].sag_enabled);
        assert_eq!(controller.state().knowledge.sag_participating_documents().count(), 1);
        let hits = storage
            .with_ai_connection(|conn| {
                fluxdb_storage::knowledge_store::search_documents(conn, "gamma", 10)
            })
            .expect("search");
        assert_eq!(hits[0].document_id, document_id);
        let _ = std::fs::remove_dir_all(root);
    }
}
