// AI 语义层专项回归：审批、Stale、busy、取消/停止、只读连接与凭据边界。

/// 过期/陈旧页面动作只返回回执，不修改业务状态；页面仍可继续发布新版本并执行新动作。
#[gpui::test]
fn stale_and_expired_page_actions_leave_sql_editor_unchanged(cx: &mut TestAppContext) {
    use fluxdb_app::{
        ActionId, AppCommand, AppEvent, CandidateId, PageAction, PageRevision, ReceiptOutcome,
    };
    use fluxdb_core::{ConnectionId, DatabaseKind};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![connection_config(
        1,
        "stale sql",
        DatabaseKind::Postgres,
        5432,
    )]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenQueryEditorInDatabase {
        connection_id: ConnectionId(1),
        database: Some("app".into()),
        schema: None,
    }) else {
        panic!("query tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::SqlEditor);
    assert_eq!(page, fluxdb_app::PageId::new(format!("sql:{}", tab_id.0)));
    assert!(
        publication
            .candidate(&CandidateId("sql-editor/set_query_text".into()))
            .is_some(),
        "set_query_text must be exposed"
    );

    let stale = PageAction {
        action_id: ActionId("stale-sql-edit".into()),
        page: page.clone(),
        expected_revision: PageRevision(publication.revision.0 + 1),
        candidate_id: CandidateId("sql-editor/set_query_text".into()),
        args: serde_json::json!({ "text": "SELECT 99" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, stale);
    assert_eq!(receipt.outcome, ReceiptOutcome::Stale);
    assert_eq!(receipt.revision_after, Some(publication.revision));
    assert_eq!(query_text(&view, cx, tab_id), "");

    let expired_action_id = ActionId("expired-sql-edit".into());
    let expired = PageAction {
        action_id: expired_action_id.clone(),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("sql-editor/set_query_text".into()),
        args: serde_json::json!({ "text": "SELECT 77" }),
    };
    cx.update(|_, cx| {
        view.read(cx)
            .controller
            .ui_page_broker()
            .expire_action(&expired_action_id);
    });
    let receipt = apply_and_take_receipt(cx, &view, expired);
    assert_eq!(receipt.outcome, ReceiptOutcome::Cancelled);
    assert_eq!(query_text(&view, cx, tab_id), "");

    // 过期回执不破坏页面：同一 revision 的新 action_id 仍可正常写入。
    let (page, publication) = latest_page!(view, cx);
    let valid = PageAction {
        action_id: ActionId("fresh-sql-edit".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("sql-editor/set_query_text".into()),
        args: serde_json::json!({ "text": "SELECT 42" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, valid);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    assert_eq!(query_text(&view, cx, tab_id), "SELECT 42");
}

/// 发送中的 HTTP 页面发布 busy 且不暴露草稿/发送候选；取消按钮是唯一可用动作并终止请求。
#[gpui::test]
fn busy_http_request_blocks_draft_and_cancel_surface_action_stops_request(cx: &mut TestAppContext) {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use fluxdb_app::{
        ActionId, AppCommand, AppEvent, CandidateId, HttpMethod, PageAction, ReceiptOutcome,
        TabKind,
    };

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind slow http server");
    let address = listener.local_addr().expect("slow http addr");
    let (request_tx, request_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break raw.len(),
                Ok(read) => {
                    raw.extend_from_slice(&chunk[..read]);
                    if let Some(position) = raw.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        break position + 4;
                    }
                }
            }
        };
        let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_length {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => raw.extend_from_slice(&chunk[..read]),
            }
        }
        let _ = request_tx.send(String::from_utf8_lossy(&raw).to_string());
        // 保持连接等待取消，释放后才返回迟到的响应。
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\nlate",
        );
        let _ = stream.flush();
    });

    let mut controller = AppController::new();
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenHttpRequest) else {
        panic!("http tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let url = format!("http://{address}/slow");
    let (page, publication) = latest_page!(view, cx);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("http-slow-url".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: CandidateId("http-url-input/set_text".into()),
            args: serde_json::json!({ "text": url }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (page, publication) = latest_page!(view, cx);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("http-slow-headers".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: CandidateId("http-headers-input/set_text".into()),
            args: serde_json::json!({ "text": "X-Busy: 1" }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (page, publication) = latest_page!(view, cx);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("http-slow-draft".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: CandidateId("http-request/set_http_request_draft".into()),
            args: serde_json::json!({ "method": "POST", "body": "{\"busy\":true}" }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (page, publication) = latest_page!(view, cx);
    let send = publication
        .candidate(&CandidateId("http-actions/send_http_request".into()))
        .expect("send candidate before request");
    assert!(send.requires_approval);
    let send_action = PageAction {
        action_id: ActionId("http-slow-send".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: send.id.clone(),
        args: serde_json::json!({}),
    };
    let send_action_id = send_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(send_action, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.approve_pending_surface_approval(window, cx);
    });
    let receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&send_action_id)
        })
        .expect("send receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        let sending = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(
                    |tab| matches!(&tab.kind, TabKind::HttpRequest(request) if request.sending),
                )
        });
        if sending {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "等待 HTTP 发送进入发送中状态超时"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let raw_request = request_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("slow server received request");
    assert!(
        raw_request.starts_with("POST /slow HTTP/1.1\r\n"),
        "unexpected request line: {raw_request}"
    );

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert!(publication.snapshot.busy, "HTTP send must publish busy");
    assert_eq!(
        publication.snapshot.state["sending"],
        serde_json::json!(true)
    );
    assert!(
        publication
            .candidate(&CandidateId("http-request/set_http_request_draft".into()))
            .is_none(),
        "draft must be hidden while sending"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-actions/send_http_request".into()))
            .is_none(),
        "send must be hidden while sending"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-url-input/set_text".into()))
            .is_none(),
        "URL input must be disabled while sending"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-headers-input/set_text".into()))
            .is_none(),
        "headers input must be disabled while sending"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-cancel/press".into()))
            .is_some(),
        "cancel must be exposed while sending"
    );

    let busy_draft = PageAction {
        action_id: ActionId("http-busy-draft".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-request/set_http_request_draft".into()),
        args: serde_json::json!({ "method": "DELETE", "body": "changed" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, busy_draft);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|_, cx| {
        let request = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.clone()),
                _ => None,
            })
            .expect("http state");
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.url, url);
        assert!(
            request.headers.starts_with("X-Busy: 1\n"),
            "headers: {}",
            request.headers
        );
        assert_eq!(request.body, "{\"busy\":true}");
        assert!(request.sending);
    });

    let (page, publication) = latest_page!(view, cx);
    let cancel = publication
        .candidate(&CandidateId("http-cancel/press".into()))
        .expect("cancel candidate");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("http-cancel-send".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: cancel.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let request = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.clone()),
                _ => None,
            })
            .expect("http state");
        assert!(!request.sending);
        assert!(
            request.response.is_none(),
            "cancel must not attach a response"
        );
        let error = request.error.as_ref().expect("cancelled request error");
        assert_eq!(error.message, "Request cancelled");
        assert!(error.retryable);
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.body, "{\"busy\":true}");
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (_page, publication) = latest_page!(view, cx);
    assert!(!publication.snapshot.busy, "busy must clear after cancel");
    assert_eq!(
        publication.snapshot.state["sending"],
        serde_json::json!(false)
    );
    assert!(
        publication
            .candidate(&CandidateId("http-actions/send_http_request".into()))
            .is_some(),
        "send must return after cancel"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-cancel/press".into()))
            .is_none(),
        "cancel must hide after cancel"
    );

    let _ = release_tx.send(());
    server.join().expect("slow server thread");
    cx.background_executor
        .advance_clock(Duration::from_millis(64));
    cx.run_until_parked();
    cx.update(|_, cx| {
        let request = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.clone()),
                _ => None,
            })
            .expect("http state");
        assert!(!request.sending);
        assert!(
            request.response.is_none(),
            "late response after cancel must be ignored"
        );
    });
}

