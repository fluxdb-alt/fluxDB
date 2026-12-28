// page.open_table 真实桌面视图无头端到端：无当前页/无绑定表页时，模型经真实工具调用打开精确表路径。
#[gpui::test]
fn page_open_table_e2e_opens_exact_table_without_bound_page(cx: &mut TestAppContext) {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use fluxdb_app::{AiModelSaveInput, AppCommand, AppEvent, PageKind, TabKind};
    use fluxdb_core::{
        ConnectionConfig, ConnectionId, DatabaseKind, Endpoint, ObjectKind, ObjectPath,
    };

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    let database = temp.path().join("page-open-table.sqlite");
    let connection = fluxdb_storage::AiConnection::open(&database).expect("SQLite fixture");
    connection
        .execute_batch(
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, label TEXT);
             INSERT INTO orders VALUES (1, 'first');",
        )
        .expect("fixture rows");
    drop(connection);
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

    fn sse_body(chunks: Vec<serde_json::Value>) -> String {
        let mut body = String::new();
        for chunk in chunks {
            body.push_str("data: ");
            body.push_str(&chunk.to_string());
            body.push_str("\n\n");
        }
        body.push_str("data: [DONE]\n\n");
        body
    }
    fn text_sse(text: &str) -> String {
        sse_body(vec![
            serde_json::json!({
                "id": "chatcmpl-page-open-table",
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
            }),
            serde_json::json!({
                "id": "chatcmpl-page-open-table",
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
            }),
        ])
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock model");
    listener.set_nonblocking(true).expect("nonblocking mock model");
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
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break raw.len(),
                    Ok(read) => {
                        raw.extend_from_slice(&chunk[..read]);
                        if let Some(position) =
                            raw.windows(4).position(|window| window == b"\r\n\r\n")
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
            let body = String::from_utf8_lossy(&raw[header_end..]).to_string();
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
                continue;
            };
            let messages = value["messages"].as_array();
            let has_tool_result = messages.is_some_and(|messages| {
                messages
                    .iter()
                    .any(|message| message["role"] == "tool")
            });
            let has_open_table = value["tools"].as_array().is_some_and(|tools| {
                tools.iter().any(|tool| {
                    matches!(
                        tool["function"]["name"].as_str(),
                        Some("page_open_table" | "page.open_table")
                    )
                })
            });
            if let Ok(mut recorded) = server_requests.lock() {
                recorded.push(value);
            }
            let response_body = if has_tool_result {
                text_sse("Opened orders.")
            } else if has_open_table {
                let arguments = serde_json::json!({
                    "connection_id": 1,
                    "database": "main",
                    "schema": null,
                    "name": "orders",
                    "kind": "Table"
                })
                .to_string();
                sse_body(vec![
                    serde_json::json!({
                        "id": "chatcmpl-page-open-table",
                        "object": "chat.completion.chunk",
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "role": "assistant",
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call-open-orders",
                                    "type": "function",
                                    "function": {"name": "page_open_table", "arguments": arguments}
                                }]
                            },
                            "finish_reason": null
                        }]
                    }),
                    serde_json::json!({
                        "id": "chatcmpl-page-open-table",
                        "object": "chat.completion.chunk",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
                    }),
                ])
            } else {
                text_sse("Orders table")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });

    let mut controller = AppController::new();
    controller.set_ai_storage(storage.clone());
    controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
        id: ConnectionId(1),
        name: "page open table fixture".into(),
        kind: DatabaseKind::Sqlite,
        endpoint: Endpoint::SqliteFile {
            path: database.clone(),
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
    let AppEvent::AiModelSaved { id: model_id, .. } =
        controller.dispatch(AppCommand::SaveAiModel(AiModelSaveInput {
            display_name: "page.open_table mock".into(),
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
    assert!(matches!(event, AppEvent::AiDefaultModelsSaved { .. }), "{event:?}");

    let (view, cx) = mount_app(cx, controller, storage.clone());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert!(app.controller.state().active_tab.is_none());
        assert!(
            !app.controller
                .state()
                .tabs
                .iter()
                .any(|tab| matches!(tab.kind, TabKind::DataEditor(_)))
        );
        assert!(app.controller.ui_page_broker().active_page().is_none());
    });

    let ask_ai = cx.debug_bounds("ask-ai").expect("ask-ai button");
    cx.simulate_click(ask_ai.center(), Modifiers::default());
    let open_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.background_executor.advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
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
                input.set_value("Open the orders table", window, cx);
            });
        });
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    let send = cx.debug_bounds("ai-chat-send").expect("send button");
    cx.simulate_click(send.center(), Modifiers::default());

    let expected_path = ObjectPath {
        connection_id: ConnectionId(1),
        database: Some("main".into()),
        schema: None,
        name: "orders".into(),
        kind: ObjectKind::Table,
    };
    let expected_object = serde_json::json!({
        "connection_id": 1,
        "database": "main",
        "schema": null,
        "name": "orders",
        "kind": "Table"
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut saw_running = false;
    loop {
        cx.background_executor.advance_clock(Duration::from_millis(16));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let snapshot = view.update_in(cx, |app, _window, cx| {
            app.pilot_publish_active_page(cx);
            let state = app.controller.state();
            let running = app.ai_chat.running.is_some();
            let error = app.ai_chat.error.clone();
            let active = state.active_tab().and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => Some((
                    editor.object.clone(),
                    editor.page.as_ref().map(|page| page.rows.len()),
                    editor.loading,
                    editor.error.as_ref().map(|error| error.message.clone()),
                )),
                _ => None,
            });
            let tool_result_visible = state.ai_conversation.messages.iter().any(|message| {
                message
                    .parts
                    .iter()
                    .any(|part| part.kind == "tool_result_ref" && part.status == "complete")
            });
            let broker = app.controller.ui_page_broker();
            let publication = broker.active_page().and_then(|page| broker.latest(&page)).map(
                |publication| {
                    (
                        publication.kind,
                        publication.snapshot.kind,
                        publication.snapshot.title.clone(),
                        publication.snapshot.busy,
                        publication.snapshot.state.clone(),
                    )
                },
            );
            (
                running,
                error,
                active,
                tool_result_visible,
                publication,
            )
        });
        saw_running |= snapshot.0;
        let done = !snapshot.0
            && snapshot.3
            && snapshot.2.as_ref().is_some_and(|(object, rows, loading, error)| {
                object == &expected_path && rows == &Some(1) && !loading && error.is_none()
            })
            && snapshot.4.as_ref().is_some_and(|(kind, snapshot_kind, title, busy, state)| {
                *kind == PageKind::DataTable
                    && *snapshot_kind == PageKind::DataTable
                    && title == "orders"
                    && !busy
                    && state["object"] == expected_object
                    && state["loaded_rows"] == 1
                    && state["local_file"] == false
            });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "page.open_table did not complete: {snapshot:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_running, "AI job must have run through production view");

    let recorded = requests.lock().expect("recorded requests").clone();
    assert!(recorded.len() >= 2, "expected tool call and follow-up: {}", recorded.len());
    let first = &recorded[0];
    assert!(
        first["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| {
            matches!(
                tool["function"]["name"].as_str(),
                Some("page_open_table" | "page.open_table")
            )
        })),
        "page.open_table must be offered to the model: {first}"
    );
    assert!(
        !first["messages"]
            .as_array()
            .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool")),
        "first request must start without a bound page or tool result"
    );
    let follow_up = recorded
        .iter()
        .skip(1)
        .find(|request| {
            request["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"))
        })
        .expect("follow-up request carrying tool result");
    let tool_message = follow_up["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("tool message");
    assert_eq!(tool_message["tool_call_id"], "call-open-orders");
    let tool_content: serde_json::Value =
        serde_json::from_str(tool_message["content"].as_str().expect("tool content string"))
            .expect("tool content JSON");
    assert_eq!(tool_content["tool"], "page.open_table");
    assert_eq!(tool_content["status"], "succeeded");
    assert_eq!(
        tool_content["result"],
        serde_json::json!({
            "opened": true,
            "connection_id": 1,
            "name": "orders",
            "kind": "Table"
        })
    );

    let session_id = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .ai_conversation
                .session_id
                .clone()
        })
        .expect("conversation session");
    let turn_id = storage
        .with_ai_connection(|conn| {
            fluxdb_storage::ai_platform::sessions::list_turns(conn, &session_id)
        })
        .expect("turns")
        .last()
        .map(|turn| turn.id.clone())
        .expect("turn");
    let calls = storage
        .with_ai_connection(|conn| {
            fluxdb_storage::ai_platform::tool_calls::list_tool_calls_for_turn(conn, &turn_id)
        })
        .expect("tool calls");
    assert_eq!(calls.len(), 1, "exactly one tool call: {calls:?}");
    assert_eq!(calls[0].tool_id, "page.open_table");
    assert_eq!(calls[0].status, "succeeded");
    let receipt: serde_json::Value = serde_json::from_str(
        calls[0]
            .receipt_json
            .as_deref()
            .expect("tool receipt JSON"),
    )
    .expect("receipt parse");
    assert_eq!(
        receipt,
        serde_json::json!({
            "opened": true,
            "connection_id": 1,
            "name": "orders",
            "kind": "Table"
        })
    );

    cx.update(|_, cx| {
        let app = view.read(cx);
        let state = app.controller.state();
        let active = state.active_tab().expect("active tab");
        let TabKind::DataEditor(editor) = &active.kind else {
            panic!("active tab is not DataEditor: {:?}", active.kind);
        };
        assert_eq!(editor.object, expected_path);
        assert_eq!(editor.page.as_ref().map(|page| page.rows.len()), Some(1));
        assert!(!editor.loading);
        assert!(editor.error.is_none());
        assert_eq!(
            state
                .tabs
                .iter()
                .filter(|tab| matches!(tab.kind, TabKind::DataEditor(_)))
                .count(),
            1
        );
        let result_part = state
            .ai_conversation
            .messages
            .iter()
            .flat_map(|message| message.parts.iter())
            .find(|part| part.kind == "tool_result_ref")
            .expect("observable tool_result_ref part");
        assert_eq!(result_part.status, "complete");
        let payload: serde_json::Value =
            serde_json::from_str(&result_part.payload_json).expect("part payload JSON");
        assert_eq!(payload["tool"], "page.open_table");
        assert_eq!(payload["status"], "succeeded");
    });

    let (page, publication) = latest_page!(view, cx);
    assert_eq!(publication.kind, PageKind::DataTable);
    assert_eq!(publication.snapshot.kind, PageKind::DataTable);
    assert_eq!(publication.snapshot.title, "orders");
    assert_eq!(publication.snapshot.state["object"], expected_object);
    assert_eq!(publication.snapshot.state["loaded_rows"], 1);
    assert_eq!(publication.snapshot.state["local_file"], false);
    assert_eq!(page, publication.page);

    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
}
