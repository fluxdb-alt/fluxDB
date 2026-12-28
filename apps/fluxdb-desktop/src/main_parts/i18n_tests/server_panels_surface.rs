// Redis / MongoDB 服务器面板语义投影：分区切换与危险动作进入发布物，写动作需审批。

use fluxdb_app::{AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome, TabKind};
use fluxdb_core::{
    ConnectionConfig, ConnectionId, DatabaseKind, DatabaseUserIdentity, Endpoint, MongoOperation,
    MongoServerActivity, RedisClient, RedisServerActivity, RedisSlowLogEntry,
};

fn connection_config(id: u64, name: &str, kind: DatabaseKind, port: u16) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId(id),
        name: name.into(),
        kind,
        endpoint: Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port,
            database: Some("app".into()),
        },
        options: Default::default(),
        redis_profile: None,
        mysql_profile: None,
        postgres_profile: None,
        dameng_profile: None,
        sqlserver_profile: None,
        mongo_profile: None,
        oracle_profile: None,
    }
}

fn mount_app(
    cx: &mut TestAppContext,
    controller: AppController,
    storage: FileStorage,
) -> (gpui::Entity<NavicatMain>, &mut gpui::VisualTestContext) {
    // 测试用隔离 profile 没有手册同步记录；预置本地手册与版本，避免首帧触发联网拉取。
    let version = env!("CARGO_PKG_VERSION");
    fluxdb_app::ensure_bundled_manual(&storage, version).expect("bundled manual");
    let conn = storage.open_ai_connection().expect("ai connection");
    fluxdb_storage::knowledge_store::set_builtin_manual_version(&conn, version)
        .expect("manual version");
    fluxdb_storage::knowledge_store::set_builtin_manual_images_version(&conn, version)
        .expect("manual images version");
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
    cx.simulate_resize(gpui::size(gpui::px(1280.), gpui::px(800.)));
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
    (view, cx)
}

fn apply_and_take_receipt(
    cx: &mut gpui::VisualTestContext,
    view: &gpui::Entity<NavicatMain>,
    page_action: PageAction,
) -> fluxdb_app::PageReceipt {
    let action_id = page_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(page_action, window, cx);
    });
    cx.update(|_, cx| {
        view.read(cx)
            .controller
            .ui_page_broker()
            .take_receipt(&action_id)
    })
    .expect("receipt")
}

/// 投影页码：后续断言需要拿到当前页面发布物。
macro_rules! latest_page {
    ($view:expr, $cx:expr) => {{
        $view.update_in($cx, |app, _window, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            (page, publication)
        })
    }};
}

#[gpui::test]
fn redis_server_panel_surface_exposes_clients_and_approval(cx: &mut TestAppContext) {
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
        "redis server",
        DatabaseKind::Redis,
        6379,
    )]));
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
            uptime_secs: Some(120),
            connected_clients: 2,
            used_memory_bytes: 1024,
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

    let clients_tab = CandidateId(format!("redis-server-panel-tabs:{}:1/select", tab_id.0));
    let (page, publication) = latest_page!(view, cx);
    assert!(
        publication.candidate(&clients_tab).is_some(),
        "redis panel tabs must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("redis-server-panel-refresh/press".into()))
            .is_some(),
        "redis panel refresh must be exposed"
    );
    let switch = PageAction {
        action_id: fluxdb_app::ActionId("redis-switch-clients".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: clients_tab,
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, switch);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (_page, publication) = latest_page!(view, cx);
    let kill = publication
        .candidate(&CandidateId(
            "redis-server-panel-client:2/kill_redis_server_client".into(),
        ))
        .expect("other client kill must be exposed");
    assert!(kill.requires_approval);
    assert_eq!(kill.effect, fluxdb_app::CandidateEffect::Mutating);
    assert!(
        publication
            .candidate(&CandidateId(
                "redis-server-panel-client:1/kill_redis_server_client".into()
            ))
            .is_none(),
        "self client must not be killable"
    );
    cx.update(|_, cx| {
        let state = view.read(cx).controller.state();
        let tab = state.tabs.iter().find(|tab| tab.id == tab_id).expect("tab");
        match &tab.kind {
            TabKind::RedisServerPanel(panel) => {
                assert_eq!(panel.active_tab, fluxdb_app::RedisServerTab::Clients);
            }
            _ => panic!("redis server panel tab expected"),
        }
    });
}

#[gpui::test]
fn mongo_server_panel_surface_exposes_operations_and_filter(cx: &mut TestAppContext) {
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
        2,
        "mongo server",
        DatabaseKind::MongoDb,
        27017,
    )]));
    let AppEvent::TabOpened(tab_id) =
        controller.dispatch(AppCommand::OpenMongoServerPanel(ConnectionId(2)))
    else {
        panic!("mongo server panel tab");
    };
    controller.dispatch(AppCommand::FinishMongoServerPanelLoad {
        tab_id,
        result: Ok(MongoServerActivity {
            version: "7.0.5".into(),
            connections_current: 3,
            operations: vec![
                MongoOperation {
                    opid: "42".into(),
                    op: "query".into(),
                    namespace: "app.orders".into(),
                    description: "find".into(),
                    secs_running: 5,
                    ..MongoOperation::default()
                },
                MongoOperation {
                    opid: "43".into(),
                    op: "getmore".into(),
                    namespace: "app.orders".into(),
                    description: "getmore".into(),
                    secs_running: 0,
                    ..MongoOperation::default()
                },
            ],
            ..MongoServerActivity::default()
        }),
    });

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let operations_tab = CandidateId(format!("mongo-server-panel-tabs:{}:1/select", tab_id.0));
    let (page, publication) = latest_page!(view, cx);
    assert!(
        publication.candidate(&operations_tab).is_some(),
        "mongo panel tabs must be exposed"
    );
    let switch = PageAction {
        action_id: fluxdb_app::ActionId("mongo-switch-operations".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: operations_tab,
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, switch);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (page, publication) = latest_page!(view, cx);
    let kill = publication
        .candidate(&CandidateId(
            "mongo-server-panel-operation:42/kill_mongo_operation".into(),
        ))
        .expect("operation kill must be exposed");
    assert!(kill.requires_approval);
    assert_eq!(kill.effect, fluxdb_app::CandidateEffect::Mutating);
    let only_slow = publication
        .candidate(&CandidateId("mongo-server-panel-only-slow/toggle".into()))
        .expect("only slow toggle must be exposed");
    let filter = PageAction {
        action_id: fluxdb_app::ActionId("mongo-only-slow".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: only_slow.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, filter);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (_page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId(
                "mongo-server-panel-operation:42/kill_mongo_operation".into()
            ))
            .is_some(),
        "slow operation stays visible"
    );
    assert!(
        publication
            .candidate(&CandidateId(
                "mongo-server-panel-operation:43/kill_mongo_operation".into()
            ))
            .is_none(),
        "fast operation hidden by slow filter"
    );
    cx.update(|_, cx| {
        let state = view.read(cx).controller.state();
        let tab = state.tabs.iter().find(|tab| tab.id == tab_id).expect("tab");
        match &tab.kind {
            TabKind::MongoServerPanel(panel) => {
                assert!(panel.only_slow);
                assert_eq!(panel.active_tab, fluxdb_app::MongoServerTab::Operations);
            }
            _ => panic!("mongo server panel tab expected"),
        }
    });
}