/// 只读连接不暴露服务器面板写候选；伪造写动作也会在路由层被拒绝且不打开确认框。
#[gpui::test]
fn read_only_redis_panel_exposes_no_write_candidates_and_rejects_forged_actions(
    cx: &mut TestAppContext,
) {
    use fluxdb_app::{
        ActionId, AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome, TabKind,
    };
    use fluxdb_core::{
        ACCESS_LEVEL_OPTION, ConnectionId, DEFAULT_PROD_ACCESS_LEVEL_ID, DatabaseKind, RedisClient,
        RedisServerActivity, RedisSlowLogEntry,
    };

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut config = connection_config(1, "redis read only", DatabaseKind::Redis, 6379);
    config.options.insert(
        ACCESS_LEVEL_OPTION.to_string(),
        DEFAULT_PROD_ACCESS_LEVEL_ID.to_string(),
    );
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![config]));
    let AppEvent::TabOpened(tab_id) =
        controller.dispatch(AppCommand::OpenRedisServerPanel(ConnectionId(1)))
    else {
        panic!("redis server panel tab");
    };
    controller.dispatch(AppCommand::FinishRedisServerPanelLoad {
        tab_id,
        result: Ok(RedisServerActivity {
            version: "7.2.4".into(),
            mode: "standalone".into(),
            role: "master".into(),
            current_client_id: "1".into(),
            clients: vec![
                RedisClient {
                    id: "1".into(),
                    addr: "127.0.0.1:50001".into(),
                    is_self: true,
                    ..RedisClient::default()
                },
                RedisClient {
                    id: "2".into(),
                    addr: "127.0.0.1:50002".into(),
                    user: "default".into(),
                    database: "0".into(),
                    command: "GET".into(),
                    ..RedisClient::default()
                },
            ],
            slowlog: vec![RedisSlowLogEntry {
                id: 7,
                command: "GET key".into(),
                duration_micros: 1500,
                ..RedisSlowLogEntry::default()
            }],
            ..RedisServerActivity::default()
        }),
    });

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::Redis);
    assert_eq!(publication.snapshot.state["read_only"], true);
    assert_eq!(publication.snapshot.state["loading"], false);

    let clients_tab = CandidateId(format!("redis-server-panel-tabs:{}:1/select", tab_id.0));
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("readonly-redis-clients".into()),
            page: page.clone(),
            expected_revision: publication.revision,
            candidate_id: clients_tab,
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["active_tab"], "clients");
    assert!(
        publication
            .candidate(&CandidateId(
                "redis-server-panel-client:2/kill_redis_server_client".into()
            ))
            .is_none(),
        "read-only connection must not expose client kill"
    );
    assert!(
        publication
            .candidate(&CandidateId(
                "redis-server-panel-client:1/kill_redis_server_client".into()
            ))
            .is_none(),
        "self client must not be killable"
    );
    assert!(
        publication.snapshot.state["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .any(|node| node["ref"] == "redis-server-panel-client:2"),
        "client row must still be projected without its write action"
    );

    let forged_kill = PageAction {
        action_id: ActionId("readonly-forged-kill".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("redis-server-panel-client:2/kill_redis_server_client".into()),
        args: serde_json::json!({ "client_id": "2" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, forged_kill);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|_, cx| {
        assert!(view.read(cx).redis_server_kill_confirm.is_none());
        let panel = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::RedisServerPanel(panel) => Some(panel.clone()),
                _ => None,
            })
            .expect("redis panel state");
        assert_eq!(panel.activity.as_ref().expect("activity").clients.len(), 2);
    });

    let slowlog_tab = CandidateId(format!("redis-server-panel-tabs:{}:2/select", tab_id.0));
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("readonly-redis-slowlog".into()),
            page: page.clone(),
            expected_revision: publication.revision,
            candidate_id: slowlog_tab,
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["active_tab"], "slowlog");
    assert!(
        publication
            .candidate(&CandidateId(
                "redis-server-panel-clear-slowlog/clear_redis_slowlog".into()
            ))
            .is_none(),
        "read-only connection must not expose slowlog clear"
    );
    let clear_node = publication.snapshot.state["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|node| node["ref"] == "redis-server-panel-clear-slowlog")
        .expect("clear slowlog node");
    assert_eq!(clear_node["state"]["enabled"], serde_json::json!(false));

    let forged_clear = PageAction {
        action_id: ActionId("readonly-forged-clear".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("redis-server-panel-clear-slowlog/clear_redis_slowlog".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, forged_clear);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|_, cx| {
        assert!(view.read(cx).redis_server_clear_confirm.is_none());
        let panel = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::RedisServerPanel(panel) => Some(panel.clone()),
                _ => None,
            })
            .expect("redis panel state");
        assert_eq!(panel.activity.as_ref().expect("activity").slowlog.len(), 1);
    });
}

