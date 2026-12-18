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
}