#[gpui::test]
fn redis_pubsub_surface_exposes_channels_and_publish_approval(cx: &mut TestAppContext) {
    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let config = connection_config(3, "redis pubsub", DatabaseKind::Redis, 6379);
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![config.clone()]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenRedisPubSub {
        connection_id: ConnectionId(3),
        database: 0,
    }) else {
        panic!("redis pubsub tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.update_in(cx, |app, _window, cx| {
        let (back_tx, back_rx) = std::sync::mpsc::channel();
        app.pubsub_sessions.insert(
            tab_id,
            crate::PubSubSessionModel {
                session: std::sync::Arc::new(std::sync::Mutex::new(None)),
                commands: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                config,
                database: 0,
                back_rx,
                back_tx,
                subscribed: vec!["events".into()],
                messages: vec![crate::PubSubMessageView {
                    pattern: None,
                    channel: "events".into(),
                    payload: "hello".into(),
                    received_at: 1,
                }],
                last_publish_count: -1,
                connected: true,
                connecting: false,
                error: None,
                message_page: 0,
                message_page_size: 50,
                subscribe_input: String::new(),
                publish_channel: "events".into(),
                publish_message: "hello".into(),
                subscribe_input_entity: None,
                subscribe_input_sub: None,
                publish_channel_input_entity: None,
                publish_channel_input_sub: None,
                publish_message_input_entity: None,
                publish_message_input_sub: None,
            },
        );
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (page, publication) = latest_page!(view, cx);
    let publish = publication
        .candidate(&CandidateId("pubsub-publish/publish_pubsub_message".into()))
        .expect("publish must be exposed");
    assert!(publish.requires_approval);
    assert_eq!(publish.effect, fluxdb_app::CandidateEffect::Mutating);
    assert!(
        publication
            .candidate(&CandidateId("pubsub-subscribed:0/select".into()))
            .is_some(),
        "subscribed channel must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("pubsub-subscribe-input/set_text".into()))
            .is_some(),
        "subscribe input must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("pubsub-clear-messages/press".into()))
            .is_some(),
        "clear messages must be exposed"
    );
    let clear_messages = PageAction {
        action_id: fluxdb_app::ActionId("pubsub-clear".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("pubsub-clear-messages/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, clear_messages);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|_, cx| {
        let model = view.read(cx).pubsub_sessions.get(&tab_id).expect("session");
        assert_eq!(model.messages.len(), 1);
    });

    let unsubscribe = PageAction {
        action_id: fluxdb_app::ActionId("pubsub-unsubscribe".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("pubsub-subscribed:0/select".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, unsubscribe);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let model = view.read(cx).pubsub_sessions.get(&tab_id).expect("session");
        assert_eq!(model.commands.lock().expect("commands").len(), 1);
    });

    let (page, publication) = latest_page!(view, cx);
    let publish_action = PageAction {
        action_id: fluxdb_app::ActionId("pubsub-publish".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("pubsub-publish/publish_pubsub_message".into()),
        args: serde_json::json!({ "channel": "events", "message": "hello" }),
    };
    let action_id = publish_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(publish_action, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.approve_pending_surface_approval(window, cx);
    });
    let receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&action_id)
        })
        .expect("publish receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let model = view.read(cx).pubsub_sessions.get(&tab_id).expect("session");
        assert!(model.publish_message.is_empty());
        assert_eq!(model.commands.lock().expect("commands").len(), 2);
    });

    let (page, publication) = latest_page!(view, cx);
    let set_subscribe = PageAction {
        action_id: fluxdb_app::ActionId("pubsub-subscribe-text".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("pubsub-subscribe-input/set_text".into()),
        args: serde_json::json!({ "text": "orders" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, set_subscribe);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let model = view.read(cx).pubsub_sessions.get(&tab_id).expect("session");
        assert_eq!(model.subscribe_input, "orders");
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    let subscribe = publication
        .candidate(&CandidateId("pubsub-subscribe/press".into()))
        .expect("subscribe button must be exposed after input");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("pubsub-subscribe".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: subscribe.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let model = view.read(cx).pubsub_sessions.get(&tab_id).expect("session");
        assert!(model.subscribe_input.is_empty());
        let commands = model.commands.lock().expect("commands");
        assert_eq!(commands.len(), 3);
        assert!(matches!(
            commands.last(),
            Some(crate::PubSubCommand::Subscribe(channel)) if channel == "orders"
        ));
    });
}

// WebSocket 工作台：草稿写入、连接/发送需审批，发送命令经会话通道下发并可清空/断开。
#[gpui::test]
fn websocket_surface_exposes_connect_send_and_clear(cx: &mut TestAppContext) {
    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenWebSocket) else {
        panic!("websocket tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);

    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::HttpPanel);
    assert!(
        publication
            .candidate(&CandidateId("websocket-url-input/set_text".into()))
            .is_some(),
        "url input must expose shared set_text"
    );
    assert!(
        publication
            .candidate(&CandidateId("websocket-headers-input/set_text".into()))
            .is_some(),
        "headers textarea must expose shared set_text"
    );
    assert!(
        publication
            .candidate(&CandidateId("websocket-message-input/set_text".into()))
            .is_some(),
        "message input must expose shared set_text"
    );
    assert!(
        publication
            .candidate(&CandidateId("websocket-connect/connect_websocket".into()))
            .is_none(),
        "connect must wait for a draft URL"
    );

    let url_action = PageAction {
        action_id: fluxdb_app::ActionId("ws-url".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-url-input/set_text".into()),
        args: serde_json::json!({ "text": "ws://127.0.0.1:9/chat" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, url_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (page, publication) = latest_page!(view, cx);
    let headers_action = PageAction {
        action_id: fluxdb_app::ActionId("ws-headers".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-headers-input/set_text".into()),
        args: serde_json::json!({
            "text": "X-Test: one"
        }),
    };
    let receipt = apply_and_take_receipt(cx, &view, headers_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let state = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::WebSocket(state) => Some(state.clone()),
                _ => None,
            })
            .expect("websocket state");
        assert_eq!(state.url, "ws://127.0.0.1:9/chat");
        assert_eq!(state.headers, "X-Test: one");
    });

    let (page, publication) = latest_page!(view, cx);
    let message_action = PageAction {
        action_id: fluxdb_app::ActionId("ws-message".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-message-input/set_text".into()),
        args: serde_json::json!({ "text": "hello" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, message_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let input = view
            .read(cx)
            .websocket_message_inputs
            .get(&tab_id)
            .cloned()
            .expect("message input");
        assert_eq!(input.read(cx).value().as_ref(), "hello");
    });

    let (page, publication) = latest_page!(view, cx);
    let connect = publication
        .candidate(&CandidateId("websocket-connect/connect_websocket".into()))
        .expect("connect must be exposed after URL draft");
    assert!(connect.requires_approval);
    assert_eq!(
        connect.effect,
        fluxdb_app::CandidateEffect::ExternalSideEffect
    );

    let connect_action = PageAction {
        action_id: fluxdb_app::ActionId("ws-connect".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-connect/connect_websocket".into()),
        args: serde_json::json!({}),
    };
    let action_id = connect_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(connect_action, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.reject_pending_surface_approval(cx);
    });
    let receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&action_id)
        })
        .expect("connect receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert!(!app.websocket_sessions.contains_key(&tab_id));
        let state = app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::WebSocket(state) => Some(state.clone()),
                _ => None,
            })
            .expect("websocket state");
        assert_eq!(state.status, fluxdb_app::WebSocketStatus::Disconnected);
    });

    let mut command_rx = view.update_in(cx, |app, _window, cx| {
        // 测试不拉起真实网络线程：直接挂上在途命令通道与已连接状态。
        let event = app.dispatch(
            AppCommand::SetWebSocketStatus {
                tab_id,
                status: fluxdb_app::WebSocketStatus::Connected,
                error: None,
            },
            cx,
        );
        app.apply_app_event(&event, cx);
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        app.websocket_sessions.insert(
            tab_id,
            crate::WebSocketUiSession {
                commands: command_tx,
                cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                pump: None,
            },
        );
        let event = app.dispatch(
            AppCommand::AppendWebSocketMessage {
                tab_id,
                message: fluxdb_app::WebSocketMessage {
                    direction: fluxdb_app::WebSocketDirection::Received,
                    binary: false,
                    text: "from-server".into(),
                    at_ms: 1,
                },
            },
            cx,
        );
        app.apply_app_event(&event, cx);
        command_rx
    });

    let (page, publication) = latest_page!(view, cx);
    let send = publication
        .candidate(&CandidateId(
            "websocket-messages/send_websocket_message".into(),
        ))
        .expect("send must be exposed while connected");
    assert!(send.requires_approval);
    assert_eq!(send.effect, fluxdb_app::CandidateEffect::ExternalSideEffect);
    assert!(
        publication
            .candidate(&CandidateId("websocket-clear/press".into()))
            .is_some(),
        "clear must be exposed when messages exist"
    );
    assert_eq!(
        publication
            .candidate(&CandidateId("websocket-disconnect/press".into()))
            .map(|candidate| candidate.requires_approval),
        Some(false)
    );

    let send_action = PageAction {
        action_id: fluxdb_app::ActionId("ws-send".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-messages/send_websocket_message".into()),
        args: serde_json::json!({ "text": "hello" }),
    };
    let action_id = send_action.action_id.clone();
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
                .take_receipt(&action_id)
        })
        .expect("send receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    match command_rx.try_recv().expect("websocket command") {
        fluxdb_app::WebSocketCommand::Text(text) => assert_eq!(text, "hello"),
        fluxdb_app::WebSocketCommand::Close => panic!("unexpected close"),
    }
    cx.update(|_, cx| {
        let state = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::WebSocket(state) => Some(state.clone()),
                _ => None,
            })
            .expect("websocket state");
        assert_eq!(state.messages.len(), 2);
        assert_eq!(
            view.read(cx)
                .websocket_message_inputs
                .get(&tab_id)
                .expect("message input")
                .read(cx)
                .value()
                .as_ref(),
            ""
        );
        assert_eq!(
            state.messages.last().expect("sent message").direction,
            fluxdb_app::WebSocketDirection::Sent
        );
        assert_eq!(state.messages.last().expect("sent message").text, "hello");
    });

    let (page, publication) = latest_page!(view, cx);
    let clear_action = PageAction {
        action_id: fluxdb_app::ActionId("ws-clear".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-clear/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, clear_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|_, cx| {
        let state = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::WebSocket(state) => Some(state.clone()),
                _ => None,
            })
            .expect("websocket state");
        assert_eq!(state.messages.len(), 2);
    });

    let (page, publication) = latest_page!(view, cx);
    let disconnect_action = PageAction {
        action_id: fluxdb_app::ActionId("ws-disconnect".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("websocket-disconnect/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, disconnect_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert!(app.websocket_sessions.contains_key(&tab_id));
        let state = app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::WebSocket(state) => Some(state.clone()),
                _ => None,
            })
            .expect("websocket state");
        assert_eq!(state.status, fluxdb_app::WebSocketStatus::Connected);
    });
}