/// 只读连接下 SQL 编辑器、Mongo/Redis 命令工作台和建表页隐藏写候选，伪造动作被拒绝。
#[gpui::test]
fn read_only_workbench_capabilities_hide_and_reject_write_actions(cx: &mut TestAppContext) {
    use fluxdb_app::{
        ActionId, AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome, TabKind,
    };
    use fluxdb_core::{ACCESS_LEVEL_OPTION, ConnectionId, DatabaseKind, DEFAULT_PROD_ACCESS_LEVEL_ID};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let read_only = |id, name, kind, port| {
        let mut config = connection_config(id, name, kind, port);
        config.options.insert(
            ACCESS_LEVEL_OPTION.to_string(),
            DEFAULT_PROD_ACCESS_LEVEL_ID.to_string(),
        );
        config
    };
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![
        read_only(1, "mysql read only", DatabaseKind::MySql, 3306),
        read_only(2, "mongo read only", DatabaseKind::MongoDb, 27017),
        read_only(3, "redis read only", DatabaseKind::Redis, 6379),
    ]));
    let AppEvent::TabOpened(sql_tab) = controller.dispatch(AppCommand::OpenQueryEditorInDatabase {
        connection_id: ConnectionId(1),
        database: Some("app".into()),
        schema: None,
    }) else {
        panic!("sql editor tab");
    };
    controller.dispatch(AppCommand::UpdateQueryText {
        tab_id: sql_tab,
        pane_id: match controller.state().tabs.iter().find(|tab| tab.id == sql_tab) {
            Some(tab) => match &tab.kind {
                TabKind::QueryEditor(editor) => editor.active().id,
                _ => panic!("sql editor state"),
            },
            None => panic!("sql editor tab state"),
        },
        text: "select 1".into(),
    });
    let AppEvent::TabOpened(mongo_tab) = controller.dispatch(AppCommand::OpenMongoWorkbench {
        connection_id: ConnectionId(2),
        database: "app".into(),
    }) else {
        panic!("mongo workbench tab");
    };
    let AppEvent::TabOpened(redis_tab) = controller.dispatch(AppCommand::OpenRedisWorkbench {
        connection_id: ConnectionId(3),
        database: 0,
    }) else {
        panic!("redis workbench tab");
    };
    let AppEvent::TabOpened(create_tab) = controller.dispatch(AppCommand::OpenCreateTable {
        connection_id: ConnectionId(1),
        database: Some("app".into()),
        schema: None,
    }) else {
        panic!("create table tab");
    };

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    for (tab_id, present_candidate, hidden_candidate, args) in [
        (
            sql_tab,
            "sql-editor/set_query_text",
            "sql-actions/run_query",
            serde_json::json!({}),
        ),
        (
            mongo_tab,
            "mongo-command/set_mongo_workbench_text",
            "mongo-command/run_mongo_workbench",
            serde_json::json!({}),
        ),
        (
            redis_tab,
            "redis-command/set_redis_command_text",
            "redis-command/run_redis_command",
            serde_json::json!({}),
        ),
        (
            create_tab,
            "create-table-options/set_create_table_option_field",
            "create-table-save/save_create_table",
            serde_json::json!({}),
        ),
    ] {
        view.update_in(cx, |app, _window, cx| {
            app.dispatch(AppCommand::ActivateTab(tab_id), cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let (page, publication) = latest_page!(view, cx);
        assert_eq!(publication.snapshot.state["read_only"], true);
        assert!(
            publication
                .candidate(&CandidateId(present_candidate.into()))
                .is_some(),
            "non-write capability {present_candidate} must remain exposed"
        );
        assert!(
            publication
                .candidate(&CandidateId(hidden_candidate.into()))
                .is_none(),
            "write capability {hidden_candidate} must be hidden for read-only connection"
        );
        let receipt = apply_and_take_receipt(
            cx,
            &view,
            PageAction {
                action_id: ActionId(format!("readonly-forged-{tab_id:?}")),
                page,
                expected_revision: publication.revision,
                candidate_id: CandidateId(hidden_candidate.into()),
                args,
            },
        );
        assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    }
}

/// 编辑已配置 Key 的模型时，明文 Key 仅存在于掩码输入框，不进入发布物快照或候选。
#[gpui::test]
fn settings_model_secret_never_enters_publication_snapshot_or_candidates(cx: &mut TestAppContext) {
    use fluxdb_app::{
        ActionId, AiModelSaveInput, AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome,
    };

    const SECRET: &str = "sk-boundary-secret-987654";

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    controller.set_ai_storage(storage.clone());
    let AppEvent::AiModelSaved { .. } =
        controller.dispatch(AppCommand::SaveAiModel(AiModelSaveInput {
            display_name: "Secret boundary model".into(),
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            endpoint: Some("https://models.invalid/v1".into()),
            enabled: true,
            api_key: Some(SECRET.into()),
            ..Default::default()
        }))
    else {
        panic!("save model");
    };
    assert!(matches!(
        controller.dispatch(AppCommand::OpenSettings),
        AppEvent::TabOpened(_) | AppEvent::TabActivated(_)
    ));

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::Settings);
    let models_section = publication
        .candidate(&CandidateId("settings-section:ai_models/select".into()))
        .expect("ai models section");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("settings-secret-ai-models".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: models_section.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (_page, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["active_section"], "ai_models");
    let serialized = serde_json::to_string(&publication).expect("publication json");
    assert!(
        !serialized.contains(SECRET),
        "stored model secret must not enter publication"
    );

    let edit = cx.debug_bounds("ai-model-edit").expect("model edit button");
    let window_bounds = cx.update(|window, _| window.bounds());
    let click_at = gpui::point(edit.left() + px(4.), edit.center().y);
    cx.simulate_click(click_at, Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert!(
            view.read(cx).ai_model_dialog.is_some(),
            "model edit dialog not opened after clicking {click_at:?} in {edit:?} (window {window_bounds:?})"
        );
        let dialog = view
            .read(cx)
            .ai_model_dialog
            .as_ref()
            .expect("model edit dialog");
        assert_eq!(
            dialog.inputs.api_key.read(cx).value().as_ref(),
            SECRET,
            "dialog prefills stored key into the masked input"
        );
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (_page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("ai-model-dialog/close".into()))
            .is_some(),
        "model dialog surface must be active"
    );
    let serialized = serde_json::to_string(&publication).expect("publication json");
    assert!(
        !serialized.contains(SECRET),
        "prefilled secret must not enter publication snapshot or candidates"
    );
    assert!(
        !serialized.contains("api_key"),
        "credential field must not be projected"
    );
}

/// HTTP 页面发布物不得携带 URL/请求头/正文中的凭据；secret 输入节点仍可被 set_text 编辑。
#[gpui::test]
fn http_surface_redacts_request_credentials_from_publication(cx: &mut TestAppContext) {
    use fluxdb_app::{ActionId, AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenHttpRequest) else {
        panic!("http tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    let (page, publication) = latest_page!(view, cx);
    let url_action = PageAction {
        action_id: ActionId("http-redact-url".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-url-input/set_text".into()),
        args: serde_json::json!({
            "text": "https://alice:url-secret@example.com/api?token=query-secret&page=2"
        }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, url_action).outcome,
        ReceiptOutcome::Ok
    );
    let (page, publication) = latest_page!(view, cx);
    let headers_action = PageAction {
        action_id: ActionId("http-redact-headers".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-headers-input/set_text".into()),
        args: serde_json::json!({
            "text": "Authorization: Bearer header-secret\nX-Trace: trace-1\nCookie: sid=cookie-secret"
        }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, headers_action).outcome,
        ReceiptOutcome::Ok
    );
    let (page, publication) = latest_page!(view, cx);
    let draft_action = PageAction {
        action_id: ActionId("http-redact-body".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-request/set_http_request_draft".into()),
        args: serde_json::json!({
            "method": "POST",
            "body": "{\"password\":\"body-secret\"}"
        }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, draft_action).outcome,
        ReceiptOutcome::Ok
    );

    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let (_page, publication) = latest_page!(view, cx);
    let serialized = serde_json::to_string(&publication).expect("publication json");
    for secret in [
        "url-secret",
        "query-secret",
        "header-secret",
        "cookie-secret",
        "body-secret",
    ] {
        assert!(
            !serialized.contains(secret),
            "HTTP publication leaked {secret}"
        );
    }
    assert!(
        publication
            .candidate(&CandidateId("http-url-input/set_text".into()))
            .is_some(),
        "secret URL input remains editable via set_text"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-headers-input/set_text".into()))
            .is_some(),
        "secret headers input remains editable via set_text"
    );
    assert_eq!(
        publication.snapshot.state["headers"],
        serde_json::json!("Authorization: [REDACTED]\nX-Trace: trace-1\nCookie: [REDACTED]")
    );
    assert_eq!(
        publication.snapshot.state["body"],
        serde_json::json!("[REDACTED]")
    );
    assert!(
        publication.snapshot.state["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://example.com/api?")),
        "URL must stay identifiable without credentials: {}",
        publication.snapshot.state["url"]
    );
    for id in ["http-url-input", "http-headers-input"] {
        let node = publication.snapshot.state["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|node| node["ref"] == id)
            .unwrap_or_else(|| panic!("node {id}"));
        assert!(
            node["value"].is_null(),
            "secret node {id} must not publish its value"
        );
        assert_eq!(node["secret"], true);
    }
    cx.update(|_, cx| {
        let request = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.clone()),
                _ => None,
            })
            .expect("http state");
        assert!(
            request.headers.contains("header-secret"),
            "redaction must only affect publication, not real request state"
        );
        assert_eq!(request.body, "{\"password\":\"body-secret\"}");
    });
}

/// WebSocket 页面发布物同样不得携带 URL/请求头凭据。
#[gpui::test]
fn websocket_surface_redacts_url_and_headers_from_publication(cx: &mut TestAppContext) {
    use fluxdb_app::{ActionId, AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    let AppEvent::TabOpened(_tab_id) = controller.dispatch(AppCommand::OpenWebSocket) else {
        panic!("websocket tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    let (page, publication) = latest_page!(view, cx);
    let url_action = PageAction {
        action_id: ActionId("ws-redact-url".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-url-input/set_text".into()),
        args: serde_json::json!({
            "text": "ws://alice:ws-url-secret@example.com/chat?token=ws-query-secret"
        }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, url_action).outcome,
        ReceiptOutcome::Ok
    );
    let (page, publication) = latest_page!(view, cx);
    let headers_action = PageAction {
        action_id: ActionId("ws-redact-headers".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-headers-input/set_text".into()),
        args: serde_json::json!({
            "text": "Authorization: Bearer ws-header-secret\nX-Trace: trace-2"
        }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, headers_action).outcome,
        ReceiptOutcome::Ok
    );
    let (page, publication) = latest_page!(view, cx);
    let message_action = PageAction {
        action_id: ActionId("ws-redact-message".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-message-input/set_text".into()),
        args: serde_json::json!({ "text": "token=ws-message-secret" }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, message_action).outcome,
        ReceiptOutcome::Ok
    );

    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let (_page, publication) = latest_page!(view, cx);
    let serialized = serde_json::to_string(&publication).expect("publication json");
    for secret in [
        "ws-url-secret",
        "ws-query-secret",
        "ws-header-secret",
        "ws-message-secret",
    ] {
        assert!(
            !serialized.contains(secret),
            "WebSocket publication leaked {secret}"
        );
    }
    assert_eq!(
        publication.snapshot.state["headers"],
        serde_json::json!("Authorization: [REDACTED]\nX-Trace: trace-2")
    );
    assert!(
        publication
            .candidate(&CandidateId("websocket-message-input/set_text".into()))
            .is_some(),
        "secret message input remains editable via set_text"
    );
    for id in [
        "websocket-url-input",
        "websocket-headers-input",
        "websocket-message-input",
    ] {
        let node = publication.snapshot.state["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|node| node["ref"] == id)
            .unwrap_or_else(|| panic!("node {id}"));
        assert!(
            node["value"].is_null(),
            "secret node {id} must not publish its value"
        );
        assert_eq!(node["secret"], true);
    }
}

/// 流式生成中点击停止：界面请求取消，回合以 Cancelled 落库，不再发起后续请求或工具动作。
#[gpui::test]
fn stopping_in_flight_ai_turn_persists_cancelled_terminal_without_follow_up(
    cx: &mut TestAppContext,
) {
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use fluxdb_app::{AiModelSaveInput, AppCommand, AppEvent, TabKind};
    use fluxdb_core::{DatabaseKind, Settings};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    storage
        .save_settings(&Settings {
            locale: "en".into(),
            ..Default::default()
        })
        .expect("settings");
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );

    fn read_request(stream: &mut TcpStream) -> Option<serde_json::Value> {
        stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return None,
                Ok(read) => {
                    raw.extend_from_slice(&chunk[..read]);
                    if let Some(position) = raw.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        break position + 4;
                    }
                }
            }
        };
        let head = String::from_utf8_lossy(&raw[..header_end]);
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_length {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return None,
                Ok(read) => raw.extend_from_slice(&chunk[..read]),
            }
        }
        serde_json::from_slice(&raw[header_end..]).ok()
    }

    fn write_chunked(stream: &mut TcpStream, payload: &[u8]) -> std::io::Result<()> {
        stream.write_all(format!("{:X}\r\n", payload.len()).as_bytes())?;
        stream.write_all(payload)?;
        stream.write_all(b"\r\n")?;
        stream.flush()
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock model");
    listener
        .set_nonblocking(true)
        .expect("nonblocking mock model");
    let address = listener.local_addr().expect("mock model address");
    let requests = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let server_requests = requests.clone();
    let server_stop = stop.clone();
    let server = std::thread::spawn(move || {
        while !server_stop.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let Some(request) = read_request(&mut stream) else {
                continue;
            };
            let follow_up = server_requests
                .lock()
                .map(|mut recorded| {
                    let follow_up = !recorded.is_empty();
                    recorded.push(request);
                    follow_up
                })
                .unwrap_or(true);
            if follow_up {
                // 取消失败时模型会走完工具调用并二次请求；立即收口以便断言失败而非挂起。
                let body = format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    serde_json::json!({
                        "id": "chatcmpl-ai-stop",
                        "object": "chat.completion.chunk",
                        "choices": [{"index": 0, "delta": {"content": "unexpected follow-up"}, "finish_reason": null}]
                    })
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                continue;
            }
            if stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .is_err()
            {
                continue;
            }
            let mut interrupted = false;
            for index in 0..60 {
                if server_stop.load(Ordering::Relaxed) {
                    interrupted = true;
                    break;
                }
                let frame = format!(
                    "data: {}\n\n",
                    serde_json::json!({
                        "id": "chatcmpl-ai-stop",
                        "object": "chat.completion.chunk",
                        "choices": [{
                            "index": 0,
                            "delta": {"content": format!("partial-{index} ")},
                            "finish_reason": null
                        }]
                    })
                );
                if write_chunked(&mut stream, frame.as_bytes()).is_err() {
                    interrupted = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            if interrupted {
                continue;
            }
            // 若取消未生效，模型继续请求本地只读工具，随后触发第二次模型请求。
            let tool_delta = serde_json::json!({
                "id": "chatcmpl-ai-stop",
                "object": "chat.completion.chunk",
                "choices": [{
                    "index": 0,
                    "delta": {
                        "role": "assistant",
                        "tool_calls": [{
                            "index": 0,
                            "id": "call-connections-list",
                            "type": "function",
                            "function": {"name": "connections_list", "arguments": "{}"}
                        }]
                    },
                    "finish_reason": null
                }]
            });
            let tool_finish = serde_json::json!({
                "id": "chatcmpl-ai-stop",
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
            });
            let tail = format!("data: {tool_delta}\n\ndata: {tool_finish}\n\ndata: [DONE]\n\n");
            let _ = write_chunked(&mut stream, tail.as_bytes());
            let _ = stream.write_all(b"0\r\n\r\n");
            let _ = stream.flush();
        }
    });

    let mut controller = AppController::new();
    controller.set_ai_storage(storage.clone());
    controller.dispatch(AppCommand::ReplaceConnections(vec![connection_config(
        1,
        "stop ai",
        DatabaseKind::Postgres,
        5432,
    )]));
    let AppEvent::AiModelSaved { id: model_id, .. } =
        controller.dispatch(AppCommand::SaveAiModel(AiModelSaveInput {
            display_name: "stop mock".into(),
            provider: "openai".into(),
            model: "mock-model".into(),
            endpoint: Some(format!("http://{address}/v1/chat/completions")),
            endpoint_is_full_url: true,
            enabled: true,
            egress: true,
            ..Default::default()
        }))
    else {
        panic!("save mock model");
    };
    let revision = controller.state().ai_runtime_revision;
    let event = controller.dispatch(AppCommand::SetAiDefaultModel {
        model_id: Some(model_id),
        expected_revision: revision,
    });
    assert!(
        matches!(event, AppEvent::AiDefaultModelsSaved { .. }),
        "{event:?}"
    );

    let (view, cx) = mount_app(cx, controller, storage.clone());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let ask_ai = cx.debug_bounds("ask-ai").expect("ask-ai button");
    cx.simulate_click(ask_ai.center(), Modifiers::default());
    let open_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let state = cx.update(|_, cx| {
            let app = view.read(cx);
            (
                app.ai_chat.open,
                app.ai_chat.loaded,
                app.ai_chat.loading,
                app.ai_chat._io.is_some(),
                app.ai_chat.error.clone(),
            )
        });
        if state.0 && state.1 && !state.2 && !state.3 && cx.debug_bounds("ai-chat-input").is_some()
        {
            break;
        }
        assert!(
            Instant::now() < open_deadline,
            "AI chat did not open: open={} loaded={} loading={} io={} error={:?}",
            state.0,
            state.1,
            state.2,
            state.3,
            state.4
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    cx.update(|window, cx| {
        view.update(cx, |app, cx| {
            app.ai_chat.input.update(cx, |input, cx| {
                input.set_value("Stream slowly", window, cx);
            });
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let send = cx.debug_bounds("ai-chat-send").expect("send button");
    cx.simulate_click(send.center(), Modifiers::default());

    let streaming_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let stop_visible = cx.debug_bounds("ai-chat-stop").is_some();
        let snapshot = cx.update(|_, cx| {
            let app = view.read(cx);
            let requests = requests.lock().map(|recorded| recorded.len()).unwrap_or(0);
            (
                app.ai_chat.running.is_some(),
                app.ai_chat.stream.revealed_text().to_string(),
                app.ai_chat.error.clone(),
                requests,
            )
        });
        if snapshot.0 && snapshot.3 >= 1 && snapshot.1.contains("partial-") && stop_visible {
            break;
        }
        assert!(
            Instant::now() < streaming_deadline,
            "AI stream did not start: running={} text={:?} error={:?} requests={} stop={}",
            snapshot.0,
            snapshot.1,
            snapshot.2,
            snapshot.3,
            stop_visible
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let stop_button = cx.debug_bounds("ai-chat-stop").expect("stop button");
    cx.simulate_click(stop_button.center(), Modifiers::default());
    let cancel_requested = cx.update(|_, cx| {
        let app = view.read(cx);
        app.ai_chat
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.is_cancelled())
    });
    assert!(
        cancel_requested,
        "clicking stop must request cancellation through the running job"
    );

    let terminal_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let snapshot = cx.update(|_, cx| {
            let app = view.read(cx);
            let state = app.controller.state();
            (
                app.ai_chat.running.is_some(),
                app.ai_chat.cancel.is_none(),
                state.ai_conversation.active_turn_id.clone(),
                state.ai_conversation.error.clone(),
            )
        });
        if !snapshot.0 && snapshot.1 && snapshot.2.is_none() {
            break;
        }
        assert!(
            Instant::now() < terminal_deadline,
            "cancelled turn did not reach terminal state: running={} cancel_cleared={} active={:?} error={:?}",
            snapshot.0,
            snapshot.1,
            snapshot.2,
            snapshot.3
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("ai-chat-stop").is_none(),
        "stop button must disappear after terminal state"
    );
    assert!(
        cx.debug_bounds("ai-chat-send").is_some(),
        "composer must return to idle send state"
    );
    let state = cx.update(|_, cx| {
        let app = view.read(cx);
        let state = app.controller.state();
        (
            state.ai_conversation.session_id.clone(),
            state.ai_conversation.error.clone(),
            state
                .tabs
                .iter()
                .any(|tab| matches!(tab.kind, TabKind::DataEditor(_))),
        )
    });
    assert_eq!(state.1, None, "stop must not surface an error");
    assert!(!state.2, "cancelled turn must not open any data tab");
    let session_id = state.0.expect("conversation session");
    assert_eq!(
        requests.lock().expect("recorded requests").len(),
        1,
        "cancelled turn must not start a follow-up model request"
    );

    // 留出短暂窗口确认没有迟到动作/二轮请求。
    let settle_until = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle_until {
        cx.background_executor
            .advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        std::thread::sleep(Duration::from_millis(5));
    }
    let recorded = requests.lock().expect("recorded requests").clone();
    assert_eq!(
        recorded.len(),
        1,
        "cancelled turn must not dispatch further model requests"
    );

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    let (turns, parts, calls) = storage
        .with_ai_connection(|conn| {
            let turns = fluxdb_storage::ai_platform::sessions::list_turns(conn, &session_id)?;
            let conversation =
                fluxdb_storage::ai_platform::conversation::load(conn, Some(&session_id))?;
            let turn_id = turns.last().map(|turn| turn.id.clone()).unwrap_or_default();
            let calls =
                fluxdb_storage::ai_platform::tool_calls::list_tool_calls_for_turn(conn, &turn_id)?;
            Ok((turns, conversation.parts, calls))
        })
        .expect("persisted conversation");
    let turn = turns.last().expect("turn");
    assert_eq!(
        turn.status,
        fluxdb_storage::ai_platform::sessions::TurnStatus::Cancelled
    );
    assert!(
        turn.finished_at_ms.is_some(),
        "cancelled turn must record terminal timestamp"
    );
    assert!(
        calls.is_empty(),
        "cancelled turn must not persist tool calls: {calls:?}"
    );
    let text_part = parts
        .iter()
        .find(|part| {
            part.kind == fluxdb_storage::ai_platform::sessions::PartKind::Text
                && part.status == fluxdb_storage::ai_platform::sessions::PartStatus::Interrupted
        })
        .expect("interrupted assistant text part");
    let payload: serde_json::Value =
        serde_json::from_str(&text_part.payload_json).expect("text payload");
    let text = payload["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("partial-"),
        "cancelled turn must keep already-streamed text: {text:?}"
    );
}

/// 只读 MySQL 服务器面板：会话与状态页都不暴露写候选，伪造终止/维护动作被拒绝且面板状态不变。
#[gpui::test]
fn read_only_sql_server_panel_omits_write_candidates_and_rejects_forged_actions(
    cx: &mut TestAppContext,
) {
    use fluxdb_app::{
        ActionId, AppCommand, AppEvent, CandidateId, PageAction, PageKind, ReceiptOutcome,
        ServerPanelTab, TabKind,
    };
    use fluxdb_core::{
        ACCESS_LEVEL_OPTION, ConnectionId, DEFAULT_PROD_ACCESS_LEVEL_ID, DatabaseKind,
        ServerActivity, ServerMetric, ServerSession, ServerStatus,
    };

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut config = connection_config(1, "mysql read only", DatabaseKind::MySql, 3306);
    config.options.insert(
        ACCESS_LEVEL_OPTION.to_string(),
        DEFAULT_PROD_ACCESS_LEVEL_ID.to_string(),
    );
    let activity = ServerActivity {
        version: "8.0.36".into(),
        current_user: "app@localhost".into(),
        sessions: vec![
            ServerSession {
                id: "11".into(),
                user: "app".into(),
                host: "127.0.0.1:50001".into(),
                database: "app".into(),
                command: "Sleep".into(),
                elapsed_secs: 12,
                wait_event: String::new(),
                sql: String::new(),
                is_self: true,
            },
            ServerSession {
                id: "22".into(),
                user: "other".into(),
                host: "10.0.0.8:50002".into(),
                database: "app".into(),
                command: "Query".into(),
                elapsed_secs: 30,
                wait_event: "updating".into(),
                sql: "update orders set status = 'paid' where id = 1".into(),
                is_self: false,
            },
        ],
        locks: Vec::new(),
        locks_error: None,
        status: ServerStatus {
            uptime_secs: Some(3600),
            metrics: vec![ServerMetric {
                key: "Threads_connected".into(),
                value: "2".into(),
                warning: false,
            }],
        },
        status_error: None,
    };
    let expected_activity = activity.clone();
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![config]));
    let AppEvent::TabOpened(tab_id) =
        controller.dispatch(AppCommand::OpenServerPanel(ConnectionId(1)))
    else {
        panic!("server panel tab");
    };
    controller.dispatch(AppCommand::FinishServerPanelLoad {
        tab_id,
        result: Ok(activity),
    });

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("server-panel-read-only").is_some(),
        "read-only badge must render"
    );
    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, PageKind::Other);
    assert_eq!(publication.snapshot.state["read_only"], true);
    assert_eq!(publication.snapshot.state["loading"], false);
    assert_eq!(publication.snapshot.state["active_tab"], "sessions");

    let select_session = CandidateId("server-panel-session:22/select".into());
    assert!(
        publication.candidate(&select_session).is_some(),
        "non-self session selection must remain readable"
    );
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("readonly-mysql-select-session".into()),
            page: page.clone(),
            expected_revision: publication.revision,
            candidate_id: select_session,
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["selected_session"], "22");
    assert!(
        publication
            .candidate(&CandidateId(
                "server-panel-session-actions:22/kill_server_session".into()
            ))
            .is_none(),
        "read-only connection must not expose kill session"
    );
    assert!(
        publication
            .candidate(&CandidateId(
                "server-panel-session-actions:22/cancel_server_query".into()
            ))
            .is_none(),
        "read-only connection must not expose cancel query"
    );
    assert!(
        publication.snapshot.state["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .any(|node| node["ref"] == "server-panel-session:22"),
        "session row must still be projected without its write actions"
    );

    let forged_kill = PageAction {
        action_id: ActionId("readonly-mysql-forged-kill".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("server-panel-session-actions:22/kill_server_session".into()),
        args: serde_json::json!({ "session_id": "22" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, forged_kill);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("server-panel-kill-modal").is_none(),
        "forged kill must not open confirmation"
    );
    let panel_snapshot = cx.update(|_, cx| {
        let app = view.read(cx);
        let panel = app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::ServerPanel(panel) => Some(panel.clone()),
                _ => None,
            })
            .expect("server panel state");
        (
            app.server_kill_confirm.is_none(),
            app.server_maintenance_confirm.is_none(),
            panel,
        )
    });
    assert!(panel_snapshot.0, "forged kill must not create confirmation");
    assert!(panel_snapshot.1);
    assert_eq!(panel_snapshot.2.selected_session.as_deref(), Some("22"));
    assert_eq!(panel_snapshot.2.activity, Some(expected_activity.clone()));

    let status_tab = CandidateId(format!("server-panel-tabs:{}:2/select", tab_id.0));
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: ActionId("readonly-mysql-status-tab".into()),
            page: page.clone(),
            expected_revision: publication.revision,
            candidate_id: status_tab,
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, PageKind::Other);
    assert_eq!(publication.snapshot.state["active_tab"], "status");
    assert_eq!(publication.snapshot.state["read_only"], true);
    for action in ["analyze", "optimize"] {
        assert!(
            publication
                .candidate(&CandidateId(format!(
                    "server-panel-maintenance-{action}/run_server_maintenance"
                )))
                .is_none(),
            "read-only connection must not expose maintenance {action}"
        );
        let node = publication.snapshot.state["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|node| node["ref"] == format!("server-panel-maintenance-{action}"))
            .unwrap_or_else(|| panic!("maintenance node {action}"));
        assert_eq!(
            node["state"]["enabled"],
            serde_json::json!(false),
            "read-only maintenance {action} must be disabled"
        );
    }

    let forged_maintenance = PageAction {
        action_id: ActionId("readonly-mysql-forged-maintenance".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("server-panel-maintenance-analyze/run_server_maintenance".into()),
        args: serde_json::json!({ "action": "analyze" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, forged_maintenance);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("server-panel-maintenance-modal").is_none(),
        "forged maintenance must not open confirmation"
    );
    let panel_snapshot = cx.update(|_, cx| {
        let app = view.read(cx);
        let panel = app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::ServerPanel(panel) => Some(panel.clone()),
                _ => None,
            })
            .expect("server panel state");
        (
            app.server_kill_confirm.is_none(),
            app.server_maintenance_confirm.is_none(),
            panel,
        )
    });
    assert!(panel_snapshot.0);
    assert!(
        panel_snapshot.1,
        "forged maintenance must not create confirmation"
    );
    assert_eq!(panel_snapshot.2.active_tab, ServerPanelTab::Status);
    assert_eq!(panel_snapshot.2.activity, Some(expected_activity));
}

/// 待审批动作等待期间过期：弹框在下一帧清理时必须留下终态取消回执，且不得执行动作。
#[gpui::test]
fn pending_surface_approval_expiry_is_terminal_without_execution(cx: &mut TestAppContext) {
    use fluxdb_app::{ActionId, AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome};
    use fluxdb_core::{ConnectionId, DatabaseKind};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![connection_config(
        1,
        "approval expiry sql",
        DatabaseKind::Postgres,
        5432,
    )]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenQueryEditorInDatabase {
        connection_id: ConnectionId(1),
        database: Some("app".into()),
        schema: None,
    }) else {
        panic!("query tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let candidate_id = CandidateId("sql-editor/set_query_text".into());

    let (page, publication) = latest_page!(view, cx);
    let expired_id = ActionId("approval-expired".into());
    let expired_action = view.update_in(cx, |app, _window, _cx| {
        app.ai_chat
            .surface_bindings
            .get_mut(&candidate_id)
            .expect("set_query_text binding")
            .requires_approval = true;
        PageAction {
            action_id: expired_id.clone(),
            page: page.clone(),
            expected_revision: publication.revision,
            candidate_id: candidate_id.clone(),
            args: serde_json::json!({ "text": "SELECT 1984" }),
        }
    });
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(expired_action, window, cx);
    });
    assert!(
        cx.update(|_, cx| view
            .read(cx)
            .controller
            .ui_page_broker()
            .take_receipt(&expired_id))
            .is_none(),
        "pending approval must not complete before a decision"
    );
    assert!(cx.update(|_, cx| view.read(cx).pending_surface_approval.is_some()));
    assert_eq!(query_text(&view, cx, tab_id), "");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    cx.debug_bounds("page-approval-approve")
        .expect("approval modal must render while pending");

    // 等待期间动作过期：下一帧渲染会关闭弹框，但必须先产生终态取消回执。
    cx.update(|_, cx| {
        view.read(cx)
            .controller
            .ui_page_broker()
            .expire_action(&expired_id);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).pending_surface_approval.is_none()));
    assert_eq!(query_text(&view, cx, tab_id), "");
    assert!(
        cx.debug_bounds("page-approval-approve").is_none(),
        "expired approval must close the modal"
    );
    let receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&expired_id)
        })
        .expect("expired pending approval must complete a terminal receipt before dismissal");
    assert_eq!(receipt.outcome, ReceiptOutcome::Cancelled);
    assert_eq!(receipt.detail, "This page action expired or was cancelled.");
    assert_eq!(receipt.revision_after, None);
    assert_eq!(receipt.page_after, None);
}

/// 待审批动作等待期间用户取消：关闭审批卡只产生终态拒绝回执，不执行动作。
#[gpui::test]
fn pending_surface_approval_cancel_is_terminal_without_execution(cx: &mut TestAppContext) {
    use fluxdb_app::{ActionId, AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome};
    use fluxdb_core::{ConnectionId, DatabaseKind};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![connection_config(
        1,
        "approval cancel sql",
        DatabaseKind::Postgres,
        5432,
    )]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenQueryEditorInDatabase {
        connection_id: ConnectionId(1),
        database: Some("app".into()),
        schema: None,
    }) else {
        panic!("query tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let candidate_id = CandidateId("sql-editor/set_query_text".into());

    // 等待期间用户取消：关闭审批卡同样只产生终态拒绝回执，不执行动作。
    let (page, publication) = latest_page!(view, cx);
    let cancelled_id = ActionId("approval-cancelled".into());
    let cancelled_action = view.update_in(cx, |app, _window, _cx| {
        app.ai_chat
            .surface_bindings
            .get_mut(&candidate_id)
            .expect("set_query_text binding")
            .requires_approval = true;
        PageAction {
            action_id: cancelled_id.clone(),
            page: page.clone(),
            expected_revision: publication.revision,
            candidate_id: candidate_id.clone(),
            args: serde_json::json!({ "text": "SELECT 2025" }),
        }
    });
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(cancelled_action, window, cx);
    });
    assert!(
        cx.update(|_, cx| view
            .read(cx)
            .controller
            .ui_page_broker()
            .take_receipt(&cancelled_id))
            .is_none()
    );
    assert!(cx.update(|_, cx| view.read(cx).pending_surface_approval.is_some()));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let cancel = cx
        .debug_bounds("page-approval-reject")
        .expect("reject button");
    cx.simulate_click(cancel.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).pending_surface_approval.is_none()));
    let receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&cancelled_id)
        })
        .expect("cancelled approval must complete a terminal receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
    assert!(!receipt.detail.is_empty());
    assert_eq!(receipt.revision_after, None);
    assert_eq!(receipt.page_after, None);
    assert_eq!(query_text(&view, cx, tab_id), "");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("page-approval-approve").is_none());
}