// HTTP 请求工作台：草稿写入、发送审批与真实本地 HTTP 往返。
#[gpui::test]
fn http_request_surface_exposes_send_approval_and_response(cx: &mut TestAppContext) {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local http server");
    let address = listener.local_addr().expect("local http addr");
    let (request_tx, request_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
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
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nSet-Cookie: sid=resp-cookie-secret; HttpOnly\r\nX-Api-Key: resp-api-key-secret\r\nWWW-Authenticate: Basic realm=\"resp-realm-secret\"\r\nX-Trace: trace-ok\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        );
        let _ = stream.flush();
    });

    let mut controller = AppController::new();
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenHttpRequest) else {
        panic!("http tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);

    let (_page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::HttpPanel);
    assert!(
        publication
            .candidate(&CandidateId("http-url-input/set_text".into()))
            .is_some(),
        "URL input must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-headers-input/set_text".into()))
            .is_some(),
        "headers input must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-request/set_http_request_draft".into()))
            .is_some(),
        "draft editor must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-actions/send_http_request".into()))
            .is_none(),
        "send must wait for a URL"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-section:5/select".into()))
            .is_some(),
        "settings section tab must be exposed"
    );

    let (page, publication) = latest_page!(view, cx);
    let settings_tab = PageAction {
        action_id: fluxdb_app::ActionId("http-section-settings".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-section:5/select".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, settings_tab);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("http-transport-use-global/toggle".into()))
            .is_some(),
        "use-global switch must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId(
                "http-transport-follow-redirects/toggle".into()
            ))
            .is_none(),
        "per-request transport switches hide while using global settings"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-cookie-manage-settings/press".into()))
            .is_some(),
        "cookie manager button must be exposed"
    );

    let use_global = PageAction {
        action_id: fluxdb_app::ActionId("http-use-global".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-transport-use-global/toggle".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, use_global);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId(
                "http-transport-follow-redirects/toggle".into()
            ))
            .is_some(),
        "per-request transport switches appear after disabling global settings"
    );
    for id in [
        "http-transport-timeout-input/set_text",
        "http-transport-proxy-input/set_text",
        "http-transport-client-cert-input/set_text",
        "http-transport-client-key-input/set_text",
    ] {
        assert!(
            publication.candidate(&CandidateId(id.into())).is_some(),
            "per-request transport input {id} must be exposed"
        );
    }
    let timeout_action = PageAction {
        action_id: fluxdb_app::ActionId("http-transport-timeout".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-transport-timeout-input/set_text".into()),
        args: serde_json::json!({ "text": "45" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, timeout_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let transport = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.transport.clone()),
                _ => None,
            })
            .expect("http transport");
        assert_eq!(transport.timeout_ms, 45_000);
    });
    let (page, publication) = latest_page!(view, cx);
    let proxy_action = PageAction {
        action_id: fluxdb_app::ActionId("http-transport-proxy".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-transport-proxy-input/set_text".into()),
        args: serde_json::json!({ "text": "  http://127.0.0.1:9  " }),
    };
    let receipt = apply_and_take_receipt(cx, &view, proxy_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let transport = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.transport.clone()),
                _ => None,
            })
            .expect("http transport");
        assert_eq!(transport.proxy_url, "http://127.0.0.1:9");
    });
    let (page, publication) = latest_page!(view, cx);
    assert!(
        !serde_json::to_string(&publication)
            .expect("publication json")
            .contains("http://127.0.0.1:9"),
        "per-request proxy URL must be secret in publication"
    );
    let proxy_clear = PageAction {
        action_id: fluxdb_app::ActionId("http-transport-proxy-clear".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-transport-proxy-input/set_text".into()),
        args: serde_json::json!({ "text": "" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, proxy_clear);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (page, publication) = latest_page!(view, cx);
    let follow_redirects = PageAction {
        action_id: fluxdb_app::ActionId("http-follow-redirects".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-transport-follow-redirects/toggle".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, follow_redirects);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let transport = view
            .read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.transport.clone()),
                _ => None,
            })
            .expect("http transport");
        assert!(!transport.use_global);
        assert!(!transport.follow_redirects);
    });

    let (page, publication) = latest_page!(view, cx);
    let url_action = PageAction {
        action_id: fluxdb_app::ActionId("http-url".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-url-input/set_text".into()),
        args: serde_json::json!({ "text": format!("http://{address}/api/ping") }),
    };
    let receipt = apply_and_take_receipt(cx, &view, url_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (page, publication) = latest_page!(view, cx);
    let headers_action = PageAction {
        action_id: fluxdb_app::ActionId("http-headers".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-headers-input/set_text".into()),
        args: serde_json::json!({ "text": "X-Test: one" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, headers_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (page, publication) = latest_page!(view, cx);
    let draft_action = PageAction {
        action_id: fluxdb_app::ActionId("http-draft".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-request/set_http_request_draft".into()),
        args: serde_json::json!({
            "method": "POST",
            "body": "{\"ping\":true}"
        }),
    };
    let receipt = apply_and_take_receipt(cx, &view, draft_action);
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
        assert_eq!(request.method, fluxdb_app::HttpMethod::Post);
        assert_eq!(request.url, format!("http://{address}/api/ping"));
        assert_eq!(request.headers, "X-Test: one");
        assert_eq!(request.body, "{\"ping\":true}");
    });

    let (page, publication) = latest_page!(view, cx);
    let send = publication
        .candidate(&CandidateId("http-actions/send_http_request".into()))
        .expect("send must be exposed after URL draft");
    assert!(send.requires_approval);
    assert_eq!(send.effect, fluxdb_app::CandidateEffect::ExternalSideEffect);

    let send_action = PageAction {
        action_id: fluxdb_app::ActionId("http-send".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-actions/send_http_request".into()),
        args: serde_json::json!({}),
    };
    let action_id = send_action.action_id.clone();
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
                .take_receipt(&action_id)
        })
        .expect("send receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let response = loop {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(16));
        cx.run_until_parked();
        let response = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| match &tab.kind {
                    TabKind::HttpRequest(request)
                        if !request.sending && request.response.is_some() =>
                    {
                        request.response.clone()
                    }
                    _ => None,
                })
        });
        if let Some(response) = response {
            break response;
        }
        assert!(std::time::Instant::now() < deadline, "等待 HTTP 响应超时");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!(response.status, 200);
    assert_eq!(response.body, "ok");
    assert!(
        response.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("set-cookie") && value.contains("resp-cookie-secret")
        }),
        "真实响应头仍保留完整值供本地展示"
    );

    let raw_request = request_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("server received request");
    assert!(
        raw_request.starts_with("POST /api/ping HTTP/1.1\r\n"),
        "unexpected request line: {raw_request}"
    );
    assert!(
        raw_request.to_ascii_lowercase().contains("x-test: one"),
        "custom header missing: {raw_request}"
    );
    assert!(
        raw_request.ends_with("{\"ping\":true}"),
        "request body missing: {raw_request}"
    );

    let (_page, publication) = latest_page!(view, cx);
    let response_state = &publication.snapshot.state["response"];
    let headers = response_state["headers"]
        .as_array()
        .expect("response headers projected");
    let header_value = |name: &str| {
        headers
            .iter()
            .find(|header| {
                header["name"]
                    .as_str()
                    .is_some_and(|header_name| header_name.eq_ignore_ascii_case(name))
            })
            .and_then(|header| header["value"].as_str())
    };
    for name in ["Set-Cookie", "X-Api-Key", "WWW-Authenticate"] {
        assert_eq!(
            header_value(name),
            Some("[REDACTED]"),
            "响应敏感头 {name} 必须脱敏"
        );
    }
    assert_eq!(header_value("X-Trace"), Some("trace-ok"));
    assert_eq!(header_value("Content-Type"), Some("text/plain"));
    assert_eq!(
        response_state["body"],
        serde_json::json!("ok"),
        "响应体属于业务数据，保持有界透出"
    );
    let serialized = serde_json::to_string(&publication).expect("publication json");
    for secret in [
        "resp-cookie-secret",
        "resp-api-key-secret",
        "resp-realm-secret",
    ] {
        assert!(
            !serialized.contains(secret),
            "HTTP 响应发布物泄漏敏感头值 {secret}"
        );
    }
    assert!(
        publication
            .candidate(&CandidateId("http-actions/send_http_request".into()))
            .is_some(),
        "send must be available again after response"
    );
    assert!(
        publication
            .candidate(&CandidateId("http-cancel/press".into()))
            .is_none(),
        "cancel must hide after response"
    );
}

// HTTP 失败文案可能回显原始 URL：发布物必须脱敏，但本地错误状态保留原文供排查。
#[gpui::test]
fn http_error_surface_redacts_url_credentials_from_publication(cx: &mut TestAppContext) {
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
        action_id: fluxdb_app::ActionId("http-error-url".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-url-input/set_text".into()),
        args: serde_json::json!({
            "text": "HTTP://alice:err-secret@[::1::2]/api?token=query-err-secret"
        }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, url_action).outcome,
        ReceiptOutcome::Ok
    );

    let (page, publication) = latest_page!(view, cx);
    let send_action = PageAction {
        action_id: fluxdb_app::ActionId("http-error-send".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("http-actions/send_http_request".into()),
        args: serde_json::json!({}),
    };
    let action_id = send_action.action_id.clone();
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
                .take_receipt(&action_id)
        })
        .expect("send receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let error = loop {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(16));
        cx.run_until_parked();
        let error = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| match &tab.kind {
                    TabKind::HttpRequest(request) if !request.sending => request.error.clone(),
                    _ => None,
                })
        });
        if let Some(error) = error {
            break error;
        }
        assert!(std::time::Instant::now() < deadline, "等待 HTTP 错误超时");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert!(
        error.message.contains("err-secret"),
        "本地错误状态保留原始诊断信息：{}",
        error.message
    );

    let (_page, publication) = latest_page!(view, cx);
    let message = publication.snapshot.state["error"]["message"]
        .as_str()
        .expect("error message projected");
    assert!(
        message.contains("无法解析主机"),
        "错误原因仍需可读：{message}"
    );
    assert!(
        message.contains("[REDACTED]"),
        "错误文案中的 URL 需要脱敏：{message}"
    );
    let serialized = serde_json::to_string(&publication).expect("publication json");
    for secret in ["err-secret", "query-err-secret"] {
        assert!(
            !serialized.contains(secret),
            "HTTP 错误发布物泄漏 URL 凭据 {secret}"
        );
    }
}

#[gpui::test]
fn terminal_surface_projects_state_and_requires_approval_to_run(cx: &mut TestAppContext) {
    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let config = connection_config(2, "mongo cli", DatabaseKind::MongoDb, 27017);
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![config.clone()]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenMongoCli {
        connection_id: ConnectionId(2),
        database: "demo".into(),
    }) else {
        panic!("mongo cli tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);

    view.update_in(cx, |app, _window, cx| {
        let session = fluxdb_app::MongoCliSession::new("demo".into());
        let adapter = Box::new(fluxdb_app::MongoCliAdapter::new(&config, session.clone()));
        let completion = Box::new(fluxdb_app::MongoCliCompletion::new(session.clone()));
        let entity = cx.new(|cx| {
            let mut component = crate::TerminalComponent::new(adapter, completion, cx);
            component.spawn_mongo_repl(config.clone(), session, cx);
            component
        });
        app.terminal_sessions.insert(tab_id, entity);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::Mongo);
    assert_eq!(
        publication.snapshot.state["status"],
        serde_json::json!("ready")
    );
    assert_eq!(
        publication.snapshot.state["database"],
        serde_json::json!("demo")
    );
    let run = publication
        .candidate(&CandidateId("terminal-command/run_terminal_command".into()))
        .expect("terminal command must be exposed when ready");
    assert!(run.requires_approval);
    assert_eq!(run.effect, fluxdb_app::CandidateEffect::ExternalSideEffect);

    let denied_action = PageAction {
        action_id: fluxdb_app::ActionId("terminal-denied".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("terminal-command/run_terminal_command".into()),
        args: serde_json::json!({ "command": "use admin" }),
    };
    let denied_id = denied_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(denied_action, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.reject_pending_surface_approval(cx);
    });
    let denied_receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&denied_id)
        })
        .expect("denied receipt");
    assert_eq!(denied_receipt.outcome, ReceiptOutcome::Denied);
    cx.update(|_, cx| {
        let app = view.read(cx);
        let transcript = &app
            .terminal_sessions
            .get(&tab_id)
            .expect("terminal session")
            .read(cx)
            .transcript;
        assert!(
            !transcript.iter().any(|entry| matches!(
                entry.kind,
                fluxdb_core::terminal::TerminalTranscriptKind::Command
            )),
            "denied command must not be submitted"
        );
    });

    let (page, publication) = latest_page!(view, cx);
    let approved_action = PageAction {
        action_id: fluxdb_app::ActionId("terminal-approved".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("terminal-command/run_terminal_command".into()),
        args: serde_json::json!({ "command": "use admin" }),
    };
    let approved_id = approved_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(approved_action, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.approve_pending_surface_approval(window, cx);
    });
    let approved_receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&approved_id)
        })
        .expect("approved receipt");
    assert_eq!(approved_receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        let transcript = &app
            .terminal_sessions
            .get(&tab_id)
            .expect("terminal session")
            .read(cx)
            .transcript;
        assert!(
            transcript.iter().any(|entry| {
                matches!(
                    entry.kind,
                    fluxdb_core::terminal::TerminalTranscriptKind::Command
                ) && entry.text == "use admin"
            }),
            "approved command must be recorded and submitted"
        );
    });
    // 主动停掉 30ms pump，避免测试结束后定时任务落到下一个用例的调度器。
    view.update_in(cx, |app, _, _| {
        app.terminal_sessions.clear();
        app._terminal_session_pump.take();
    });
}

#[gpui::test]
fn er_diagram_surface_projects_graph_and_runs_view_actions(cx: &mut TestAppContext) {
    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    controller.set_er_model_storage(storage.clone());
    let AppEvent::TabOpened(tab_id) =
        controller.dispatch(AppCommand::OpenErDiagram(fluxdb_core::ObjectPath {
            connection_id: ConnectionId(3),
            database: Some("app".into()),
            schema: None,
            name: "orders".into(),
            kind: fluxdb_core::ObjectKind::Table,
        }))
    else {
        panic!("er diagram tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);

    let table_ref = fluxdb_core::ErTableRef {
        database: "app".into(),
        schema: None,
        name: "orders".into(),
    };
    let table = fluxdb_core::ErTableNode {
        name: "orders".into(),
        reference: table_ref.clone(),
        comment: Some("customer orders".into()),
        stable: None,
        status: fluxdb_core::ErLoadStatus::Loaded,
        columns: vec![fluxdb_core::ErColumn {
            name: "id".into(),
            type_name: Some("bigint".into()),
            primary_key: true,
            nullable: false,
            stable: None,
        }],
    };
    view.update_in(cx, |app, _window, _cx| {
        // 挂载后再登记连接，避免首帧在隔离测试中发起真实 MySQL 连接。
        app.dispatch(
            AppCommand::ReplaceConnections(vec![connection_config(
                3,
                "er db",
                DatabaseKind::MySql,
                3306,
            )]),
            _cx,
        );
        app.er_errors.remove(&tab_id);
        app.er_full_tables.insert(tab_id, vec![table.clone()]);
        app.er_all_edges.insert(tab_id, Vec::new());
        app.er_graphs.insert(
            tab_id,
            fluxdb_core::ErGraphData {
                tables: vec![table],
                edges: Vec::new(),
                relation_status: fluxdb_core::ErLoadStatus::Loaded,
            },
        );
    });

    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::ErDiagram);
    assert_eq!(
        publication.snapshot.state["center_table"],
        serde_json::json!("orders")
    );
    assert_eq!(publication.snapshot.state["depth"], serde_json::json!(1));
    assert_eq!(
        publication.snapshot.state["table_count"],
        serde_json::json!(1)
    );
    assert_eq!(
        publication.snapshot.state["tables"][0]["columns"][0]["name"],
        serde_json::json!("id")
    );
    assert!(
        publication
            .candidate(&CandidateId("er-refresh/press".into()))
            .is_some(),
        "refresh must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("er-depth:1/select".into()))
            .is_some(),
        "depth must be exposed for centered ER"
    );
    let zoom_before = publication.snapshot.state["zoom"]
        .as_f64()
        .expect("zoom state");

    let zoom_action = PageAction {
        action_id: fluxdb_app::ActionId("er-zoom-in".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("er-zoom-in/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, zoom_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_page, publication) = latest_page!(view, cx);
    let zoom_after = publication.snapshot.state["zoom"]
        .as_f64()
        .expect("zoom state");
    assert!(zoom_after > zoom_before, "zoom must increase");

    let (page, publication) = latest_page!(view, cx);
    let depth_action = PageAction {
        action_id: fluxdb_app::ActionId("er-depth-2".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("er-depth:1/select".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, depth_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_page, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["depth"], serde_json::json!(2));
    assert!(
        publication
            .candidate(&CandidateId("er-relationships/press".into()))
            .is_some(),
        "relationship panel toggle must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("er-back/press".into()))
            .is_some(),
        "back-to-start must be exposed"
    );

    let (page, publication) = latest_page!(view, cx);
    let open_panel = PageAction {
        action_id: fluxdb_app::ActionId("er-relationships".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("er-relationships/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, open_panel);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("er-rel-close/press".into()))
            .is_some(),
        "relationship panel close must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("er-rel-new/press".into()))
            .is_some(),
        "new relationship action must be exposed"
    );

    let (page, publication) = latest_page!(view, cx);
    let new_relationship = PageAction {
        action_id: fluxdb_app::ActionId("er-rel-new".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("er-rel-new/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, new_relationship);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("er-rel-form-cancel/press".into()))
            .is_some(),
        "relationship form cancel must be exposed"
    );

    let (page, publication) = latest_page!(view, cx);
    let cancel_relationship = PageAction {
        action_id: fluxdb_app::ActionId("er-rel-form-cancel".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("er-rel-form-cancel/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, cancel_relationship);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("er-rel-close/press".into()))
            .is_some(),
        "relationship panel close remains exposed after cancel"
    );

    let (page, publication) = latest_page!(view, cx);
    let close_panel = PageAction {
        action_id: fluxdb_app::ActionId("er-rel-close".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("er-rel-close/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, close_panel);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("er-rel-close/press".into()))
            .is_none(),
        "relationship panel must close"
    );
}

#[gpui::test]
fn create_table_surface_projects_draft_and_requires_approval_to_save(cx: &mut TestAppContext) {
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
        4,
        "create table db",
        DatabaseKind::MySql,
        3306,
    )]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenCreateTable {
        connection_id: ConnectionId(4),
        database: Some("app".into()),
        schema: None,
    }) else {
        panic!("create table tab");
    };
    let (view, cx) = mount_app(cx, controller, storage);

    let (_page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::Other);
    assert_eq!(
        publication.snapshot.state["connection_id"],
        serde_json::json!(4)
    );
    assert_eq!(
        publication.snapshot.state["database"],
        serde_json::json!("app")
    );
    assert_eq!(
        publication.snapshot.state["mode"]["kind"],
        serde_json::json!("create")
    );
    assert_eq!(
        publication.snapshot.state["column_count"],
        serde_json::json!(1)
    );
    assert!(
        publication
            .candidate(&CandidateId("create-table-add-column/press".into()))
            .is_some(),
        "add column must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("create-table-save/save_create_table".into()))
            .is_none(),
        "save must hide while draft is invalid"
    );

    let (page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId(
                "create-table-table-name-input/set_text".into()
            ))
            .is_some(),
        "table name input must expose shared set_text"
    );
    let set_name = PageAction {
        action_id: fluxdb_app::ActionId("create-table-set-name".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("create-table-table-name-input/set_text".into()),
        args: serde_json::json!({ "text": "orders" }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, set_name).outcome,
        ReceiptOutcome::Ok
    );

    let mut seq = 0usize;
    macro_rules! action {
        ($op:expr, $args:expr $(,)?) => {{
            let op: &str = $op;
            seq += 1;
            let (page, publication) = latest_page!(view, cx);
            let action_id = fluxdb_app::ActionId(format!("create-table-{seq}-{op}"));
            let candidate_id = if op == "add_create_table_column" {
                CandidateId("create-table-add-column/press".into())
            } else {
                CandidateId(format!(
                    "{}/{}",
                    match op {
                        "set_create_table_option_field" => "create-table-options",
                        _ => "create-table-columns",
                    },
                    op
                ))
            };
            let page_action = PageAction {
                action_id: action_id.clone(),
                page,
                expected_revision: publication.revision,
                candidate_id,
                args: $args,
            };
            let outcome = apply_and_take_receipt(cx, &view, page_action).outcome;
            assert_eq!(outcome, ReceiptOutcome::Ok, "action {op} must succeed");
        }};
    }
    action!(
        "set_create_table_column_field",
        serde_json::json!({ "column_id": 1, "field": "name", "value": "id" }),
    );
    action!("add_create_table_column", serde_json::json!({}));
    action!(
        "set_create_table_column_field",
        serde_json::json!({ "column_id": 2, "field": "name", "value": "email" }),
    );
    action!(
        "set_create_table_column_field",
        serde_json::json!({ "column_id": 2, "field": "data_type", "value": "varchar" }),
    );
    action!(
        "set_create_table_column_field",
        serde_json::json!({ "column_id": 2, "field": "length", "value": "120" }),
    );
    action!(
        "toggle_create_table_column_flag",
        serde_json::json!({ "column_id": 2, "flag": "nullable" }),
    );
    let (page, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("create-table-tabs:5/select".into()))
            .is_some(),
        "create table tabs must expose shared select action"
    );
    let select_options = PageAction {
        action_id: fluxdb_app::ActionId("create-table-select-options".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("create-table-tabs:5/select".into()),
        args: serde_json::json!({}),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, select_options).outcome,
        ReceiptOutcome::Ok
    );
    action!(
        "set_create_table_option_field",
        serde_json::json!({ "field": "engine", "value": "InnoDB" }),
    );

    let (page, publication) = latest_page!(view, cx);
    assert_eq!(
        publication.snapshot.state["active_tab"],
        serde_json::json!("options")
    );
    assert_eq!(
        publication.snapshot.state["options"]["engine"],
        serde_json::json!("InnoDB")
    );
    assert_eq!(
        publication.snapshot.state["table_name"],
        serde_json::json!("orders")
    );
    assert_eq!(
        publication.snapshot.state["column_count"],
        serde_json::json!(2)
    );
    assert_eq!(
        publication.snapshot.state["columns"][0]["name"],
        serde_json::json!("id")
    );
    assert_eq!(
        publication.snapshot.state["columns"][0]["primary_key"],
        serde_json::json!(true),
        "columns: {}",
        publication.snapshot.state["columns"]
    );
    assert_eq!(
        publication.snapshot.state["columns"][1]["name"],
        serde_json::json!("email")
    );
    assert_eq!(
        publication.snapshot.state["columns"][1]["data_type"],
        serde_json::json!("varchar")
    );
    assert_eq!(
        publication.snapshot.state["columns"][1]["nullable"],
        serde_json::json!(false)
    );
    assert!(
        publication.snapshot.state["valid"]
            .as_bool()
            .unwrap_or(false)
    );
    let save = publication
        .candidate(&CandidateId("create-table-save/save_create_table".into()))
        .expect("valid draft must expose save");
    assert!(save.requires_approval);
    assert_eq!(save.effect, fluxdb_app::CandidateEffect::ExternalSideEffect);

    let save_action = PageAction {
        action_id: fluxdb_app::ActionId("create-table-save-denied".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("create-table-save/save_create_table".into()),
        args: serde_json::json!({}),
    };
    let save_id = save_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(save_action, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.reject_pending_surface_approval(cx);
    });
    let denied = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&save_id)
        })
        .expect("denied receipt");
    assert_eq!(denied.outcome, ReceiptOutcome::Denied);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert!(
            !app._create_table_apply_tasks.contains_key(&tab_id),
            "denied save must not start apply task"
        );
        let tab = app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .expect("create table tab");
        let TabKind::CreateTable(create) = &tab.kind else {
            panic!("create table tab kind");
        };
        assert!(!create.applying, "denied save must not mark applying");
    });
}

#[gpui::test]
fn local_file_table_surface_exposes_filters_without_structure(cx: &mut TestAppContext) {
    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let csv_path = temp.path().join("people.csv");
    std::fs::write(&csv_path, "name,age\nalice,30\nbob,25\n").expect("csv fixture");
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
        id: ConnectionId(9),
        name: "local".into(),
        kind: DatabaseKind::DuckDb,
        endpoint: Endpoint::DuckDbFile {
            path: ":memory:".into(),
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
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenLocalDataFile {
        connection_id: ConnectionId(9),
        path: csv_path.clone(),
    }) else {
        panic!("local file tab");
    };
    let AppEvent::DataLoaded(_, page) = controller.dispatch(AppCommand::LoadDataPage(tab_id))
    else {
        panic!("local file data load");
    };
    assert_eq!(page.rows.len(), 2);

    let (view, cx) = mount_app(cx, controller, storage);
    let (page_id, publication) = latest_page!(view, cx);
    assert_eq!(
        publication.kind,
        fluxdb_app::PageKind::DataTable,
        "{page_id:?}"
    );
    assert_eq!(publication.snapshot.state["local_file"], true);
    assert!(
        publication
            .candidate(&CandidateId("filter-bar/set_filter".into()))
            .is_some(),
        "local file filter must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("filter-bar/set_sort".into()))
            .is_some(),
        "local file sort must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("structure/show_table_info".into()))
            .is_none(),
        "local file has no structure panel"
    );
    assert!(
        publication
            .candidate(&CandidateId("data-page-input/set_text".into()))
            .is_some(),
        "data page input must be exposed"
    );
    let invalid_page = PageAction {
        action_id: fluxdb_app::ActionId("data-page-invalid".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("data-page-input/set_text".into()),
        args: serde_json::json!({ "text": "0" }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, invalid_page).outcome,
        ReceiptOutcome::Ok
    );
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).data_page_input.read(cx).value().as_ref(), "1");
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let filter_toggle = cx
        .debug_bounds("data-filter-sort-toggle")
        .expect("filter panel toggle");
    cx.simulate_click(filter_toggle.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let (_, publication) = latest_page!(view, cx);
    let filter_sql = publication
        .candidate(&CandidateId("data-filter-sql-input/set_text".into()))
        .expect("filter SQL input must be exposed");
    let filter_sql_action = PageAction {
        action_id: fluxdb_app::ActionId("data-filter-sql".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: filter_sql.id.clone(),
        args: serde_json::json!({ "text": "SELECT * FROM items WHERE `name` = 'alice'" }),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, filter_sql_action).outcome,
        ReceiptOutcome::Ok
    );
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert_eq!(
            app.data_filter_texts.get(&tab_id).map(String::as_str),
            Some("`name` = 'alice'")
        );
    });

    view.update_in(cx, |app, window, cx| {
        app.toggle_data_search_panel(tab_id, window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let (_, publication) = latest_page!(view, cx);
    let search = publication
        .candidate(&CandidateId("data-search-input/set_text".into()))
        .expect("data search input must be exposed");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("data-search-text".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: search.id.clone(),
        args: serde_json::json!({ "text": "alice" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert_eq!(
            app.data_search_queries.get(&tab_id).map(String::as_str),
            Some("alice")
        );
        assert_eq!(app.data_search_input.read(cx).value().as_ref(), "alice");
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let (_, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("data-search-next/press".into()))
            .is_some(),
        "next search match button must be exposed"
    );
    let highlight = publication
        .candidate(&CandidateId("data-search-highlight/press".into()))
        .expect("highlight search matches button must be exposed");
    let close = publication
        .candidate(&CandidateId("data-search-close/press".into()))
        .expect("close data search button must be exposed");
    let highlight_action = PageAction {
        action_id: fluxdb_app::ActionId("data-search-highlight".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: highlight.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, highlight_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert!(!app.data_search_highlight_all_tabs.contains(&tab_id));
    });
    let (_, publication) = latest_page!(view, cx);
    let close_action = PageAction {
        action_id: fluxdb_app::ActionId("data-search-close".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: close.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, close_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert!(!app.data_search_panels.contains(&tab_id));
        assert!(!app.data_search_queries.contains_key(&tab_id));
        assert!(app.data_search_input.read(cx).value().is_empty());
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let (_, publication) = latest_page!(view, cx);
    let auto_commit_id = CandidateId(format!("data-auto-commit:{}/toggle", tab_id.0));
    assert!(
        publication
            .candidate(&CandidateId("data-add-row/press".into()))
            .is_some(),
        "add row button must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId(format!("data-total-rows:{}/press", tab_id.0)))
            .is_some(),
        "total rows button must be exposed"
    );
    let auto_commit = publication
        .candidate(&auto_commit_id)
        .expect("auto commit switch must be exposed");
    let toggle_action = PageAction {
        action_id: fluxdb_app::ActionId("data-auto-commit-toggle".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: auto_commit.id.clone(),
        args: serde_json::json!({}),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, toggle_action).outcome,
        ReceiptOutcome::Ok
    );
    cx.update(|_, cx| {
        assert!(
            view.read(cx).auto_commit_data_tabs.contains(&tab_id),
            "auto commit switch must update tab state"
        );
    });

    let (_, publication) = latest_page!(view, cx);
    let add_row = PageAction {
        action_id: fluxdb_app::ActionId("data-add-row".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("data-add-row/press".into()),
        args: serde_json::json!({}),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, add_row).outcome,
        ReceiptOutcome::Ok
    );
    cx.update(|_, cx| {
        let app = view.read(cx);
        let tab = app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .expect("data tab");
        let TabKind::DataEditor(editor) = &tab.kind else {
            panic!("data editor tab");
        };
        assert!(
            editor
                .changes
                .as_ref()
                .is_some_and(|changes| !changes.is_empty()),
            "add row must create pending changes"
        );
    });

    let (_, publication) = latest_page!(view, cx);
    let total_rows = PageAction {
        action_id: fluxdb_app::ActionId("data-total-rows".into()),
        page: page_id,
        expected_revision: publication.revision,
        candidate_id: CandidateId(format!("data-total-rows:{}/press", tab_id.0)),
        args: serde_json::json!({}),
    };
    assert_eq!(
        apply_and_take_receipt(cx, &view, total_rows).outcome,
        ReceiptOutcome::Ok
    );
    cx.update(|_, cx| {
        assert!(
            view.read(cx)._data_total_count_tasks.contains_key(&tab_id),
            "total rows action must start count task"
        );
    });
}

#[gpui::test]
fn redis_browser_surface_filters_keys_without_values(cx: &mut TestAppContext) {
    use fluxdb_core::{CellValue, Column, DataPage, ObjectKind, ObjectPath, Row};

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
        3,
        "redis browser",
        DatabaseKind::Redis,
        6379,
    )]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenDataEditor(ObjectPath {
        connection_id: ConnectionId(3),
        database: Some("0".into()),
        schema: None,
        name: "0".into(),
        kind: ObjectKind::RedisDb,
    })) else {
        panic!("redis browser tab");
    };
    let page = DataPage {
        columns: ["键", "类型", "值", "TTL", "大小"]
            .into_iter()
            .map(|name| Column {
                name: name.into(),
                type_name: None,
                nullable: false,
                primary_key: false,
                comment: None,
            })
            .collect(),
        rows: vec![
            Row {
                values: ["alpha", "string", "secret-alpha", "120", "1 B"]
                    .into_iter()
                    .map(|value| CellValue::Text(value.into()))
                    .collect(),
            },
            Row {
                values: ["orders:new", "hash", "", "无 TTL", "2 B"]
                    .into_iter()
                    .map(|value| CellValue::Text(value.into()))
                    .collect(),
            },
        ],
        offset: 0,
        limit: 100,
        has_more: false,
        incomplete: None,
    };
    assert!(matches!(
        controller.dispatch(AppCommand::FinishDataPageLoad {
            tab_id,
            generation: 0,
            result: Ok(page),
        }),
        AppEvent::DataLoaded(..)
    ));

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::Redis, "{page_id:?}");
    assert_eq!(publication.snapshot.state["object_kind"], "redis_db");
    assert_eq!(publication.snapshot.state["type_filter"], "all");
    assert_eq!(publication.snapshot.state["mode"], "flat");
    assert_eq!(publication.snapshot.state["visible_rows"], 2);
    assert!(
        !publication.snapshot.state.to_string().contains("alpha"),
        "key names must not enter page state"
    );
    let filter = publication
        .candidate(&CandidateId("redis-browser-type-filter/choose".into()))
        .expect("type filter action");
    assert!(!filter.requires_approval);
    assert_eq!(filter.effect, fluxdb_app::CandidateEffect::LocalUiMutation);

    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-type-filter".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: filter.id.clone(),
        args: serde_json::json!({ "value": "hash" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["type_filter"], "hash");
    assert_eq!(publication.snapshot.state["visible_rows"], 1);
    let search = publication
        .candidate(&CandidateId("redis-browser-search/set_text".into()))
        .expect("search action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-search".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: search.id.clone(),
        args: serde_json::json!({ "text": "orders*" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["search_query"], "orders*");
    assert_eq!(publication.snapshot.state["visible_rows"], 1);
    let clear = publication
        .candidate(&CandidateId("redis-browser-clear-search/press".into()))
        .expect("clear search action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-clear-search".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: clear.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["search_query"], "");
    assert_eq!(publication.snapshot.state["visible_rows"], 1);
    let select = publication
        .candidate(&CandidateId("redis-browser-keys/select_redis_key".into()))
        .expect("select key action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-select-visible".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: select.id.clone(),
        args: serde_json::json!({ "key": "orders:new" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let this = view.read(cx);
        let table = this
            .data_table_states
            .get(&tab_id)
            .expect("redis table state")
            .read(cx);
        let delegate = table.delegate();
        let selected = delegate
            .selected_row
            .or_else(|| delegate.selected_cell.map(|(row, _)| row))
            .and_then(|row| delegate.source_row_indexes.get(row).copied());
        assert_eq!(selected, Some(0), "orders:new is the filtered first row");
        let _ = this;
    });
    let (_, publication) = latest_page!(view, cx);
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-select-filtered-out".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: select.id.clone(),
        args: serde_json::json!({ "key": "alpha" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);

    let (_, publication) = latest_page!(view, cx);
    let all = publication
        .candidate(&CandidateId("redis-browser-type-filter/choose".into()))
        .expect("type filter action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-type-all".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: all.id.clone(),
        args: serde_json::json!({ "value": "all" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    let select = publication
        .candidate(&CandidateId("redis-browser-keys/select_redis_key".into()))
        .expect("select key action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-select-string".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: select.id.clone(),
        args: serde_json::json!({ "key": "alpha" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // 首帧渲染会自动发起 string preview 加载；测试无真实 Redis，取消该任务并写入 preview 缓存以观察完整值动作。
    view.update(cx, |app, cx| {
        app.redis_string_loading = None;
        app._data_load_tasks
            .remove(&crate::redis_string_value_load_task_id(tab_id));
        app.redis_string_values.insert(
            (tab_id, "alpha".into()),
            crate::RedisStringValueState {
                value: "secret-alpha".into(),
                len: 12,
                loaded_all: false,
            },
        );
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["selected_key"], "alpha");
    assert_eq!(publication.snapshot.state["selected_kind"], "string");
    assert_eq!(publication.snapshot.state["selected_ttl"], "120");
    assert_eq!(publication.snapshot.state["selected_value_editable"], true);
    assert_eq!(
        publication.snapshot.state["selected_value_loaded_all"],
        false
    );
    assert_eq!(publication.snapshot.state["selected_value_loading"], false);
    assert_eq!(publication.snapshot.state["selected_value_editing"], false);
    assert!(
        !publication
            .snapshot
            .state
            .to_string()
            .contains("secret-alpha"),
        "selected key value must not enter page state"
    );
    let load = publication
        .candidate(&CandidateId("redis-string-value-load-all/press".into()))
        .unwrap_or_else(|| panic!("load value action: {}", publication.snapshot.state));
    assert!(!load.requires_approval);
    assert_eq!(load.effect, fluxdb_app::CandidateEffect::LocalUiMutation);
    for op in [
        "rename_redis_key",
        "set_redis_key_ttl",
        "clear_redis_key_ttl",
        "delete_redis_key",
    ] {
        let candidate = publication
            .candidate(&CandidateId(format!("redis-browser-selected/{op}")))
            .unwrap_or_else(|| panic!("{op} candidate"));
        assert!(candidate.requires_approval, "{op} requires approval");
        assert_eq!(
            candidate.effect,
            fluxdb_app::CandidateEffect::ExternalSideEffect,
            "{op} effect"
        );
    }
    assert!(
        publication
            .candidate(&CandidateId(
                "redis-browser-selected/set_redis_key_value".into()
            ))
            .is_none(),
        "value save only exposed while editing"
    );

    view.update(cx, |app, cx| {
        app.redis_string_values.insert(
            (tab_id, "alpha".into()),
            crate::RedisStringValueState {
                value: "secret-alpha".into(),
                len: 12,
                loaded_all: true,
            },
        );
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(
        publication.snapshot.state["selected_value_loaded_all"],
        true
    );
    assert!(
        publication
            .candidate(&CandidateId("redis-string-value-load-all/press".into()))
            .is_none(),
        "full load hidden once value is complete"
    );
    let begin_edit = publication
        .candidate(&CandidateId("redis-string-value-edit/press".into()))
        .expect("begin edit action");
    assert!(!begin_edit.requires_approval);
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-begin-edit".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: begin_edit.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["selected_value_editing"], true);
    let save = publication
        .candidate(&CandidateId(
            "redis-browser-selected/set_redis_key_value".into(),
        ))
        .expect("save value action");
    assert!(save.requires_approval);
    assert_eq!(save.effect, fluxdb_app::CandidateEffect::ExternalSideEffect);
    let cancel = publication
        .candidate(&CandidateId("redis-string-value-cancel-edit/press".into()))
        .expect("cancel edit action");
    assert!(!cancel.requires_approval);
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-cancel-edit".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: cancel.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["selected_value_editing"], false);

    let delete = publication
        .candidate(&CandidateId(
            "redis-browser-selected/delete_redis_key".into(),
        ))
        .expect("delete action");
    let denied = PageAction {
        action_id: fluxdb_app::ActionId("redis-delete-denied".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: delete.id.clone(),
        args: serde_json::json!({ "key": "alpha" }),
    };
    let denied_id = denied.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(denied, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.reject_pending_surface_approval(cx);
    });
    let denied_receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&denied_id)
        })
        .expect("denied receipt");
    assert_eq!(denied_receipt.outcome, ReceiptOutcome::Denied);

    let mismatch = PageAction {
        action_id: fluxdb_app::ActionId("redis-delete-mismatch".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: delete.id.clone(),
        args: serde_json::json!({ "key": "orders:new" }),
    };
    let mismatch_id = mismatch.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(mismatch, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.approve_pending_surface_approval(window, cx);
    });
    let mismatch_receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&mismatch_id)
        })
        .expect("mismatch receipt");
    assert_eq!(mismatch_receipt.outcome, ReceiptOutcome::Rejected);

    let folder = publication
        .candidate(&CandidateId(format!(
            "redis-key-mode:{}:1/select",
            tab_id.0
        )))
        .expect("folder mode action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-folder-mode".into()),
        page: page_id,
        expected_revision: publication.revision,
        candidate_id: folder.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["mode"], "folder");
}

#[gpui::test]
fn redis_add_key_surface_opens_switches_type_and_requires_approval(cx: &mut TestAppContext) {
    use fluxdb_core::{CellValue, Column, DataPage, ObjectKind, ObjectPath, Row};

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
        4,
        "redis add key",
        DatabaseKind::Redis,
        6379,
    )]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenDataEditor(ObjectPath {
        connection_id: ConnectionId(4),
        database: Some("0".into()),
        schema: None,
        name: "0".into(),
        kind: ObjectKind::RedisDb,
    })) else {
        panic!("redis add key tab");
    };
    let page = DataPage {
        columns: ["键", "类型", "值", "TTL", "大小"]
            .into_iter()
            .map(|name| Column {
                name: name.into(),
                type_name: None,
                nullable: false,
                primary_key: false,
                comment: None,
            })
            .collect(),
        rows: vec![Row {
            values: ["alpha", "string", "v", "120", "1 B"]
                .into_iter()
                .map(|value| CellValue::Text(value.into()))
                .collect(),
        }],
        offset: 0,
        limit: 100,
        has_more: false,
        incomplete: None,
    };
    assert!(matches!(
        controller.dispatch(AppCommand::FinishDataPageLoad {
            tab_id,
            generation: 0,
            result: Ok(page),
        }),
        AppEvent::DataLoaded(..)
    ));
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::Redis, "{page_id:?}");
    assert_eq!(publication.snapshot.state["add_key_open"], false);
    assert_eq!(publication.snapshot.state["add_key_kind"], "string");
    assert_eq!(publication.snapshot.state["add_key_has_content"], false);
    assert!(publication.snapshot.state["add_key_name"].is_null());
    assert!(
        publication
            .candidate(&CandidateId("redis-add-key-open/press".into()))
            .is_some()
    );
    assert!(
        publication
            .candidate(&CandidateId("redis-add-key-cancel/press".into()))
            .is_none()
    );
    let create = publication
        .candidate(&CandidateId("redis-add-key/create_redis_key".into()))
        .expect("create action");
    assert!(create.requires_approval);
    assert_eq!(
        create.effect,
        fluxdb_app::CandidateEffect::ExternalSideEffect
    );

    let open = publication
        .candidate(&CandidateId("redis-add-key-open/press".into()))
        .expect("open action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-add-open".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: open.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["add_key_open"], true);
    assert!(
        publication
            .candidate(&CandidateId("redis-add-key-cancel/press".into()))
            .is_some()
    );

    let switch_type = publication
        .candidate(&CandidateId("redis-add-key-type/choose".into()))
        .expect("type action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-add-type".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: switch_type.id.clone(),
        args: serde_json::json!({ "value": "Hash" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["add_key_kind"], "hash");

    let cancel = publication
        .candidate(&CandidateId("redis-add-key-cancel/press".into()))
        .expect("cancel action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("redis-add-cancel".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: cancel.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["add_key_open"], false);

    let create = publication
        .candidate(&CandidateId("redis-add-key/create_redis_key".into()))
        .expect("create action");
    let denied = PageAction {
        action_id: fluxdb_app::ActionId("redis-add-denied".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: create.id.clone(),
        args: serde_json::json!({
            "key": "draft-key",
            "kind": "string",
            "value": "secret-draft-value"
        }),
    };
    let denied_id = denied.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(denied, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.reject_pending_surface_approval(cx);
    });
    let denied_receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&denied_id)
        })
        .expect("denied receipt");
    assert_eq!(denied_receipt.outcome, ReceiptOutcome::Denied);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["add_key_open"], false);
    assert!(
        !publication
            .snapshot
            .state
            .to_string()
            .contains("secret-draft-value")
    );

    let create = publication
        .candidate(&CandidateId("redis-add-key/create_redis_key".into()))
        .expect("create action");
    let invalid = PageAction {
        action_id: fluxdb_app::ActionId("redis-add-invalid".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: create.id.clone(),
        args: serde_json::json!({ "key": "   ", "kind": "string" }),
    };
    let invalid_id = invalid.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(invalid, window, cx);
        assert!(app.pending_surface_approval.is_some());
        app.approve_pending_surface_approval(window, cx);
    });
    let invalid_receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&invalid_id)
        })
        .expect("invalid receipt");
    assert_eq!(invalid_receipt.outcome, ReceiptOutcome::Rejected);
}

#[gpui::test]
fn http_network_surface_inputs_update_draft_without_persisting(cx: &mut TestAppContext) {
    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    assert!(matches!(
        controller.dispatch(AppCommand::OpenHttpRequest),
        AppEvent::TabOpened(_)
    ));
    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (page, publication) = latest_page!(view, cx);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("http-section-settings".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: CandidateId("http-section:5/select".into()),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (page, publication) = latest_page!(view, cx);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("http-env-manager-open".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: CandidateId("http-cookie-manage-settings/press".into()),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (page, publication) = latest_page!(view, cx);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("http-env-network-section".into()),
            page,
            expected_revision: publication.revision,
            candidate_id: CandidateId("http-env-sidebar:network/press".into()),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let (page, publication) = latest_page!(view, cx);
    for id in [
        "global-network-timeout-input/set_text",
        "global-network-proxy-input/set_text",
        "global-network-client-cert-input/set_text",
        "global-network-client-key-input/set_text",
    ] {
        assert!(
            publication.candidate(&CandidateId(id.into())).is_some(),
            "global network input {id} must be exposed"
        );
    }
    let timeout_action = PageAction {
        action_id: fluxdb_app::ActionId("global-network-timeout".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("global-network-timeout-input/set_text".into()),
        args: serde_json::json!({ "text": "120" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, timeout_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert_eq!(app.settings_editor_draft.http_network.timeout_ms, 120_000);
        assert_ne!(
            app.controller.state().settings.http_network.timeout_ms,
            120_000,
            "modal edits must stay in draft until save"
        );
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page, publication) = latest_page!(view, cx);
    let invalid_timeout = PageAction {
        action_id: fluxdb_app::ActionId("global-network-timeout-invalid".into()),
        page: page.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("global-network-timeout-input/set_text".into()),
        args: serde_json::json!({ "text": "bad" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, invalid_timeout);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert_eq!(app.settings_editor_draft.http_network.timeout_ms, 120_000);
        assert_eq!(app.http_network_timeout_input.read(cx).value(), "120");
    });

    let (page, publication) = latest_page!(view, cx);
    let proxy_action = PageAction {
        action_id: fluxdb_app::ActionId("global-network-proxy".into()),
        page,
        expected_revision: publication.revision,
        candidate_id: CandidateId("global-network-proxy-input/set_text".into()),
        args: serde_json::json!({ "text": "  http://127.0.0.1:9  " }),
    };
    let receipt = apply_and_take_receipt(cx, &view, proxy_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).settings_editor_draft.http_network.proxy_url,
            "http://127.0.0.1:9"
        );
    });
    let (_, publication) = latest_page!(view, cx);
    assert!(
        !serde_json::to_string(&publication)
            .expect("publication json")
            .contains("http://127.0.0.1:9"),
        "global network proxy URL must be secret in publication"
    );
}

#[gpui::test]
fn settings_surface_switches_sections_without_sensitive_values(cx: &mut TestAppContext) {
    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    assert!(matches!(
        controller.dispatch(AppCommand::OpenSettings),
        AppEvent::TabOpened(_) | AppEvent::TabActivated(_)
    ));

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert_eq!(
        publication.kind,
        fluxdb_app::PageKind::Settings,
        "{page_id:?}"
    );
    let action = publication
        .candidate(&CandidateId("settings-section:appearance/select".into()))
        .expect("settings section action");
    assert!(!action.requires_approval);
    let switch = PageAction {
        action_id: fluxdb_app::ActionId("settings-appearance".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: action.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, switch);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["active_section"], "appearance");
    assert!(publication.snapshot.state["values"]["values"]["theme"].is_string());
    let serialized = publication.snapshot.state.to_string();
    assert!(!serialized.contains("api_key"));
    assert!(!serialized.contains("password"));
    assert!(
        publication
            .candidate(&CandidateId("settings-section:appearance/select".into()))
            .is_some()
    );
    assert!(
        publication
            .candidate(&CandidateId("settings-line-height-input/set_text".into()))
            .is_some(),
        "appearance line height input must be exposed"
    );
    let (page_id, publication) = latest_page!(view, cx);
    let line_height_action = PageAction {
        action_id: fluxdb_app::ActionId("settings-line-height".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("settings-line-height-input/set_text".into()),
        args: serde_json::json!({ "text": "22" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, line_height_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).settings_editor_draft.editor_line_height, 22);
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let invalid_line_height = PageAction {
        action_id: fluxdb_app::ActionId("settings-line-height-invalid".into()),
        page: page_id,
        expected_revision: publication.revision,
        candidate_id: CandidateId("settings-line-height-input/set_text".into()),
        args: serde_json::json!({ "text": "bad" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, invalid_line_height);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert_eq!(app.settings_editor_draft.editor_line_height, 22);
        assert_eq!(app.settings_line_height_input.read(cx).value(), "22");
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let current_mode = cx.update(|_, cx| view.read(cx).theme_mode);
    let target_mode = if current_mode == gpui_component::ThemeMode::Dark {
        gpui_component::ThemeMode::Light
    } else {
        gpui_component::ThemeMode::Dark
    };
    let mode_candidate = publication
        .candidate(&CandidateId(format!(
            "settings-theme-mode-{target_mode:?}/press"
        )))
        .expect("theme mode button must be exposed");
    assert!(!mode_candidate.requires_approval);
    let mode_action = PageAction {
        action_id: fluxdb_app::ActionId("settings-theme-mode".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: mode_candidate.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, mode_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    assert_eq!(
        cx.update(|_, cx| view.read(cx).theme_mode),
        target_mode,
        "theme mode preview must follow shared button"
    );

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let palette_name = publication
        .candidates
        .iter()
        .filter_map(|candidate| candidate.id.0.strip_prefix("theme-palette-"))
        .filter_map(|id| id.strip_suffix("/press"))
        .next()
        .expect("theme palette card must be exposed")
        .to_string();
    let palette_candidate = publication
        .candidate(&CandidateId(format!("theme-palette-{palette_name}/press")))
        .expect("theme palette candidate");
    assert!(!palette_candidate.requires_approval);
    let palette_action = PageAction {
        action_id: fluxdb_app::ActionId("settings-theme-palette".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: palette_candidate.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, palette_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let draft = &view.read(cx).settings_editor_draft;
        let selected = if target_mode == gpui_component::ThemeMode::Dark {
            &draft.dark_theme
        } else {
            &draft.light_theme
        };
        assert_eq!(selected, &palette_name);
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let new_theme = publication
        .candidate(&CandidateId("settings-theme-new/press".into()))
        .expect("new theme button must be exposed");
    let open_theme = PageAction {
        action_id: fluxdb_app::ActionId("settings-theme-new".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: new_theme.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, open_theme);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("theme-editor/close".into()))
            .is_some(),
        "theme editor dialog must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("theme-editor-name/set_text".into()))
            .is_some(),
        "theme name input must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("theme-editor-save/press".into()))
            .is_none(),
        "theme save persists files and must stay outside shared press"
    );

    let name_action = PageAction {
        action_id: fluxdb_app::ActionId("theme-name".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("theme-editor-name/set_text".into()),
        args: serde_json::json!({ "text": "Surface Theme" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, name_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let dialog = view.read(cx).theme_editor.as_ref().expect("theme dialog");
        assert_eq!(dialog.name_input.read(cx).value(), "Surface Theme");
    });

    let (page_id, publication) = latest_page!(view, cx);
    let dark_action = PageAction {
        action_id: fluxdb_app::ActionId("theme-dark".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("theme-editor-dark/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, dark_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let dialog = view.read(cx).theme_editor.as_ref().expect("theme dialog");
        assert_eq!(dialog.mode, gpui_component::ThemeMode::Dark);
    });

    let (page_id, publication) = latest_page!(view, cx);
    let json_action = PageAction {
        action_id: fluxdb_app::ActionId("theme-json".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("theme-editor-json-toggle/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, json_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("theme-editor-json/set_text".into()))
            .is_some(),
        "theme JSON editor must be exposed"
    );

    let cancel_action = PageAction {
        action_id: fluxdb_app::ActionId("theme-cancel".into()),
        page: page_id,
        expected_revision: publication.revision,
        candidate_id: CandidateId("theme-editor-cancel/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, cancel_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert!(view.read(cx).theme_editor.is_none());
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("theme-editor/close".into()))
            .is_none(),
        "theme editor must close"
    );

    let security_section = publication
        .candidate(&CandidateId(
            "settings-section:connection_security/select".into(),
        ))
        .expect("connection security section action");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-security".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: security_section.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId(
                "settings-access-level-add-button/press".into()
            ))
            .is_some(),
        "access level add button must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId(
                "settings-access-level-edit-production/press".into()
            ))
            .is_some(),
        "access level row edit button must be exposed"
    );
    let add_action = PageAction {
        action_id: fluxdb_app::ActionId("settings-access-level-add".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("settings-access-level-add-button/press".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, add_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    for id in [
        "settings-access-level-cancel/press",
        "settings-access-level-confirm/press",
        "settings-access-level-read-only/press",
        "settings-access-level-read-write/press",
        "settings-access-level-full/press",
    ] {
        assert!(
            publication.candidate(&CandidateId(id.into())).is_some(),
            "access level editor control {id} must be exposed"
        );
    }
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-access-level-read-only".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: CandidateId("settings-access-level-read-only/press".into()),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let editor = view.read(cx).access_level_editor.as_ref().expect("editor");
        assert_eq!(
            editor.write_access,
            fluxdb_core::AccessWriteAccess::ReadOnly
        );
    });
    let (page_id, publication) = latest_page!(view, cx);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-access-level-cancel".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: CandidateId("settings-access-level-cancel/press".into()),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert!(view.read(cx).access_level_editor.is_none());
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);

    let personalization_candidate = publication
        .candidate(&CandidateId(
            "settings-section:personalization/select".into(),
        ))
        .expect("personalization section action");
    let personalization = PageAction {
        action_id: fluxdb_app::ActionId("settings-personalization".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: personalization_candidate.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, personalization);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let toggle = publication
        .candidate(&CandidateId(
            "settings-personalization-auto-fit-columns/toggle".into(),
        ))
        .expect("shared switch action");
    assert!(!toggle.requires_approval);
    let before = cx.update(|_, cx| {
        view.read(cx)
            .settings_editor_draft
            .data_table_auto_fit_columns
    });
    let toggle_action = PageAction {
        action_id: fluxdb_app::ActionId("settings-auto-fit-toggle".into()),
        page: page_id,
        expected_revision: publication.revision,
        candidate_id: toggle.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, toggle_action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    assert_ne!(
        before,
        cx.update(|_, cx| {
            view.read(cx)
                .settings_editor_draft
                .data_table_auto_fit_columns
        })
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let node = publication.snapshot.state["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|node| node["ref"] == "settings-personalization-auto-fit-columns")
        .expect("switch node");
    assert_eq!(node["state"]["checked"], serde_json::json!(!before));

    let tools_section = publication
        .candidate(&CandidateId("settings-section:ai_tools_mcp/select".into()))
        .expect("ai tools section action");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-ai-tools".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: tools_section.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    for index in 0..4 {
        assert!(
            publication
                .candidate(&CandidateId(format!("ai-tools-tabs:{index}/select")))
                .is_some(),
            "ai tools shared tab {index} must be exposed"
        );
    }
    let mcp_tab = publication
        .candidate(&CandidateId("ai-tools-tabs:1/select".into()))
        .expect("mcp tab action");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-ai-tools-mcp-tab".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: mcp_tab.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert!(matches!(view.read(cx).ai_tools_tab, crate::AiToolsTab::Mcp));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let port_candidate = publication
        .candidate(&CandidateId("ai-mcp-port-input/set_text".into()))
        .expect("mcp port shared input");
    assert!(!port_candidate.requires_approval);
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-mcp-port".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: port_candidate.id.clone(),
            args: serde_json::json!({ "text": "9123" }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).mcp_port_input.read(cx).value().as_ref(),
            "9123"
        );
    });

    let (page_id, publication) = latest_page!(view, cx);
    let audit_tab = publication
        .candidate(&CandidateId("ai-tools-tabs:3/select".into()))
        .expect("audit tab action");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-ai-tools-audit-tab".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: audit_tab.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let audit_input = publication
        .candidate(&CandidateId("ai-audit-filter-input/set_text".into()))
        .expect("audit filter shared input");
    assert!(
        publication
            .candidate(&CandidateId("ai-audit-stat:all/press".into()))
            .is_some(),
        "audit stat card must be exposed"
    );
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-audit-search".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: audit_input.id.clone(),
            args: serde_json::json!({ "text": "orders" }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).ai_audit_filter_text, "orders");
        assert_eq!(
            view.read(cx)
                .ai_audit_filter_input
                .read(cx)
                .value()
                .as_ref(),
            "orders"
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("ai-audit-filter-input-clear/press".into()))
            .is_some(),
        "audit search clear must be exposed"
    );
    let clear_filter = publication
        .candidate(&CandidateId("ai-audit-clear-filter/press".into()))
        .expect("audit clear filter action");
    let allow_stat = publication
        .candidate(&CandidateId("ai-audit-stat:allow/press".into()))
        .expect("audit allow stat action");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-audit-stat".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: allow_stat.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(
            view.read(cx).ai_audit_filter,
            Some(fluxdb_app::AiAuditDecision::Allow)
        );
    });
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-audit-clear".into()),
            page: page_id,
            expected_revision: receipt.revision_after.unwrap_or(publication.revision),
            candidate_id: clear_filter.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert_eq!(app.ai_audit_filter, None);
        assert!(app.ai_audit_filter_text.is_empty());
        assert!(app.ai_audit_filter_input.read(cx).value().is_empty());
    });

    let (page_id, publication) = latest_page!(view, cx);
    let sessions_section = publication
        .candidate(&CandidateId("settings-section:ai_sessions/select".into()))
        .expect("ai sessions section action");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-ai-sessions".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: sessions_section.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let session_input = publication
        .candidate(&CandidateId("ai-session-filter-input/set_text".into()))
        .expect("session filter shared input");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-session-search".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: session_input.id.clone(),
            args: serde_json::json!({ "text": "chat" }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).ai_session_filter, "chat");
        assert_eq!(
            view.read(cx)
                .ai_session_filter_input
                .read(cx)
                .value()
                .as_ref(),
            "chat"
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let session_clear = publication
        .candidate(&CandidateId("ai-session-filter-input-clear/press".into()))
        .expect("session search clear");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-session-clear".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: session_clear.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert!(view.read(cx).ai_session_filter.is_empty());
        assert!(
            view.read(cx)
                .ai_session_filter_input
                .read(cx)
                .value()
                .is_empty()
        );
    });

    let (page_id, publication) = latest_page!(view, cx);
    let models_section = publication
        .candidate(&CandidateId("settings-section:ai_models/select".into()))
        .expect("ai models section action");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-ai-models".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: models_section.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let model_search = publication
        .candidate(&CandidateId("ai-model-search-input/set_text".into()))
        .expect("model search shared input");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-model-search".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: model_search.id.clone(),
            args: serde_json::json!({ "text": "gpt" }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).ai_model_filter, "gpt");
        assert_eq!(
            view.read(cx)
                .ai_model_filter_input
                .read(cx)
                .value()
                .as_ref(),
            "gpt"
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let model_clear = publication
        .candidate(&CandidateId("ai-model-search-clear/press".into()))
        .expect("model search clear");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-model-clear".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: model_clear.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert!(view.read(cx).ai_model_filter.is_empty());
        assert!(
            view.read(cx)
                .ai_model_filter_input
                .read(cx)
                .value()
                .is_empty()
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let new_model = publication
        .candidate(&CandidateId("ai-model-new/press".into()))
        .expect("new model button must be exposed");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-model-new".into()),
            page: page_id.clone(),
            expected_revision: publication.revision,
            candidate_id: new_model.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (_page_id, publication) = latest_page!(view, cx);
    assert!(
        publication
            .candidate(&CandidateId("ai-model-dialog/close".into()))
            .is_some(),
        "model dialog must be exposed"
    );
    assert!(
        publication
            .candidate(&CandidateId("ai-model-save/press".into()))
            .is_none(),
        "model save persists config and must stay outside shared press"
    );
    assert!(
        publication
            .candidate(&CandidateId("ai-model-fetch/press".into()))
            .is_none(),
        "provider model fetch has network side effects and must stay outside shared press"
    );
    assert!(
        publication
            .candidate(&CandidateId("ai-model-dialog-filter/set_text".into()))
            .is_none(),
        "filter input appears only while model options are open"
    );

    view.update_in(cx, |app, _window, _cx| {
        let dialog = app.ai_model_dialog.as_mut().expect("model dialog");
        dialog.model_options = vec!["gpt-4o".into()];
        dialog.model_options_open = true;
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    let dialog_filter = publication
        .candidate(&CandidateId("ai-model-dialog-filter/set_text".into()))
        .expect("model dialog filter must be exposed");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-model-dialog-filter".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: dialog_filter.id.clone(),
            args: serde_json::json!({ "text": "gpt" }),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert_eq!(view.read(cx).ai_model_dialog_filter, "gpt");
        assert_eq!(
            view.read(cx)
                .ai_model_dialog_filter_input
                .read(cx)
                .value()
                .as_ref(),
            "gpt"
        );
    });

    let (page_id, publication) = latest_page!(view, cx);
    let cancel_model = publication
        .candidate(&CandidateId("ai-model-cancel/press".into()))
        .expect("model dialog cancel must be exposed");
    let receipt = apply_and_take_receipt(
        cx,
        &view,
        PageAction {
            action_id: fluxdb_app::ActionId("settings-model-cancel".into()),
            page: page_id,
            expected_revision: publication.revision,
            candidate_id: cancel_model.id.clone(),
            args: serde_json::json!({}),
        },
    );
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        assert!(view.read(cx).ai_model_dialog.is_none());
    });
}

#[gpui::test]
fn user_admin_surface_searches_selects_and_switches_tabs_without_secrets(cx: &mut TestAppContext) {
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
        "mysql users",
        DatabaseKind::MySql,
        3306,
    )]));
    let tab_id = match controller.dispatch(AppCommand::OpenUserAdmin(ConnectionId(1))) {
        AppEvent::TabOpened(tab_id) | AppEvent::TabActivated(tab_id) => tab_id,
        other => panic!("open user admin: {other:?}"),
    };
    let users = vec![
        DatabaseUserIdentity {
            user: "alice".into(),
            host: "%".into(),
            plugin: Some("caching_sha2_password".into()),
        },
        DatabaseUserIdentity {
            user: "bob".into(),
            host: "localhost".into(),
            plugin: None,
        },
    ];
    assert!(matches!(
        controller.dispatch(AppCommand::FinishUserAdminUsersLoad {
            tab_id,
            result: Ok(users),
        }),
        AppEvent::UserAdminUsersLoaded(_, _)
    ));
    controller.dispatch(AppCommand::SetUserAdminCreatePassword {
        tab_id,
        password: "create-secret-password".into(),
    });
    controller.dispatch(AppCommand::SetUserAdminNewPassword {
        tab_id,
        password: "new-secret-password".into(),
    });

    let (view, cx) = mount_app(cx, controller, storage);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (page_id, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, fluxdb_app::PageKind::Other, "{page_id:?}");
    assert_eq!(publication.snapshot.state["engine"], "mysql");
    assert_eq!(publication.snapshot.state["active_tab"], "general");
    assert_eq!(
        publication.snapshot.state["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(publication.snapshot.state["items_total"], 2);
    let serialized = publication.snapshot.state.to_string();
    assert!(!serialized.contains("create-secret-password"));
    assert!(!serialized.contains("new-secret-password"));
    assert!(!serialized.contains("pending_sql"));
    assert!(
        publication
            .candidate(&CandidateId("user-admin-refresh/press".into()))
            .is_some(),
        "refresh must be exposed"
    );

    let search = publication
        .candidate(&CandidateId("user-admin-search/set_text".into()))
        .expect("search action");
    assert!(!search.requires_approval);
    let action = PageAction {
        action_id: fluxdb_app::ActionId("user-admin-search".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: search.id.clone(),
        args: serde_json::json!({ "text": "bob" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["search"], "bob");

    let select = publication
        .candidate(&CandidateId(
            "user-admin-item:mysql:bob@localhost/select".into(),
        ))
        .expect("select action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("user-admin-select".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: select.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["selected"], "bob@localhost");

    let tab = publication
        .candidate(&CandidateId("user-admin-tab:1/select".into()))
        .expect("tab action");
    let action = PageAction {
        action_id: fluxdb_app::ActionId("user-admin-tab".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: tab.id.clone(),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, action);
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    let (_, publication) = latest_page!(view, cx);
    assert_eq!(publication.snapshot.state["active_tab"], "advanced");

    let invalid = PageAction {
        action_id: fluxdb_app::ActionId("user-admin-invalid-tab".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: tab.id.clone(),
        args: serde_json::json!({ "tab": "permissions" }),
    };
    let receipt = apply_and_take_receipt(cx, &view, invalid);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);

    let (_, publication) = latest_page!(view, cx);
    let missing = PageAction {
        action_id: fluxdb_app::ActionId("user-admin-missing".into()),
        page: page_id.clone(),
        expected_revision: publication.revision,
        candidate_id: CandidateId("user-admin-item:mysql:nobody@%/select".into()),
        args: serde_json::json!({}),
    };
    let receipt = apply_and_take_receipt(cx, &view, missing);
    assert_eq!(receipt.outcome, ReceiptOutcome::Rejected);
}
