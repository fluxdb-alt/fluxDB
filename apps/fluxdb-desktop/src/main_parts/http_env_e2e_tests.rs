// HTTP 环境变量的无头端到端用例：真实生产视图 + 真实文件存储 + 真实本地 HTTP 服务。
//
// 只走用户路径：API 标签行右侧菜单按钮打开「环境管理」弹框 → 新建环境 →
// 输入变量 → 点保存；标签行选择环境 → 新建 API 请求 → 填模板 → 点发送。
// 断言落在磁盘（config.toml）与真实网络请求上，而不是只看视图内存。

mod http_env_e2e_tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::mpsc;

    use fluxdb_app::{AppCommand, AppController, TabKind, TabWorkspace};
    use fluxdb_core::{
        HttpEnvironment, HttpEnvironmentVariable, HttpGlobalParam, HttpGlobalParamKind, Settings,
    };
    use fluxdb_storage::{FileStorage, Storage as _};
    use gpui::{
        AppContext as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px,
    };
    use gpui_component::Root;
    use gpui_component::input::{EditorState, InputState, TextareaState};

    use crate::{
        FirstLevelScope, HTTP_ROOT_SETTINGS_ID, HttpBodyKind, HttpImportDataSource,
        HttpImportFolderStrategy, HttpImportScriptSource, HttpParamBulkMode, HttpTransportText,
        NavicatMain, SettingsPanelSection, TabId, WorkspaceTabGroup,
        app_assets_base_path, extend_component_i18n, first_level_tab_groups, http_tab_saved_names,
        init_i18n, navicat_main_new, parse_http_param_bulk, tab_first_level_scope,
        tab_matches_workspace_scope,
    };

    fn selector(text: String) -> &'static str {
        Box::leak(text.into_boxed_str())
    }

    fn redraw_and_bounds(
        cx: &mut VisualTestContext,
        selector: &'static str,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        cx.debug_bounds(selector)
    }

    fn wait_until<R>(
        cx: &mut VisualTestContext,
        label: &str,
        mut probe: impl FnMut(&mut VisualTestContext) -> Option<R>,
    ) -> R {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(16));
            cx.run_until_parked();
            if let Some(value) = probe(cx) {
                return value;
            }
            assert!(std::time::Instant::now() < deadline, "等待超时：{label}");
            std::thread::yield_now();
        }
    }

    fn click(cx: &mut VisualTestContext, label: &str, selector: &'static str) {
        let bounds = wait_until(cx, label, |cx| redraw_and_bounds(cx, selector));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// 在导入弹框中选择文件并执行导入，等待弹框关闭。
    fn import_file(
        cx: &mut VisualTestContext,
        view: &gpui::Entity<NavicatMain>,
        path: &std::path::Path,
    ) {
        click(cx, "选择导入文件", selector("http-import-choose".into()));
        let path = path.to_path_buf();
        cx.simulate_path_prompt_response(move |_| Some(vec![path.clone()]));
        wait_until(cx, "导入文件已选", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.file.clone())
            })
        });
        click(cx, "执行导入", selector("http-import-run".into()));
        wait_until(cx, "导入完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_import_modal.is_none())
                .then_some(())
        });
    }

    /// 响应导出弹框的保存路径选择，并等待文件写入完成。
    fn export_to_path(cx: &mut VisualTestContext, path: &std::path::Path) -> String {
        let path = path.to_path_buf();
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        wait_until(cx, "导出文件写入", |_| {
            std::fs::read_to_string(&path).ok().filter(|text| !text.is_empty())
        })
    }

    fn open_collection_menu(cx: &mut VisualTestContext) {
        click(cx, "集合菜单", selector("http-collections-more".into()));
    }

    fn click_collection_action(cx: &mut VisualTestContext, label: &str, selector: &'static str) {
        open_collection_menu(cx);
        click(cx, label, selector);
    }

    fn click_collection_websocket(cx: &mut VisualTestContext) {
        open_collection_menu(cx);
        let other = wait_until(cx, "其他类型接口", |cx| {
            redraw_and_bounds(cx, "http-menu-add-other")
        })
        .center();
        cx.simulate_mouse_move(other, None, Modifiers::default());
        cx.run_until_parked();
        click(
            cx,
            "添加 WebSocket",
            selector("http-menu-add-websocket".into()),
        );
    }

    /// 顶栏入口展开 API 面板；用例需要编辑器时从集合菜单添加请求。
    fn open_http_request_module(cx: &mut VisualTestContext) {
        click(cx, "API 模块", selector("topbar-open-http-request".into()));
        click_collection_action(cx, "添加 HTTP 接口", selector("http-new-request".into()));
    }

    /// 起一个隔离 profile 的生产视图。
    fn launch_app(
        cx: &mut TestAppContext,
        settings: Settings,
    ) -> (
        gpui::Entity<NavicatMain>,
        FileStorage,
        &mut VisualTestContext,
    ) {
        launch_app_with_snapshot(cx, settings, None)
    }

    fn launch_app_with_snapshot(
        cx: &mut TestAppContext,
        settings: Settings,
        snapshot: Option<fluxdb_core::WorkspaceSnapshot>,
    ) -> (
        gpui::Entity<NavicatMain>,
        FileStorage,
        &mut VisualTestContext,
    ) {
        launch_app_with_saved_requests(cx, settings, Vec::new(), snapshot)
    }

    /// 允许预置加密存储里的已保存请求，用于模拟重启后恢复工作区。
    fn launch_app_with_saved_requests(
        cx: &mut TestAppContext,
        settings: Settings,
        saved_requests: Vec<fluxdb_core::SavedHttpRequest>,
        snapshot: Option<fluxdb_core::WorkspaceSnapshot>,
    ) -> (
        gpui::Entity<NavicatMain>,
        FileStorage,
        &mut VisualTestContext,
    ) {
        let temp = tempfile::tempdir().expect("isolated profile");
        let storage = FileStorage::new(temp.path().join("profile"));
        storage.save_settings(&settings).expect("settings");
        for saved in &saved_requests {
            storage
                .save_http_saved_request(saved)
                .expect("saved request");
        }
        if let Some(snapshot) = snapshot {
            storage
                .save_workspace_snapshot(&snapshot)
                .expect("workspace snapshot");
        }
        init_i18n(
            &app_assets_base_path().join("locales"),
            &storage.root_dir().join("locales"),
            "en",
        );
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
        controller.dispatch(AppCommand::SaveSettings(settings));
        cx.update(|cx| {
            extend_component_i18n();
            gpui_component::init(cx);
            // 用例直接建视图，不跑 app boot；补上被测的保存快捷键。
            cx.bind_keys([gpui::KeyBinding::new(
                if cfg!(target_os = "macos") {
                    "cmd-s"
                } else {
                    "ctrl-s"
                },
                crate::SaveOrApply,
                None,
            )]);
        });
        let profile = storage.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let view = cx.new(|cx| {
                let mut app = navicat_main_new(
                    window,
                    cx,
                    controller,
                    profile,
                    gpui_component::ThemeMode::Light,
                );
                // 跳过首帧会话恢复，避免后台存储任务越过用例边界。
                app.ai_chat.recovery_pending = false;
                app
            });
            Root::new(view, window, cx)
        });
        cx.simulate_resize(gpui::size(px(1500.), px(950.)));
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
        // tempdir 随 storage 一起活到用例结束：storage 只存路径。
        std::mem::forget(temp);
        (view, storage, cx)
    }

    /// 清空 → 聚焦 → 用真实键盘文本事件输入。
    ///
    /// 清空用静默 `set_value`（只做测试前置）；真正被测的是随后的键盘输入——
    /// 它会发 `InputEvent::Change`，草稿同步与保存按钮脏检查都走这条路径。
    fn type_input(
        cx: &mut VisualTestContext,
        view: &gpui::Entity<NavicatMain>,
        pick: impl Fn(&NavicatMain) -> gpui::Entity<InputState>,
        text: &str,
    ) {
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                let input = pick(app);
                input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                    input.focus(window, cx);
                });
            });
            // 聚焦后必须再画一帧，输入 handler 才会挂到窗口上。
            window.draw(cx).clear(cx);
        });
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    fn type_textarea(
        cx: &mut VisualTestContext,
        view: &gpui::Entity<NavicatMain>,
        pick: impl Fn(&NavicatMain) -> gpui::Entity<TextareaState>,
        text: &str,
    ) {
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                let input = pick(app);
                input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                    input.focus(window, cx);
                });
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    /// 请求体是代码编辑器；输入路径与 Textarea 相同。
    fn type_editor(
        cx: &mut VisualTestContext,
        view: &gpui::Entity<NavicatMain>,
        pick: impl Fn(&NavicatMain) -> gpui::Entity<EditorState>,
        text: &str,
    ) {
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                let input = pick(app);
                input.update(cx, |input, cx| {
                    input.set_value(String::new(), window, cx);
                    input.focus(window, cx);
                });
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    /// 通过脚本库弹框新建一条脚本，返回脚本 id。
    fn create_library_script(
        cx: &mut VisualTestContext,
        view: &gpui::Entity<NavicatMain>,
        name: &str,
        source: &str,
    ) -> String {
        click(cx, "脚本库", selector("http-script-library-open".into()));
        click(cx, "新建脚本", selector("http-script-library-new".into()));
        type_input(cx, view, |app| app.http_script_name_input.clone(), name);
        type_editor(cx, view, |app| app.http_script_source_input.clone(), source);
        click(cx, "保存脚本", selector("http-script-library-save".into()));
        click(
            cx,
            "关闭脚本库",
            selector("http-script-library-close".into()),
        );
        cx.update(|_, cx| {
            view.read(cx)
                .http_scripts
                .iter()
                .find(|script| script.name == name)
                .map(|script| script.id.clone())
                .expect("新建的脚本应出现在脚本库")
        })
    }

    /// 通过「添加」下拉加入自定义脚本行，返回后即可编辑内联编辑器。
    fn add_custom_script(cx: &mut VisualTestContext, tab_id: TabId, phase: &str) {
        click(
            cx,
            "添加脚本下拉",
            selector(format!("http-script-add:{phase}:{}", tab_id.0)),
        );
        click(
            cx,
            "添加自定义脚本",
            selector(format!("http-script-add-custom:{phase}:{}", tab_id.0)),
        );
    }

    /// 用「添加前置/后置操作」下拉选中一条脚本库脚本。
    fn add_selected_script(
        cx: &mut VisualTestContext,
        tab_id: TabId,
        phase: &str,
        script_id: &str,
    ) {
        click(
            cx,
            "添加脚本下拉",
            selector(format!("http-script-add:{phase}:{}", tab_id.0)),
        );
        click(
            cx,
            "选择脚本",
            selector(format!(
                "http-script-add-item:{phase}:{}:{script_id}",
                tab_id.0
            )),
        );
    }

    #[gpui::test]
    fn settings_page_persists_environment_variables(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);

        // 先进 API 模块：环境入口只在 API 标签行出现，设置页已不再提供。
        open_http_request_module(cx);

        // 下拉里的「管理环境…」也要能打开弹框（图 2 入口）；关掉后再走三横线入口。
        click(
            cx,
            "环境选择器",
            selector("http-env-selector-trigger".into()),
        );
        click(
            cx,
            "管理环境菜单项",
            selector("http-env-manage-item".into()),
        );
        cx.update(|_, cx| {
            assert!(
                view.read(cx).http_env_manager_open,
                "下拉里的管理环境项必须打开弹框"
            );
        });
        click(
            cx,
            "关闭环境管理弹框",
            selector("http-env-manager-cancel".into()),
        );

        // 三横线入口：打开弹框后直接新建环境。
        click(cx, "环境管理按钮", selector("http-env-manage".into()));
        click(cx, "新建环境按钮", selector("http-env-add".into()));

        let env_id = cx.update(|_, cx| {
            view.read(cx)
                .settings_editor_draft
                .http_environments
                .first()
                .map(|env| env.id.clone())
                .expect("新建环境后草稿里必须有环境")
        });

        type_input(
            cx,
            &view,
            |app| app.http_env_name_input.clone(),
            "e2e-local",
        );
        type_input(
            cx,
            &view,
            |app| app.http_env_base_input.clone(),
            "http://127.0.0.1:1",
        );
        // 变量表格：添加两行，分别填变量名与值。
        let row_input =
            |app: &NavicatMain, index: usize, want_name: bool| -> gpui::Entity<InputState> {
                let row = app
                    .http_env_rows
                    .get(&env_id)
                    .expect("当前环境必须已建行")
                    .get(index)
                    .expect("变量行必须存在");
                if want_name {
                    row.name_input.clone()
                } else {
                    row.value_input.clone()
                }
            };
        click(cx, "添加变量", selector("http-env-add-var".into()));
        type_input(cx, &view, |app| row_input(app, 0, true), "base");
        type_input(
            cx,
            &view,
            |app| row_input(app, 0, false),
            "http://127.0.0.1:1",
        );
        click(cx, "添加变量", selector("http-env-add-var".into()));
        type_input(cx, &view, |app| row_input(app, 1, true), "who");
        type_input(cx, &view, |app| row_input(app, 1, false), "alice");

        click(
            cx,
            "保存环境管理弹框",
            selector("http-env-manager-save".into()),
        );

        // 磁盘上的设置：变量名与值都落盘。
        let saved = storage.load_settings().expect("reload settings");
        let env = saved
            .http_environments
            .iter()
            .find(|env| env.id == env_id)
            .expect("保存后必须有该环境");
        assert_eq!(env.name, "e2e-local");
        assert_eq!(env.base_url, "http://127.0.0.1:1");
        let base = env
            .variables
            .iter()
            .find(|var| var.name == "base")
            .expect("变量 base 必须落盘");
        assert_eq!(base.value, "http://127.0.0.1:1");
        let who = env
            .variables
            .iter()
            .find(|var| var.name == "who")
            .expect("变量 who 必须落盘");
        assert_eq!(who.value, "alice");
    }

    /// 记录本地服务收到的原始请求，并回一个固定响应。
    /// 单个环境变量，供需要 `{{name}}` 模板的用例使用。
    fn settings_with_var(base_url: &str, name: &str, value: &str) -> Settings {
        Settings {
            locale: "en".into(),
            http_environments: vec![HttpEnvironment {
                id: "env-var".into(),
                name: "vars".into(),
                base_url: base_url.into(),
                variables: vec![HttpEnvironmentVariable {
                    name: name.into(),
                    value: value.into(),
                }],
            }],
            http_active_environment_id: Some("env-var".into()),
            ..Default::default()
        }
    }

    fn spawn_echo_server() -> (String, mpsc::Receiver<String>) {
        spawn_echo_server_count(1)
    }

    /// 顺序接受 `count` 个连接；用于同一标签页连发多条请求的用例。
    fn spawn_echo_server_count(count: usize) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local server");
        let address = listener.local_addr().expect("local addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for _ in 0..count {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => raw.extend_from_slice(&chunk[..read]),
                    }
                }
                let header_end = raw
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|index| index + 4)
                    .unwrap_or(raw.len());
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
                let _ = tx.send(format!("{head}\n{body}"));
                let response =
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong";
                let _ = stream.write_all(response);
            }
        });
        (format!("http://{address}"), rx)
    }

    /// 最小 HTTP 代理：记录请求行后直接返回 200，验证请求确实经过代理。
    fn spawn_proxy_server() -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind proxy");
        let address = listener.local_addr().expect("proxy addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&raw).to_string());
            let response =
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong";
            let _ = stream.write_all(response);
        });
        (format!("http://{address}"), rx)
    }

    fn spawn_json_server() -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local server");
        let address = listener.local_addr().expect("local addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            }
            // 请求体可能晚于请求头到达，按 Content-Length 读完再断言。
            if let Some(header_end) = raw
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map(|index| index + 4)
            {
                let content_length = String::from_utf8_lossy(&raw[..header_end])
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_length {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => raw.extend_from_slice(&chunk[..read]),
                    }
                }
            }
            let head = String::from_utf8_lossy(&raw).to_string();
            let _ = tx.send(head);
            let body = br#"{"data":{"token":"abc","items":[1,9]}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                String::from_utf8_lossy(body)
            );
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://{address}"), rx)
    }

    /// 第一次响应下发 Cookie，第二次记录请求是否带回 Cookie。
    fn spawn_cookie_server() -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind cookie server");
        let address = listener.local_addr().expect("local addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for round in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => raw.extend_from_slice(&chunk[..read]),
                    }
                }
                let head_end = raw
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|index| index + 4)
                    .unwrap_or(raw.len());
                let _ = tx.send(String::from_utf8_lossy(&raw[..head_end]).to_string());
                let response: &[u8] = if round == 0 {
                    b"HTTP/1.1 200 OK\r\nSet-Cookie: sid=cookie-secret; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                } else {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                };
                let _ = stream.write_all(response);
            }
        });
        (format!("http://{address}"), rx)
    }

    fn seeded_settings(base_url: &str) -> Settings {
        Settings {
            locale: "en".into(),
            http_environments: vec![HttpEnvironment {
                id: "env-e2e".into(),
                name: "local".into(),
                base_url: base_url.into(),
                variables: vec![
                    HttpEnvironmentVariable {
                        name: "base".into(),
                        value: base_url.into(),
                    },
                    HttpEnvironmentVariable {
                        name: "who".into(),
                        value: "alice".into(),
                    },
                    HttpEnvironmentVariable {
                        name: "token".into(),
                        value: "tok-123".into(),
                    },
                ],
            }],
            ..Default::default()
        }
    }

    #[gpui::test]
    fn new_tab_opens_at_end_after_workspace_restore(cx: &mut TestAppContext) {
        let settings = seeded_settings("http://127.0.0.1:1");
        let query = |title: &str| fluxdb_core::WorkspaceTab::Query {
            connection_id: 7,
            database: Some("main".into()),
            schema: None,
            text: String::new(),
            title: title.into(),
        };
        let snapshot = fluxdb_core::WorkspaceSnapshot {
            tabs: vec![query("A"), query("B"), query("C")],
            active: Some(1),
        };
        let (view, _storage, cx) = launch_app_with_snapshot(cx, settings, Some(snapshot));
        let before = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>()
        });
        assert_eq!(before.len(), 3);
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(
                    AppCommand::OpenQueryEditorInDatabase {
                        connection_id: fluxdb_core::ConnectionId(7),
                        database: Some("main".into()),
                        schema: None,
                    },
                    cx,
                );
            });
        });
        cx.update(|_, cx| {
            let app = view.read(cx);
            let after = app
                .controller
                .state()
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>();
            assert_eq!(after.len(), 4, "快捷键应新开查询标签");
            assert_eq!(
                &after[..3],
                before.as_slice(),
                "恢复的标签顺序必须保持不变"
            );
            assert_eq!(
                app.tab_order,
                after,
                "恢复标签后新开标签必须排在末尾"
            );
        });
    }

    #[gpui::test]
    fn workspace_tabs_and_drafts_are_restored_on_startup(cx: &mut TestAppContext) {
        let settings = seeded_settings("http://127.0.0.1:1");
        let snapshot = fluxdb_core::WorkspaceSnapshot {
            tabs: vec![
                fluxdb_core::WorkspaceTab::Query {
                    connection_id: 42,
                    database: Some("main".into()),
                    schema: None,
                    text: "select 'restored'".into(),
                    title: "Query 1".into(),
                },
                fluxdb_core::WorkspaceTab::Http {
                    title: "API 请求".into(),
                    name: None,
                    saved_request_id: Some("saved-restored".into()),
                    method: "POST".into(),
                    url: "https://example.com/restored".into(),
                    host_override: None,
                    headers: "X-Restored: 1".into(),
                    body: "{\"restored\":true}".into(),
                    transport: fluxdb_core::HttpTransportSettings::default(),
                },
                // 旧快照可能残留没有任何内容的 HTTP 标签；恢复时应丢弃。
                fluxdb_core::WorkspaceTab::Http {
                    title: "API 请求".into(),
                    name: None,
                    saved_request_id: None,
                    method: "GET".into(),
                    url: String::new(),
                    host_override: None,
                    headers: String::new(),
                    body: String::new(),
                    transport: fluxdb_core::HttpTransportSettings::default(),
                },
            ],
            active: Some(1),
        };
        let (view, _storage, cx) = launch_app_with_snapshot(cx, settings, Some(snapshot));
        cx.update(|_, cx| {
            let state = view.read(cx).controller.state();
            assert_eq!(state.tabs.len(), 2, "退出前的标签必须恢复");
            assert_eq!(state.active_tab, Some(state.tabs[1].id), "恢复活动标签");
            match &state.tabs[0].kind {
                TabKind::QueryEditor(editor) => {
                    assert_eq!(editor.active().text, "select 'restored'");
                }
                other => panic!("expected restored query, got {other:?}"),
            }
            match &state.tabs[1].kind {
                TabKind::HttpRequest(request) => {
                    assert_eq!(request.url, "https://example.com/restored");
                    assert_eq!(request.headers, "X-Restored: 1");
                    assert_eq!(request.body, "{\"restored\":true}");
                }
                other => panic!("expected restored HTTP draft, got {other:?}"),
            }
            assert!(
                state.connections.is_empty(),
                "恢复标签不得自动建立数据库连接"
            );
            let restored_http = state.tabs[1].id;
            assert_eq!(
                view.read(cx)
                    .http_tab_saved_id
                    .get(&restored_http)
                    .map(String::as_str),
                Some("saved-restored"),
                "恢复后必须回填已保存接口 id，侧边栏点击才能复用标签"
            );
        });
    }

    #[gpui::test]
    fn opening_two_saved_requests_keeps_names_and_snapshot(cx: &mut TestAppContext) {
        let settings = seeded_settings("http://127.0.0.1:1");
        let (view, storage, cx) = launch_app(cx, settings);
        let saved_request = |id: &str, name: &str, url: &str| fluxdb_core::SavedHttpRequest {
            id: id.into(),
            name: name.into(),
            kind: String::new(),
            method: "GET".into(),
            url: url.into(),
            host_override: None,
            headers: String::new(),
            body: String::new(),
            body_kind: String::new(),
            body_language: String::new(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: None,
            collection: String::new(),
            folder_id: None,
            sort_order: 0,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: String::new(),
            post_response_source: String::new(),
            auth_kind: String::new(),
            auth_fields: Default::default(),
            transport: Default::default(),
        };
        let first = saved_request("saved-first", "订单列表", "https://example.com/orders");
        let second = saved_request("saved-second", "用户详情", "https://example.com/users");
        storage
            .save_http_saved_request(&first)
            .expect("save first request");
        storage
            .save_http_saved_request(&second)
            .expect("save second request");
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.http_saved_requests.push(first.clone());
                app.http_saved_requests.push(second.clone());
                cx.notify();
            });
        });

        click(
            cx,
            "API 模块",
            selector("topbar-open-http-request".into()),
        );
        click(
            cx,
            "打开第一个已保存请求",
            selector(format!("http-saved-request:{}", first.id)),
        );
        click(
            cx,
            "打开第二个已保存请求",
            selector(format!("http-saved-request:{}", second.id)),
        );

        let names = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .filter_map(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.name.clone(),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(names(cx), vec!["订单列表".to_string(), "用户详情".to_string()]);

        // 切回第一个标签，另一个标签的名称不能被清空。
        let first_tab = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(&tab.kind, TabKind::HttpRequest(request) if request.name.as_deref() == Some("订单列表")))
                .map(|tab| tab.id)
                .expect("第一个请求标签")
        });
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(AppCommand::ActivateTab(first_tab), cx);
            });
        });
        assert_eq!(names(cx), vec!["订单列表".to_string(), "用户详情".to_string()]);

        let snapshot = storage
            .load_workspace_snapshot()
            .expect("load snapshot")
            .expect("snapshot must exist");
        let http_tabs = snapshot
            .tabs
            .iter()
            .filter_map(|tab| match tab {
                fluxdb_core::WorkspaceTab::Http { name, url, .. } => {
                    Some((name.clone(), url.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            http_tabs,
            vec![
                (
                    Some("订单列表".to_string()),
                    "https://example.com/orders".to_string()
                ),
                (
                    Some("用户详情".to_string()),
                    "https://example.com/users".to_string()
                ),
            ],
            "快照必须在请求回填后写入，不能留下空标签"
        );

        // 标签名称为空时，二级标签要回退到绑定记录的名称，
        // 不能退化成通用的「API 请求」。
        let second_tab = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| {
                    matches!(&tab.kind, TabKind::HttpRequest(request) if request.url == "https://example.com/users")
                })
                .map(|tab| tab.id)
                .expect("第二个请求标签")
        });
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(
                    AppCommand::SetHttpRequestName {
                        tab_id: second_tab,
                        name: None,
                    },
                    cx,
                );
            });
        });
        let fallback_names = cx.update(|_, cx| {
            let app = view.read(cx);
            http_tab_saved_names(app, app.controller.state())
        });
        assert_eq!(
            fallback_names.get(&second_tab).map(String::as_str),
            Some("用户详情"),
            "名称为空时必须用绑定记录的名称兜底"
        );
    }

    #[gpui::test]
    fn active_environment_is_restored_on_startup(cx: &mut TestAppContext) {
        let mut settings = seeded_settings("http://127.0.0.1:1");
        settings.http_active_environment_id = Some("env-e2e".into());
        let (view, _storage, _cx) = launch_app(cx, settings);
        _cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).http_active_environment.as_deref(),
                Some("env-e2e"),
                "启动时必须恢复已保存的当前环境"
            );
        });
    }

    #[gpui::test]
    fn active_environment_is_substituted_into_the_real_request(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = seeded_settings(&base_url);
        let (view, storage, cx) = launch_app(cx, settings);

        // 顶栏切到 API 模块：没有请求标签时新建一个。
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        // HTTP 标签必须自成一级分组；旧实现无作用域时会漏进当前数据库的二级行。
        cx.update(|_, cx| {
            let state = view.read(cx).controller.state();
            let http_tab = state
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .expect("HTTP 标签");
            assert_eq!(tab_first_level_scope(http_tab), Some(FirstLevelScope::Http));
            assert!(
                !tab_matches_workspace_scope(
                    http_tab,
                    Some(&FirstLevelScope::Database(TabWorkspace {
                        connection_id: fluxdb_core::ConnectionId(1),
                        database: "community".into(),
                    }))
                ),
                "API 请求不得落进 community 的二级行"
            );
            assert_eq!(
                first_level_tab_groups(state)
                    .iter()
                    .filter(|group| matches!(group, WorkspaceTabGroup::Http { .. }))
                    .count(),
                1,
                "所有 API 请求只应聚合出一个一级标签"
            );
        });
        assert!(
            redraw_and_bounds(cx, selector(format!("first-level-tab:{}", tab_id.0))).is_some(),
            "一级行必须有独立的 API 请求入口"
        );
        // 侧边栏跟随模块：显示 API 面板与当前请求行，而不是连接树。
        assert!(
            redraw_and_bounds(cx, "http-sidebar").is_some(),
            "活动标签是 API 请求时，侧边栏必须切到 API 面板"
        );
        assert!(
            redraw_and_bounds(cx, "http-sidebar-filter").is_some(),
            "API 侧边栏必须显示集合过滤器"
        );

        // 环境选择器固定在 API 一级标签行右端，只在 API 作用域出现。
        assert!(
            redraw_and_bounds(cx, "http-env-selector-trigger").is_some(),
            "API 作用域必须显示环境选择器"
        );
        // 展开 → 选中 e2e 环境。
        click(
            cx,
            "环境选择器",
            selector("http-env-selector-trigger".into()),
        );
        click(cx, "环境选项", selector("http-env-option:env-e2e".into()));
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).http_active_environment.as_deref(),
                Some("env-e2e"),
                "顶栏选择后当前环境必须生效"
            );
        });
        assert_eq!(
            storage
                .load_settings()
                .expect("reload settings")
                .http_active_environment_id
                .as_deref(),
            Some("env-e2e"),
            "当前环境 id 必须落盘，重启后才能恢复"
        );

        // 方法切到 POST（带回显请求体），填模板 URL / 请求头 / 请求体。
        click(
            cx,
            "方法下拉",
            selector(format!("http-method-trigger:{}", tab_id.0)),
        );
        click(
            cx,
            "POST 方法",
            selector(format!("http-method:POST:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("URL 输入框必须已创建")
            },
            "{{base}}/hello/{{who}}",
        );
        // 请求头表格默认没有行；先切到请求头分区，再点表格底部「添加请求头」行创建一行。
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "添加请求头行",
            selector(format!("http-header-add-row:{}", tab_id.0)),
        );
        // 请求头表格行输入要实时写回发送链路使用的文本。
        type_input(
            cx,
            &view,
            |app| {
                app.http_header_key_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("请求头 Key 输入框必须已创建")
            },
            "X-Table",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_header_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("请求头 Value 输入框必须已创建")
            },
            "row",
        );
        let table_headers = cx.update(|_, cx| {
            view.read(cx)
                .http_headers_inputs
                .get(&tab_id)
                .cloned()
                .expect("请求头输入框必须已创建")
                .read(cx)
                .value()
                .to_string()
        });
        assert!(
            table_headers.contains("X-Table: row"),
            "表格行应写回请求头文本: {table_headers}"
        );
        // 请求头表格右上角的批量编辑入口。
        click(
            cx,
            "批量编辑请求头",
            selector(format!("http-header-bulk:{}", tab_id.0)),
        );
        type_textarea(
            cx,
            &view,
            |app| {
                app.http_headers_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("请求头输入框必须已创建")
            },
            "X-Token: {{token}}",
        );
        // 「表格」切回表格视图：解析回行后文本不能丢。
        click(
            cx,
            "切回表格",
            selector(format!("http-header-table-toggle:{}", tab_id.0)),
        );
        let headers_text = cx.update(|_, cx| {
            view.read(cx)
                .http_headers_inputs
                .get(&tab_id)
                .cloned()
                .expect("请求头输入框必须已创建")
                .read(cx)
                .value()
                .to_string()
        });
        assert!(
            headers_text.contains("X-Token: {{token}}"),
            "批量编辑切回表格后请求头文本不应丢失: {headers_text}"
        );
        // 请求体分区是标签页，切过去后输入框才会挂载到窗口。
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("请求体输入框必须已创建")
            },
            "{\"who\":\"{{who}}\"}",
        );

        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));

        // 真实服务收到请求：路径、密钥请求头、请求体都必须已替换。
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("本地服务必须收到请求");
        assert!(raw.starts_with("POST /hello/alice HTTP/1.1"), "{raw}");
        assert!(
            raw.to_ascii_lowercase().contains("x-token: tok-123"),
            "密钥变量未替换：{raw}"
        );
        assert!(raw.contains("{\"who\":\"alice\"}"), "请求体未替换：{raw}");
        // 自动请求头必须真实上线，界面展示与发送内容一致。
        let lower = raw.to_ascii_lowercase();
        for expected in [
            "cache-control: no-cache",
            "connection: keep-alive",
            "user-agent: fluxdb/",
            "accept: */*",
            "accept-encoding: gzip",
        ] {
            assert!(lower.contains(expected), "缺少自动请求头 {expected}：{raw}");
        }

        // 响应回到标签页状态。
        let body = wait_until(cx, "响应落地", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.response.as_ref(),
                        _ => None,
                    })
                    .map(|response| response.body.clone())
            })
        });
        assert_eq!(body, "pong");

        // 历史加密落库：请求/响应内容都不可在 SQLite 里读到明文。
        let history = storage.load_http_history().expect("load http history");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, 200);
        assert_eq!(history[0].response_body, "pong");
        assert_eq!(history[0].method, "POST");
        let history_id = history[0].id.clone();
        let db = std::fs::read(storage.root_dir().join("fluxdb.sqlite")).expect("sqlite db");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("tok-123"));
        assert!(!db_text.contains("pong"));
        click(
            cx,
            "打开历史记录",
            selector(format!("http-history:{}", history_id)),
        );
        let replayed = wait_until(cx, "历史回放落地", |cx| {
            cx.update(|_, cx| {
                let state = view.read(cx).controller.state();
                let tabs = state
                    .tabs
                    .iter()
                    .filter_map(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => Some(request),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                (tabs.len() > 1
                    && tabs
                        .iter()
                        .any(|request| request.response.as_ref().is_some_and(|r| r.body == "pong")))
                .then_some(())
            })
        });
        let _ = replayed;

        // 切回数据库模块：侧边栏换回连接树，API 标签仍保留。
        click(cx, "数据库模块", selector("topbar-database-module".into()));
        assert!(
            redraw_and_bounds(cx, "connection-browser").is_some(),
            "切回数据库模块后侧边栏必须显示连接树"
        );
        assert!(
            redraw_and_bounds(cx, "http-env-selector-trigger").is_none(),
            "数据库作用域不得出现 API 环境选择器"
        );
        let http_tabs = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .filter(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .count()
        });
        assert_eq!(http_tabs, 2, "模块切换不得关闭 API 标签");
    }

    #[gpui::test]
    fn auto_generated_headers_show_and_hide(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );

        // 默认折叠：8 行自动头不占表格空间。
        let host_row = selector(format!("http-header-auto:{}:host", tab_id.0));
        assert!(
            redraw_and_bounds(cx, host_row).is_none(),
            "默认应隐藏自动请求头"
        );

        // 点开后才渲染 Apifox 同款 8 个自动请求头。
        click(
            cx,
            "显示自动请求头",
            selector(format!("http-auto-headers-toggle:{}", tab_id.0)),
        );
        wait_until(cx, "自动请求头 Host 行", |cx| {
            redraw_and_bounds(cx, host_row)
        });
        wait_until(cx, "自动请求头 User-Agent 行", |cx| {
            redraw_and_bounds(
                cx,
                selector(format!("http-header-auto:{}:user-agent", tab_id.0)),
            )
        });
        // “添加请求头”在自动头上面：新行紧挨按钮向下追加，不会跑到自动头上面。
        let add_row = redraw_and_bounds(cx, selector(format!("http-header-add-row:{}", tab_id.0)))
            .expect("添加请求头行");
        let host = redraw_and_bounds(cx, host_row).expect("Host 行");
        assert!(
            add_row.origin.y < host.origin.y,
            "添加请求头行应位于自动头之上：{} vs {}",
            add_row.origin.y,
            host.origin.y
        );
        // 行数超过表格最大高度时必须产生可滚动范围，而不是被裁掉。
        let scroll = cx.update(|_, cx| {
            view.read(cx)
                .http_header_scrolls
                .get(&tab_id)
                .cloned()
                .expect("请求头表格必须挂滚动句柄")
        });
        assert!(
            scroll.max_offset().y > px(0.),
            "请求头表格内容超出高度时必须可滚动"
        );
    }

    #[gpui::test]
    fn unchecked_auto_header_is_not_sent(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        let (base_url, received) = spawn_echo_server();
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("URL 输入框必须已创建")
            },
            &format!("{base_url}/ping"),
        );
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "显示自动请求头",
            selector(format!("http-auto-headers-toggle:{}", tab_id.0)),
        );
        click(
            cx,
            "取消 User-Agent",
            selector(format!("http-header-auto-enabled:{}:user-agent", tab_id.0)),
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));

        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("本地服务必须收到请求");
        let lower = raw.to_ascii_lowercase();
        assert!(
            !lower.contains("user-agent:"),
            "取消勾选后不应发送 User-Agent：{raw}"
        );
        assert!(
            lower.contains("accept: */*"),
            "未取消的自动头仍应发送：{raw}"
        );
    }

    /// 四种请求体类型都要生成正确的正文与 Content-Type。
    #[gpui::test]
    fn body_types_serialize_and_set_content_type_on_wire(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        let (base_url, received) = spawn_echo_server_count(4);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url"),
            &format!("{base_url}/echo"),
        );
        click(
            cx,
            "方法选择器",
            selector(format!("http-method-trigger:{}", tab_id.0)),
        );
        click(
            cx,
            "POST 方法",
            selector(format!("http-method:POST:{}", tab_id.0)),
        );
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );

        // form-data：文本字段拼成 multipart，并自动带 boundary。
        click(
            cx,
            "form-data",
            selector(format!("http-body-kind:form_data:{}", tab_id.0)),
        );
        click(
            cx,
            "添加字段",
            selector(format!("http-body-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_name_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("字段名")
            },
            "user",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("字段值")
            },
            "alice",
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("form-data 请求");
        let lower = raw.to_ascii_lowercase();
        assert!(
            lower.contains("content-type: multipart/form-data; boundary="),
            "{raw}"
        );
        assert!(raw.contains("name=\"user\""), "{raw}");
        assert!(raw.contains("alice"), "{raw}");
        wait_send_done(cx, &view, tab_id);

        // urlencoded：键值按表单编码，Content-Type 自动切换。
        click(
            cx,
            "x-www-form-urlencoded",
            selector(format!("http-body-kind:urlencoded:{}", tab_id.0)),
        );
        click(
            cx,
            "添加字段",
            selector(format!("http-body-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_name_inputs
                    .get(&(tab_id, 1))
                    .cloned()
                    .expect("字段名")
            },
            "age",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_value_inputs
                    .get(&(tab_id, 1))
                    .cloned()
                    .expect("字段值")
            },
            "30",
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("urlencoded 请求");
        let lower = raw.to_ascii_lowercase();
        assert!(
            lower.contains("content-type: application/x-www-form-urlencoded"),
            "{raw}"
        );
        assert!(raw.contains("user=alice&age=30"), "{raw}");
        wait_send_done(cx, &view, tab_id);

        // raw + Text：正文原样发送，Content-Type 跟随语言。
        click(
            cx,
            "raw",
            selector(format!("http-body-kind:raw:{}", tab_id.0)),
        );
        click(
            cx,
            "Text 语言",
            selector(format!("http-body-language:text:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body input")
            },
            "hello raw",
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("raw 请求");
        let lower = raw.to_ascii_lowercase();
        assert!(lower.contains("content-type: text/plain"), "{raw}");
        assert!(raw.ends_with("hello raw"), "{raw}");
        wait_send_done(cx, &view, tab_id);

        // none：不发送正文，也不自动补 Content-Type。
        click(
            cx,
            "none",
            selector(format!("http-body-kind:none:{}", tab_id.0)),
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("none 请求");
        let lower = raw.to_ascii_lowercase();
        assert!(!lower.contains("content-type:"), "{raw}");
        assert!(!raw.contains("hello raw"), "{raw}");
    }

    /// raw 各语言各自保留正文：切到别的语言不应继承上一段文本，切回来要还原。
    #[gpui::test]
    fn raw_body_languages_keep_separate_text(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        let value = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body input")
                    .read(cx)
                    .value()
                    .to_string()
            })
        };
        click(
            cx,
            "XML 语言",
            selector(format!("http-body-language:xml:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body input")
            },
            "<root/>",
        );
        assert_eq!(value(cx), "<root/>");

        click(
            cx,
            "JSON 语言",
            selector(format!("http-body-language:json:{}", tab_id.0)),
        );
        assert_eq!(value(cx), "", "JSON 不应继承 XML 正文");
        type_editor(
            cx,
            &view,
            |app| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body input")
            },
            "{\"a\":1}",
        );

        click(
            cx,
            "切回 XML",
            selector(format!("http-body-language:xml:{}", tab_id.0)),
        );
        assert_eq!(value(cx), "<root/>", "切回 XML 必须还原自己的正文");
        click(
            cx,
            "切回 JSON",
            selector(format!("http-body-language:json:{}", tab_id.0)),
        );
        assert_eq!(value(cx), "{\"a\":1}", "切回 JSON 必须还原自己的正文");
    }

    /// raw JSON 正文实时校验：语法错误挂红色诊断，改对后清空。
    #[gpui::test]
    fn raw_body_json_shows_parse_diagnostic(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        let diagnostics = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body input")
                    .read(cx)
                    .diagnostics()
                    .map(|set| {
                        set.iter()
                            .map(|entry| entry.diagnostic.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
        };
        let pick = |app: &NavicatMain| {
            app.http_body_inputs
                .get(&tab_id)
                .cloned()
                .expect("body input")
        };

        // 缺逗号：serde_json 报错，编辑器应挂一条 Error 诊断。
        type_editor(cx, &view, pick, "{\"a\":1 \"b\":2}");
        let found = diagnostics(cx);
        assert_eq!(found.len(), 1, "语法错误应产生一条诊断");
        assert_eq!(
            found[0].severity,
            gpui_kit::base::input::DiagnosticSeverity::Error
        );
        assert!(
            !found[0].message.is_empty(),
            "诊断必须带 serde_json 的错误信息"
        );

        // 补上逗号：诊断清空。
        type_editor(cx, &view, pick, "{\"a\":1,\"b\":2}");
        assert!(diagnostics(cx).is_empty(), "合法 JSON 不应有诊断");
    }

    /// 切换批量编辑模式时，输入框占位提示要跟着变。
    #[gpui::test]
    fn param_bulk_placeholder_follows_mode(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        cx.update(|window, cx| {
            view.update(cx, |app, cx| app.http_param_bulk_open(tab_id, window, cx));
        });
        cx.run_until_parked();

        let mode = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_param_bulk_modal
                    .as_ref()
                    .expect("批量编辑弹框")
                    .mode
            })
        };
        assert_eq!(mode(cx), HttpParamBulkMode::Comma);

        click(cx, "等号模式", selector("http-param-bulk-equals".into()));
        assert_eq!(mode(cx), HttpParamBulkMode::Equals);

        click(cx, "冒号模式", selector("http-param-bulk-colon".into()));
        assert_eq!(mode(cx), HttpParamBulkMode::Colon);

        // 每个模式的占位提示必须是不同的 key，否则切模式后提示不跟着变。
        assert_ne!(
            HttpParamBulkMode::Comma.format_key(),
            HttpParamBulkMode::Colon.format_key()
        );
        assert_ne!(
            HttpParamBulkMode::Colon.format_key(),
            HttpParamBulkMode::Equals.format_key()
        );
    }

    fn wait_send_done(cx: &mut VisualTestContext, view: &gpui::Entity<NavicatMain>, tab_id: TabId) {
        wait_until(cx, "发送完成", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => (!request.sending).then_some(()),
                        _ => None,
                    })
            })
        });
    }

    /// 起一个只接受一次请求的本地服务，返回地址与请求头文本（含请求行）。
    fn capture_one_request() -> (std::net::SocketAddr, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind server");
        let address = listener.local_addr().expect("local addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            }
            let head = String::from_utf8_lossy(&raw).to_string();
            let _ = tx.send(head);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            );
        });
        (address, rx)
    }

    /// 请求体编辑器右上角浮层：Cmd+F 查找、Cmd+Shift+F 替换，替换写回正文。
    #[gpui::test]
    fn body_editor_floating_search_and_replace(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| app.http_body_inputs.get(&tab_id).cloned().expect("body"),
            "fluxdb fluxdb",
        );

        let focus_body = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |app, cx| {
                    app.http_body_inputs
                        .get(&tab_id)
                        .cloned()
                        .expect("请求体编辑器")
                        .update(cx, |body, cx| body.focus(window, cx));
                });
                window.draw(cx).clear(cx);
            });
        };
        let overlay_state = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let app = view.read(cx);
                (
                    app.http_body_search_open
                        .get(&tab_id)
                        .copied()
                        .unwrap_or(false),
                    app.http_body_search_replace_mode
                        .get(&tab_id)
                        .copied()
                        .unwrap_or(false),
                )
            })
        };

        focus_body(cx);
        #[cfg(target_os = "macos")]
        cx.simulate_keystrokes("cmd-f");
        #[cfg(not(target_os = "macos"))]
        cx.simulate_keystrokes("ctrl-f");
        cx.run_until_parked();
        assert_eq!(overlay_state(cx), (true, false), "Cmd+F 应打开查找浮层");
        assert!(
            redraw_and_bounds(cx, selector(format!("http-body-search:{}", tab_id.0))).is_some(),
            "查找浮层应渲染在请求体右上角"
        );

        type_input(
            cx,
            &view,
            |app| {
                app.http_body_search_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("查找框")
            },
            "fluxdb",
        );
        let matches = cx.update(|_, cx| {
            view.read(cx)
                .http_body_inputs
                .get(&tab_id)
                .expect("body")
                .read(cx)
                .search_session()
                .matcher
                .len()
        });
        assert_eq!(matches, 2, "查找框输入后应实时高亮 2 处");

        #[cfg(target_os = "macos")]
        cx.simulate_keystrokes("cmd-shift-f");
        #[cfg(not(target_os = "macos"))]
        cx.simulate_keystrokes("ctrl-h");
        cx.run_until_parked();
        assert_eq!(overlay_state(cx), (true, true), "Cmd+Shift+F 应展开替换行");

        type_input(
            cx,
            &view,
            |app| {
                app.http_body_search_replace_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("替换框")
            },
            "db",
        );
        click(
            cx,
            "全部替换",
            selector(format!("http-body-search-replace-all:{}", tab_id.0)),
        );
        let body = cx.update(|_, cx| {
            view.read(cx)
                .http_body_inputs
                .get(&tab_id)
                .expect("body")
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(body, "db db", "全部替换应写回正文");
    }

    /// 请求体类型与表单字段随加密保存请求往返。
    #[gpui::test]
    fn saved_request_keeps_body_kind_and_fields(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url"),
            "http://example.test/form",
        );
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        click(
            cx,
            "urlencoded",
            selector(format!("http-body-kind:urlencoded:{}", tab_id.0)),
        );
        click(
            cx,
            "添加字段",
            selector(format!("http-body-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_name_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("字段名")
            },
            "user",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("字段值")
            },
            "alice",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_description_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("字段说明")
            },
            "登录账号",
        );
        click(cx, "保存请求", selector(format!("http-save:{}", tab_id.0)));
        let saved_id = wait_until(cx, "保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });
        let saved = storage
            .load_http_saved_requests()
            .expect("load saved requests");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].body_kind, "urlencoded");
        assert_eq!(saved[0].body_fields.len(), 1);
        assert_eq!(saved[0].body_fields[0].name, "user");
        assert_eq!(saved[0].body_fields[0].value, "alice");
        assert_eq!(saved[0].body_fields[0].description, "登录账号");
        assert!(saved[0].body_fields[0].enabled);

        // 解除当前标签绑定，点击侧边栏行时从存储新建标签回填。
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.http_tab_saved_id.remove(&tab_id);
            });
        });
        click(
            cx,
            "打开已保存请求",
            selector(format!("http-saved-request:{}", saved_id)),
        );
        wait_until(cx, "新标签打开", |cx| {
            cx.update(|_, cx| {
                let count = view
                    .read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .filter(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                    .count();
                (count > 1).then_some(())
            })
        });
        cx.update(|_, cx| {
            let app = view.read(cx);
            let new_tab_id = app
                .controller
                .state()
                .tabs
                .iter()
                .find_map(|tab| match &tab.kind {
                    TabKind::HttpRequest(_) if tab.id != tab_id => Some(tab.id),
                    _ => None,
                })
                .expect("新开的请求标签");
            assert_eq!(
                app.http_body_kinds.get(&new_tab_id),
                Some(&HttpBodyKind::Urlencoded)
            );
            assert_eq!(app.http_body_row_counts.get(&new_tab_id), Some(&1));
            assert_eq!(
                app.http_body_name_inputs
                    .get(&(new_tab_id, 0))
                    .map(|input| input.read(cx).value().to_string()),
                Some("user".to_string())
            );
            assert_eq!(
                app.http_body_value_inputs
                    .get(&(new_tab_id, 0))
                    .map(|input| input.read(cx).value().to_string()),
                Some("alice".to_string())
            );
            assert_eq!(
                app.http_body_description_inputs
                    .get(&(new_tab_id, 0))
                    .map(|input| input.read(cx).value().to_string()),
                Some("登录账号".to_string())
            );
        });
    }

    #[gpui::test]
    fn inline_pre_script_rewrites_method_url_headers_and_body(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = seeded_settings(&base_url);
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("URL 输入框必须已创建")
            },
            &format!("{base_url}/before"),
        );
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("请求体输入框必须已创建")
            },
            "original-body",
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        add_custom_script(cx, tab_id, "pre");
        type_editor(
            cx,
            &view,
            |app| {
                app.http_pre_script_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("前置脚本编辑器必须已创建")
            },
            r#"pm.request.method = "PUT";
pm.request.url = pm.request.url.replace("/before", "/after");
pm.request.headers.upsert({ key: "X-Inline", value: "yes" });
pm.request.body.update("changed-body");"#,
        );

        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("本地服务必须收到请求");
        assert!(raw.starts_with("PUT /after HTTP/1.1"), "{raw}");
        assert!(
            raw.to_ascii_lowercase().contains("x-inline: yes"),
            "脚本写入的请求头未上线：{raw}"
        );
        assert!(raw.contains("changed-body"), "脚本改写的正文未上线：{raw}");
        let body = wait_until(cx, "响应落地", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.response.as_ref(),
                        _ => None,
                    })
                    .map(|response| response.body.clone())
            })
        });
        assert_eq!(body, "pong");

        // 代码分区改为只读编辑器：片段必须落到编辑器里，才能拖选、复制与 ⌘A。
        click(
            cx,
            "代码分区",
            selector(format!("http-response-section:code:{}", tab_id.0)),
        );
        let snippet = wait_until(cx, "代码分区片段", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_code_inputs
                    .get(&tab_id)
                    .map(|input| input.read(cx).value().to_string())
            })
        });
        assert!(
            snippet.contains("--request PUT") && snippet.contains("/after"),
            "代码分区应显示脚本改写后的实际请求：{snippet}"
        );
        assert!(
            snippet.contains("X-Inline: yes"),
            "代码分区应包含脚本写入的请求头：{snippet}"
        );
    }

    #[gpui::test]
    fn pre_request_script_reads_active_environment_variables(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = settings_with_var(&base_url, "who", "alice");
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("URL 输入框必须已创建")
            },
            &format!("{base_url}/env-script"),
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        add_custom_script(cx, tab_id, "pre");
        type_editor(
            cx,
            &view,
            |app| {
                app.http_pre_script_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("前置脚本编辑器必须已创建")
            },
            r#"console.log("env-value", pm.environment.get("who"));"#,
        );

        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("本地服务必须收到请求");
        wait_until(cx, "响应落地", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.response.is_some().then_some(()),
                        _ => None,
                    })
            })
        });
        cx.update(|_, cx| {
            let logs = view.read(cx).http_script_logs.get(&tab_id).cloned();
            let logs = logs.expect("前置脚本日志应进入控制台");
            assert!(
                logs.iter()
                    .any(|log| !log.post && log.message.contains("env-value alice")),
                "脚本必须能读到当前环境变量：{:?}",
                logs.iter().map(|log| log.message.as_str()).collect::<Vec<_>>()
            );
        });
    }

    #[gpui::test]
    fn inline_pre_script_can_send_auxiliary_request(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server_count(2);
        let settings = settings_with_var(&base_url, "base", &base_url);
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("URL 输入框必须已创建")
            },
            &format!("{base_url}/main"),
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        add_custom_script(cx, tab_id, "pre");
        type_editor(
            cx,
            &view,
            |app| {
                app.http_pre_script_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("前置脚本编辑器必须已创建")
            },
            r#"pm.sendRequest("{{base}}/csrf", function (err, res) {
  if (err) { throw new Error(err); }
  pm.request.headers.set("X-CSRF", res.text());
});"#,
        );

        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let auxiliary = match received.recv_timeout(std::time::Duration::from_secs(30)) {
            Ok(raw) => raw,
            Err(error) => {
                let message = cx.update(|_, cx| {
                    view.read(cx)
                        .app_message
                        .as_ref()
                        .map(|message| message.text.clone())
                });
                panic!("辅助请求必须先到达本地服务: {error}; message={message:?}");
            }
        };
        assert!(
            auxiliary.starts_with("GET /csrf HTTP/1.1"),
            "辅助请求地址未替换环境变量：{auxiliary}"
        );
        let main = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("主请求必须到达本地服务");
        assert!(main.starts_with("GET /main HTTP/1.1"), "{main}");
        assert!(
            main.to_ascii_lowercase().contains("x-csrf: pong"),
            "辅助请求结果未写入主请求头：{main}"
        );
    }

    #[gpui::test]
    fn saved_request_is_encrypted_and_reopens_with_original_values(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });

        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            "http://example.test/saved/:id",
        );
        let path_value_input = wait_until(cx, "路径变量表格", |cx| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            cx.update(|_, cx| {
                view.read(cx)
                    .http_path_param_inputs
                    .get(&(tab_id, "id".to_string()))
                    .map(|(value, _)| value.clone())
            })
        });
        type_input(cx, &view, move |_| path_value_input.clone(), "secret-path");
        // 请求头多行输入在批量编辑模式里：先进请求头分区，再点批量编辑。
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "批量编辑请求头",
            selector(format!("http-header-bulk:{}", tab_id.0)),
        );
        type_textarea(
            cx,
            &view,
            |app| {
                app.http_headers_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("headers input")
            },
            "Authorization: Bearer secret-header",
        );
        click(
            cx,
            "Body 分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body input")
            },
            "{\"password\":\"secret-body\"}",
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let inline_source = "pm.request.headers.set(\"X-Inline\", \"secret-inline-script\");";
        add_custom_script(cx, tab_id, "pre");
        type_editor(
            cx,
            &view,
            |app| {
                app.http_pre_script_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("前置脚本编辑器必须已创建")
            },
            inline_source,
        );
        let pre_script_id = create_library_script(
            cx,
            &view,
            "saved-script",
            "pm.variables.set(\"saved\", \"1\");",
        );
        add_selected_script(cx, tab_id, "pre", &pre_script_id);
        click(
            cx,
            "Auth 分区",
            selector(format!("http-request-section:auth:{}", tab_id.0)),
        );
        click(
            cx,
            "认证方式下拉",
            selector(format!("http-auth-kind-trigger:{}", tab_id.0)),
        );
        click(
            cx,
            "Bearer 认证",
            selector(format!("http-auth-kind:bearer:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_auth_inputs
                    .get(&(tab_id, fluxdb_app::http_auth_keys::TOKEN))
                    .cloned()
                    .expect("token input")
            },
            "secret-auth",
        );

        click(cx, "保存请求", selector(format!("http-save:{}", tab_id.0)));
        let saved_id = wait_until(cx, "保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });

        let saved = storage
            .load_http_saved_requests()
            .expect("load saved requests");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, saved_id);
        assert_eq!(saved[0].url, "http://example.test/saved/:id");
        assert_eq!(saved[0].headers, "Authorization: Bearer secret-header");
        assert_eq!(saved[0].body, "{\"password\":\"secret-body\"}");
        assert_eq!(saved[0].path_params.len(), 1);
        assert_eq!(saved[0].path_params[0].name, "id");
        assert_eq!(saved[0].path_params[0].value, "secret-path");
        assert_eq!(saved[0].collection, "");
        assert_eq!(saved[0].pre_request_scripts.len(), 2);
        assert!(saved[0].pre_request_scripts[0].script_id.is_empty());
        let selected = saved[0]
            .pre_request_scripts
            .iter()
            .find(|selection| !selection.script_id.is_empty())
            .expect("脚本库条目");
        assert_eq!(selected.script_id, pre_script_id);
        assert!(selected.enabled);
        assert_eq!(saved[0].pre_request_source, inline_source);
        assert_eq!(saved[0].auth_kind, "bearer");
        assert_eq!(
            saved[0]
                .auth_fields
                .get(fluxdb_app::http_auth_keys::TOKEN)
                .map(String::as_str),
            Some("secret-auth")
        );

        // 加密落库：SQLite 与 TOML 都不能出现请求头/请求体/鉴权明文。
        let db = std::fs::read(storage.root_dir().join("fluxdb.sqlite")).expect("sqlite");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("secret-header"));
        assert!(!db_text.contains("secret-body"));
        assert!(!db_text.contains("secret-auth"));
        assert!(!db_text.contains("secret-inline-script"));
        assert!(!db_text.contains("secret-path"));
        let config =
            std::fs::read_to_string(storage.root_dir().join("config.toml")).unwrap_or_default();
        assert!(!config.contains("secret-header"));
        assert!(!config.contains("secret-body"));

        // 内联重命名：行菜单 → 重命名 → 输入新名 → 保存，id 不变且密文记录同步更新。
        click(
            cx,
            "请求菜单",
            selector(format!("http-saved-request-menu:{}", saved_id)),
        );
        click(cx, "重命名菜单项", selector("http-menu-rename".into()));
        type_input(
            cx,
            &view,
            |app| app.http_saved_rename_input.clone(),
            "Renamed saved request",
        );
        click(
            cx,
            "确认重命名",
            selector(format!("http-saved-rename-confirm:{}", saved_id)),
        );
        let renamed = storage
            .load_http_saved_requests()
            .expect("load renamed requests");
        assert_eq!(renamed.len(), 1);
        assert_eq!(renamed[0].id, saved_id);
        assert_eq!(renamed[0].name, "Renamed saved request");
        cx.update(|_, cx| {
            assert!(
                view.read(cx).http_rename_target.is_none(),
                "提交重命名后应退出编辑态"
            );
        });

        // 从侧边栏打开已保存请求：解除当前标签的绑定后重新打开，新建标签并回填全部字段。
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.http_tab_saved_id.remove(&tab_id);
            });
        });
        click(
            cx,
            "打开已保存请求",
            selector(format!("http-saved-request:{}", saved_id)),
        );
        wait_until(cx, "新标签打开", |cx| {
            cx.update(|_, cx| {
                let state = view.read(cx).controller.state();
                let count = state
                    .tabs
                    .iter()
                    .filter(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                    .count();
                (count > 1).then_some(())
            })
        });
        let restored_path_value = wait_until(cx, "路径变量输入恢复", |cx| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            cx.update(|_, cx| {
                let app = view.read(cx);
                let new_tab_id = app.controller.state().tabs.iter().find_map(|tab| {
                    (tab.id != tab_id && matches!(tab.kind, TabKind::HttpRequest(_)))
                        .then_some(tab.id)
                })?;
                app.http_path_param_inputs
                    .get(&(new_tab_id, "id".to_string()))
                    .map(|(value, _)| value.read(cx).value().to_string())
            })
        });
        assert_eq!(restored_path_value, "secret-path");
        cx.update(|_, cx| {
            let app = view.read(cx);
            let state = app.controller.state();
            let tabs = state
                .tabs
                .iter()
                .filter_map(|tab| match &tab.kind {
                    TabKind::HttpRequest(request) => Some((tab.id, request)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(tabs.len(), 2);
            let (new_tab_id, request) = tabs
                .iter()
                .find(|(id, _)| *id != tab_id)
                .expect("新开的请求标签");
            assert_eq!(request.url, "http://example.test/saved/:id");
            assert_eq!(request.headers, "Authorization: Bearer secret-header");
            assert_eq!(request.body, "{\"password\":\"secret-body\"}");
            assert_eq!(
                app.http_tab_saved_id.get(new_tab_id).map(String::as_str),
                Some(saved_id.as_str())
            );
            let pre = app
                .http_pre_script_selections
                .get(new_tab_id)
                .expect("pre script selections");
            let selected = pre
                .iter()
                .find(|selection| !selection.script_id.is_empty())
                .expect("脚本库条目");
            assert_eq!(selected.script_id, pre_script_id);
            assert!(selected.enabled);
            let restored_source = app
                .http_pre_script_inputs
                .get(new_tab_id)
                .expect("pre script editor restored")
                .read(cx)
                .value()
                .to_string();
            assert_eq!(restored_source, inline_source);
            assert_eq!(
                app.http_auth_kind.get(new_tab_id).copied(),
                Some(fluxdb_app::HttpAuthKind::Bearer)
            );
            let token = app
                .http_auth_inputs
                .get(&(*new_tab_id, fluxdb_app::http_auth_keys::TOKEN))
                .expect("token input restored")
                .read(cx)
                .value()
                .to_string();
            assert_eq!(token, "secret-auth");
        });
    }

    #[gpui::test]
    fn restored_workspace_tab_keeps_saved_scripts(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let saved_id = "http-saved-restored".to_string();
        let inline_source = "pm.request.headers.set(\"X-Restored\", \"yes\");";
        let saved = fluxdb_core::SavedHttpRequest {
            id: saved_id.clone(),
            name: "restored".into(),
            kind: String::new(),
            method: "GET".into(),
            url: "https://example.test/restored".into(),
            host_override: None,
            headers: String::new(),
            body: String::new(),
            body_kind: String::new(),
            body_language: String::new(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: None,
            collection: String::new(),
            folder_id: None,
            sort_order: 0,
            pre_request_scripts: vec![fluxdb_core::HttpScriptSelection {
                script_id: "script-restored".into(),
                enabled: true,
            }],
            post_response_scripts: Vec::new(),
            pre_request_source: inline_source.into(),
            post_response_source: String::new(),
            auth_kind: String::new(),
            auth_fields: Default::default(),
            transport: Default::default(),
        };
        let snapshot = fluxdb_core::WorkspaceSnapshot {
            tabs: vec![fluxdb_core::WorkspaceTab::Http {
                title: "restored".into(),
                name: Some("restored".into()),
                saved_request_id: Some(saved_id.clone()),
                method: "GET".into(),
                url: "https://example.test/restored".into(),
                host_override: None,
                headers: String::new(),
                body: String::new(),
                transport: Default::default(),
            }],
            active: Some(0),
        };
        let (view, storage, cx) =
            launch_app_with_saved_requests(cx, settings, vec![saved], Some(snapshot));
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("恢复的 HTTP 标签")
        });
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let restored_source = wait_until(cx, "恢复的脚本编辑器", |cx| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            cx.update(|_, cx| {
                view.read(cx)
                    .http_pre_script_inputs
                    .get(&tab_id)
                    .map(|editor| editor.read(cx).value().to_string())
            })
        });
        assert_eq!(restored_source, inline_source);
        cx.update(|_, cx| {
            let selections = view
                .read(cx)
                .http_pre_script_selections
                .get(&tab_id)
                .expect("恢复的脚本库条目");
            assert_eq!(selections.len(), 2);
            assert!(selections[0].script_id.is_empty());
            assert_eq!(selections[1].script_id, "script-restored");
        });

        click(cx, "保存请求", selector(format!("http-save:{}", tab_id.0)));
        let saved = storage
            .load_http_saved_requests()
            .expect("load saved requests");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].pre_request_source, inline_source);
        assert_eq!(saved[0].pre_request_scripts.len(), 2);
        assert!(saved[0].pre_request_scripts[0].script_id.is_empty());
        assert_eq!(
            saved[0]
                .pre_request_scripts
                .iter()
                .find(|selection| !selection.script_id.is_empty())
                .map(|selection| selection.script_id.as_str()),
            Some("script-restored")
        );
    }

    #[gpui::test]
    fn auth_helper_writes_bearer_header_and_sends_it(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &base_url,
        );
        click(
            cx,
            "Auth 分区",
            selector(format!("http-request-section:auth:{}", tab_id.0)),
        );
        click(
            cx,
            "认证方式下拉",
            selector(format!("http-auth-kind-trigger:{}", tab_id.0)),
        );
        // 与 Postman 对齐：下拉必须包含全部鉴权类型。
        for (kind, _) in fluxdb_app::http_auth_kinds() {
            assert!(
                redraw_and_bounds(
                    cx,
                    selector(format!("http-auth-kind:{}:{}", kind.as_str(), tab_id.0))
                )
                .is_some(),
                "缺少鉴权类型 {}",
                kind.as_str()
            );
        }
        // 下拉必须向下弹出：菜单项在触发器下方。
        let trigger_bounds =
            redraw_and_bounds(cx, selector(format!("http-auth-kind-trigger:{}", tab_id.0)))
                .expect("触发器可见");
        let item_bounds =
            redraw_and_bounds(cx, selector(format!("http-auth-kind:bearer:{}", tab_id.0)))
                .expect("下拉项可见");
        assert!(
            item_bounds.origin.y > trigger_bounds.origin.y,
            "下拉应向下弹出: item={item_bounds:?} trigger={trigger_bounds:?}"
        );
        click(
            cx,
            "Bearer 认证",
            selector(format!("http-auth-kind:bearer:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_auth_inputs
                    .get(&(tab_id, fluxdb_app::http_auth_keys::TOKEN))
                    .cloned()
                    .expect("token input")
            },
            "tok-auth-helper",
        );

        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let wire = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server must receive request");
        assert!(
            wire.to_ascii_lowercase()
                .contains("authorization: bearer tok-auth-helper"),
            "auth header must reach the wire: {wire}"
        );
        wait_until(cx, "响应落地", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.response.as_ref(),
                        _ => None,
                    })
                    .map(|response| response.body.clone())
            })
        });

        // 右侧鉴权面板必须可滚动：OAuth 2.0 表单比面板高，面板封顶后滚轮能推进下方字段。
        view.update(cx, |app, cx| {
            app.http_auth_kind
                .insert(tab_id, fluxdb_app::HttpAuthKind::OAuth2);
            cx.notify();
        });
        let pane = wait_until(cx, "鉴权面板", |cx| {
            redraw_and_bounds(cx, selector(format!("http-auth-scroll:{}", tab_id.0)))
        });
        assert!(
            pane.size.height <= px(430.),
            "鉴权面板高度应封顶，不能随表单无限长: {pane:?}"
        );
        let field = |cx: &mut VisualTestContext, key: &str| {
            redraw_and_bounds(cx, selector(format!("http-auth-field:{key}:{}", tab_id.0)))
        };
        let before = field(cx, fluxdb_app::http_auth_keys::REDIRECT_URI).expect("回调地址字段可见");
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: pane.center(),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., -6.)),
            ..Default::default()
        });
        cx.run_until_parked();
        let after = field(cx, fluxdb_app::http_auth_keys::REDIRECT_URI).expect("回调地址字段可见");
        assert!(
            after.origin.y < before.origin.y,
            "滚轮应推动鉴权表单: before={before:?} after={after:?}"
        );
    }

    #[gpui::test]
    fn params_round_trip_from_url_to_wire(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{base_url}/search?a=one&b=two%20three"),
        );
        click(
            cx,
            "Params 分区",
            selector(format!("http-request-section:params:{}", tab_id.0)),
        );
        let loaded = cx.update(|_, cx| {
            let app = view.read(cx);
            let name = app
                .http_param_name_inputs
                .get(&(tab_id, 0))
                .expect("param key input")
                .read(cx)
                .value()
                .to_string();
            let value = app
                .http_param_value_inputs
                .get(&(tab_id, 0))
                .expect("param value input")
                .read(cx)
                .value()
                .to_string();
            (name, value)
        });
        assert_eq!(loaded, ("a".to_string(), "one".to_string()));
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param value input")
            },
            "changed space",
        );
        // 参数表格改动实时写回 URL（和 Postman 一致）。
        let live_url = cx.update(|_, cx| {
            view.read(cx)
                .http_url_inputs
                .get(&tab_id)
                .expect("url input")
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(
            live_url,
            format!("{base_url}/search?a=changed+space&b=two+three")
        );
        // 发送时再以表格为准重建一次，保证最终一致。
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let wire = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server must receive request");
        assert!(
            wire.contains("/search?a=changed+space&b=two+three"),
            "query must reach the wire: {wire}"
        );
    }

    #[gpui::test]
    fn param_value_templates_resolve_before_wire(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = settings_with_var(&base_url, "test", "124");
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{base_url}/search"),
        );
        click(
            cx,
            "Params 分区",
            selector(format!("http-request-section:params:{}", tab_id.0)),
        );
        click(
            cx,
            "添加参数行",
            selector(format!("http-param-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_name_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param name input")
            },
            "abc",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param value input")
            },
            "{{test}}",
        );
        // 环境变量已配置，参数值 chip 能解析出实际值；URL 输入框同步保留原始模板。
        let (resolved, raw) = cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                let url_input = app
                    .http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input");
                let raw = url_input.read(cx).value().to_string();
                let resolved = app
                    .http_template_segments(tab_id, "{{test}}", cx)
                    .into_iter()
                    .map(|segment| segment.text)
                    .collect::<String>();
                (resolved, raw)
            })
        });
        assert_eq!(resolved, "124");
        // 参数表格改动实时写回 URL，模板保持原样。
        assert_eq!(raw, format!("{base_url}/search?abc={{{{test}}}}"));
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let wire = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server must receive request");
        assert!(
            wire.contains("GET /search?abc=124 "),
            "param template must resolve on the wire: {wire}"
        );
        assert!(
            !wire.contains("%7B%7B"),
            "template must not reach the wire percent-encoded: {wire}"
        );
    }

    #[gpui::test]
    fn typing_double_brace_offers_environment_variables(cx: &mut TestAppContext) {
        let settings = settings_with_var("http://example.test", "test", "124");
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            "{{te",
        );
        let query = cx.update(|_, cx| {
            view.read(cx)
                .http_var_completion
                .as_ref()
                .map(|completion| completion.query.clone())
        });
        assert_eq!(query.as_deref(), Some("te"), "completion must be open");
        click(cx, "变量候选 test", selector("http-var-option:test".into()));
        let value = cx.update(|_, cx| {
            view.read(cx)
                .http_url_inputs
                .get(&tab_id)
                .expect("url input")
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(value, "{{test}}", "candidate must complete the token");
    }

    #[gpui::test]
    fn global_param_values_support_variables(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = settings_with_var(&base_url, "test", "124");
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.http_global_params = vec![HttpGlobalParam {
                    kind: HttpGlobalParamKind::Query,
                    name: "g".into(),
                    value: "{{test}}".into(),
                    enabled: true,
                    description: String::new(),
                }];
            });
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{base_url}/search"),
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let wire = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server must receive request");
        assert!(
            wire.contains("GET /search?g=124 "),
            "global param template must resolve on the wire: {wire}"
        );
    }

    #[gpui::test]
    fn undefined_header_variable_is_sent_literally(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = settings_with_var(&base_url, "test", "124");
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{base_url}/search"),
        );
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "添加请求头行",
            selector(format!("http-header-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_header_key_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("header key input")
            },
            "X-Table",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_header_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("header value input")
            },
            "{{nope}}",
        );
        let raw_headers = cx.update(|_, cx| {
            view.read(cx)
                .http_headers_inputs
                .get(&tab_id)
                .cloned()
                .expect("header textarea")
                .read(cx)
                .value()
                .to_string()
        });
        assert!(
            raw_headers.contains("X-Table: {{nope}}"),
            "header row must sync to raw text: {raw_headers}"
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let wire = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server must receive request");
        assert!(
            wire.to_ascii_lowercase().contains("x-table: {{nope}}"),
            "undefined variable must be sent literally: {wire}"
        );
    }

    #[gpui::test]
    fn param_name_value_description_editable(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        click(
            cx,
            "Params 分区",
            selector(format!("http-request-section:params:{}", tab_id.0)),
        );
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                let count = app.http_param_row_counts.entry(tab_id).or_insert(0);
                if *count == 0 {
                    *count = 1;
                }
                app.http_param_name_inputs
                    .entry((tab_id, 0))
                    .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
                app.http_param_value_inputs
                    .entry((tab_id, 0))
                    .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
                app.http_param_description_inputs
                    .entry((tab_id, 0))
                    .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
                cx.notify();
            });
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_name_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param name input")
            },
            "userId",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param value input")
            },
            "42",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_description_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param description input")
            },
            "user identifier",
        );
        let (name, value, description) = cx.update(|_, cx| {
            let app = view.read(cx);
            let read = |input: &gpui::Entity<InputState>| input.read(cx).value().to_string();
            (
                read(
                    app.http_param_name_inputs
                        .get(&(tab_id, 0))
                        .expect("param name input"),
                ),
                read(
                    app.http_param_value_inputs
                        .get(&(tab_id, 0))
                        .expect("param value input"),
                ),
                read(
                    app.http_param_description_inputs
                        .get(&(tab_id, 0))
                        .expect("param description input"),
                ),
            )
        });
        assert_eq!(name, "userId");
        assert_eq!(value, "42");
        assert_eq!(description, "user identifier");

        click(
            cx,
            "删除唯一参数行",
            selector(format!("http-param-remove:{}:0", tab_id.0)),
        );
        let count = cx.update(|_, cx| {
            view.read(cx)
                .http_param_row_counts
                .get(&tab_id)
                .copied()
                .unwrap_or(0)
        });
        assert_eq!(count, 0);
    }

    #[gpui::test]
    fn method_picker_trigger_grows_for_long_method(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        let trigger = selector(format!("http-method-trigger:{}", tab_id.0));
        let get_width = wait_until(cx, "GET 触发按钮", |cx| redraw_and_bounds(cx, trigger))
            .size
            .width;
        click(cx, "方法下拉", trigger);
        click(
            cx,
            "OPTIONS 方法",
            selector(format!("http-method:OPTIONS:{}", tab_id.0)),
        );
        let options_width = wait_until(cx, "OPTIONS 触发按钮", |cx| {
            redraw_and_bounds(cx, trigger)
        })
        .size
        .width;
        assert!(
            options_width > get_width,
            "OPTIONS 比 GET 长，触发按钮必须自适应变宽（GET {get_width:?}，OPTIONS {options_width:?}）"
        );
        let method = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find_map(|tab| match &tab.kind {
                    TabKind::HttpRequest(request) => Some(request.method),
                    _ => None,
                })
                .expect("HTTP tab")
        });
        assert_eq!(method, fluxdb_app::HttpMethod::Options);
    }

    #[gpui::test]
    fn split_path_uses_environment_host(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let mut settings = seeded_settings(&base_url);
        settings.http_active_environment_id = Some("env-e2e".into());
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            "/hello",
        );
        click(
            cx,
            "Params 分区",
            selector(format!("http-request-section:params:{}", tab_id.0)),
        );
        click(
            cx,
            "添加参数行",
            selector(format!("http-param-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_name_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param name input")
            },
            "who",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_param_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("param value input")
            },
            "{{who}}",
        );
        // chip 展示值与发送一致：参数值里的变量按当前作用域展开。
        let preview = cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.http_template_segments(tab_id, "{{who}}", cx)
                    .into_iter()
                    .map(|segment| segment.text)
                    .collect::<String>()
            })
        });
        assert_eq!(preview, "alice", "chip must resolve the variable");
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let wire = received
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server must receive split-path request");
        assert!(wire.contains("GET /hello"), "wire: {wire}");
    }

    #[gpui::test]
    fn custom_host_survives_environment_switch(cx: &mut TestAppContext) {
        let (env_base, _env_received) = spawn_echo_server();
        let (custom_base, custom_received) = spawn_echo_server();
        let mut settings = seeded_settings(&env_base);
        settings.http_active_environment_id = Some("env-e2e".into());
        settings.http_environments.push(HttpEnvironment {
            id: "env-other".into(),
            name: "other".into(),
            base_url: env_base.clone(),
            variables: Vec::new(),
        });
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            "/custom",
        );
        // 渲染一次，Host 输入才会创建。
        let _ = wait_until(cx, "Host 输入框", |cx| {
            redraw_and_bounds(cx, selector(format!("http-host-input:{}", tab_id.0)))
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_host_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("host input")
            },
            &custom_base,
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let wire = custom_received
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("custom host must receive request");
        assert!(wire.contains("GET /custom"), "wire: {wire}");

        // 右上角切环境：自定义 Host 不能被环境覆盖。
        click(
            cx,
            "环境选择器",
            selector("http-env-selector-trigger".into()),
        );
        click(
            cx,
            "另一个环境",
            selector("http-env-option:env-other".into()),
        );
        let (active, host) = cx.update(|_, cx| {
            let app = view.read(cx);
            (
                app.http_active_environment.clone(),
                app.http_host_inputs
                    .get(&tab_id)
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default(),
            )
        });
        assert_eq!(active.as_deref(), Some("env-other"));
        assert_eq!(host, custom_base);

        // Host 下拉选环境：右上角当前环境同步，Host 恢复跟随环境。
        click(
            cx,
            "Host 环境下拉",
            selector(format!("http-host-trigger:{}", tab_id.0)),
        );
        click(
            cx,
            "Host 下拉里的原环境",
            selector("http-host-option:env-e2e".into()),
        );
        let (active, host) = cx.update(|_, cx| {
            let app = view.read(cx);
            (
                app.http_active_environment.clone(),
                app.http_host_inputs
                    .get(&tab_id)
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default(),
            )
        });
        assert_eq!(active.as_deref(), Some("env-e2e"));
        assert_eq!(host, env_base);
    }

    #[gpui::test]
    fn nested_collection_tree_collapses_and_expands(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        // 直接注入一条带路径的已保存请求验证树渲染（集合创建另有用例覆盖）。
        let saved_id = "http-saved-nested".to_string();
        let team_id = "http-folder-team".to_string();
        let auth_id = "http-folder-auth".to_string();
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.http_folders.push(fluxdb_core::HttpFolder {
                    id: team_id.clone(),
                    parent_id: None,
                    name: "Team".into(),
                    sort_order: 0,
                });
                app.http_folders.push(fluxdb_core::HttpFolder {
                    id: auth_id.clone(),
                    parent_id: Some(team_id.clone()),
                    name: "Auth".into(),
                    sort_order: 0,
                });
                app.http_saved_requests.push(fluxdb_core::SavedHttpRequest {
                    id: saved_id.clone(),
                    name: "nested".into(),
                    kind: String::new(),
                    method: "GET".into(),
                    url: "https://example.com/nested".into(),
                    host_override: None,
                    headers: String::new(),
                    body: String::new(),
                    body_kind: String::new(),
                    body_language: String::new(),
                    body_fields: Vec::new(),
                    path_params: Vec::new(),
                    environment_id: None,
                    collection: "Team/Auth".into(),
                    folder_id: Some(auth_id.clone()),
                    sort_order: 0,
                    pre_request_scripts: Vec::new(),
                    post_response_scripts: Vec::new(),
                    pre_request_source: String::new(),
                    post_response_source: String::new(),
                    auth_kind: String::new(),
                    auth_fields: Default::default(),
                    transport: Default::default(),
                });
                cx.notify();
            });
        });
        let folder = selector(format!("http-folder:{auth_id}"));
        let request = selector(format!("http-saved-request:{saved_id}"));
        assert!(redraw_and_bounds(cx, folder).is_some());
        assert!(redraw_and_bounds(cx, request).is_some());
        type_input(cx, &view, |app| app.http_sidebar_filter.clone(), "no-match");
        assert!(redraw_and_bounds(cx, request).is_none());
        type_input(cx, &view, |app| app.http_sidebar_filter.clone(), "nested");
        assert!(redraw_and_bounds(cx, request).is_some());
        type_input(cx, &view, |app| app.http_sidebar_filter.clone(), "");
        click(cx, "折叠文件夹", folder);
        assert!(redraw_and_bounds(cx, request).is_none());
        click(cx, "展开文件夹", folder);
        assert!(redraw_and_bounds(cx, request).is_some());
    }

    #[gpui::test]
    fn sidebar_creates_folder_and_request_inside(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);

        click_collection_action(cx, "新建文件夹", selector("http-new-folder".into()));
        type_input(cx, &view, |app| app.http_collection_input.clone(), "Team");
        click(cx, "确认文件夹", selector("http-collection-add".into()));
        let folder_id = wait_until(cx, "文件夹落库", |_| {
            storage
                .load_http_folders()
                .ok()
                .and_then(|folders| folders.first().map(|folder| folder.id.clone()))
        });
        let folder = selector(format!("http-folder:{folder_id}"));
        assert!(redraw_and_bounds(cx, folder).is_some());
        let folders = storage.load_http_folders().expect("folders");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "Team");
        assert_eq!(folders[0].parent_id, None);

        // 从集合菜单新建文件夹不受当前聚焦文件夹影响，固定落在集合最外层。
        click_collection_action(cx, "新建文件夹", selector("http-new-folder".into()));
        type_input(cx, &view, |app| app.http_collection_input.clone(), "Root");
        click(cx, "确认文件夹", selector("http-collection-add".into()));
        let folders = wait_until(cx, "第二个文件夹落库", |_| {
            storage
                .load_http_folders()
                .ok()
                .filter(|folders| folders.len() == 2)
        });
        let root = folders
            .iter()
            .find(|folder| folder.name == "Root")
            .expect("集合菜单新建的文件夹");
        assert_eq!(root.parent_id, None);

        // 文件夹行内 + 新建请求，保存后应落到该文件夹。
        let existing: Vec<TabId> = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect()
        });
        click(
            cx,
            "文件夹内新建请求",
            selector(format!("http-folder-new:{folder_id}")),
        );
        let tab_id = wait_until(cx, "新请求标签", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| {
                        matches!(tab.kind, TabKind::HttpRequest(_)) && !existing.contains(&tab.id)
                    })
                    .map(|tab| tab.id)
            })
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url"),
            "http://example.test/ping",
        );
        click(cx, "保存请求", selector(format!("http-save:{}", tab_id.0)));
        let saved_id = wait_until(cx, "保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });
        let saved = storage.load_http_saved_requests().expect("saved");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].collection, "Team");
        assert_eq!(saved[0].folder_id.as_deref(), Some(folder_id.as_str()));
        assert!(
            redraw_and_bounds(cx, selector(format!("http-saved-request:{saved_id}"))).is_some()
        );
    }

    /// 文件夹菜单把 WebSocket 收进「其他类型接口」，首次保存落到该文件夹。
    #[gpui::test]
    fn folder_menu_adds_websocket_under_other_and_saves_into_folder(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        click_collection_action(cx, "新建文件夹", selector("http-new-folder".into()));
        type_input(cx, &view, |app| app.http_collection_input.clone(), "Team");
        click(cx, "确认文件夹", selector("http-collection-add".into()));
        let folder_id = wait_until(cx, "文件夹落库", |_| {
            storage
                .load_http_folders()
                .ok()
                .and_then(|folders| folders.first().map(|folder| folder.id.clone()))
        });
        click(
            cx,
            "文件夹菜单",
            selector(format!("http-folder-menu:{folder_id}")),
        );
        assert!(redraw_and_bounds(cx, "http-menu-new-request-here").is_some());
        let other = wait_until(cx, "其他类型接口", |cx| {
            redraw_and_bounds(cx, "http-menu-add-other")
        })
        .center();
        cx.simulate_mouse_move(other, None, Modifiers::default());
        cx.run_until_parked();
        assert!(redraw_and_bounds(cx, "http-menu-add-websocket").is_some());
        click(
            cx,
            "添加 WebSocket",
            selector("http-menu-add-websocket".into()),
        );
        let tab_id = wait_until(cx, "WebSocket 标签打开", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| matches!(tab.kind, TabKind::WebSocket(_)))
                    .map(|tab| tab.id)
            })
        });
        assert_eq!(
            cx.update(|_, cx| view.read(cx).http_pending_folders.get(&tab_id).cloned()),
            Some(Some(folder_id.clone()))
        );
        click(
            cx,
            "保存 WebSocket",
            selector(format!("websocket-save:{}", tab_id.0)),
        );
        let saved = wait_until(cx, "WebSocket 保存完成", |_| {
            storage
                .load_http_saved_requests()
                .ok()
                .filter(|requests| !requests.is_empty())
        });
        assert_eq!(saved.len(), 1);
        assert!(saved[0].is_websocket());
        assert_eq!(saved[0].folder_id.as_deref(), Some(folder_id.as_str()));
    }

    /// Settings 分区填写的代理地址必须真的用于本次发送。
    #[gpui::test]
    fn proxy_setting_routes_request_through_proxy(cx: &mut TestAppContext) {
        let (proxy_url, received) = spawn_proxy_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url"),
            "http://example.test/proxy-path",
        );
        click(
            cx,
            "设置分区",
            selector(format!("http-request-section:settings:{}", tab_id.0)),
        );
        // 新请求默认继承全局网络配置；关闭后才能编辑并使用请求自身的代理。
        click(
            cx,
            "关闭全局网络配置",
            selector(format!("http-transport-use-global:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_transport_text_inputs
                    .get(&(tab_id, HttpTransportText::ProxyUrl))
                    .cloned()
                    .expect("代理输入框必须已创建")
            },
            &proxy_url,
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("代理必须收到请求");
        assert!(
            raw.starts_with("CONNECT example.test:80 ")
                || raw.starts_with("GET http://example.test/proxy-path "),
            "请求必须交给代理：{raw}"
        );
        assert_eq!(
            cx.update(|_, cx| {
                view.read(cx)
                    .http_transport_text_inputs
                    .get(&(tab_id, HttpTransportText::ProxyUrl))
                    .map(|input| input.read(cx).value().to_string())
            }),
            Some(proxy_url),
            "代理地址应保留在输入框"
        );
    }

    /// 全局网络配置经设置页落盘；新请求默认继承并真的走全局代理。
    #[gpui::test]
    fn global_network_settings_persist_and_apply_to_requests(cx: &mut TestAppContext) {
        let (proxy_url, received) = spawn_proxy_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url"),
            "http://example.test/global-proxy",
        );
        click(cx, "环境管理按钮", selector("http-env-manage".into()));
        click(
            cx,
            "全局网络分组",
            selector("http-env-sidebar:network".into()),
        );
        type_input(cx, &view, |app| app.http_network_proxy_input.clone(), &proxy_url);
        click(
            cx,
            "保存并关闭环境管理弹框",
            selector("http-env-manager-save-close".into()),
        );
        let saved = storage.load_settings().expect("reload settings");
        assert_eq!(saved.http_network.proxy_url, proxy_url);
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert_eq!(
                app.controller.state().settings.http_network.proxy_url,
                proxy_url,
                "全局设置必须进入控制器状态"
            );
            assert!(
                app.http_request_transport(tab_id).use_global,
                "新请求默认继承全局网络配置"
            );
        });

        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("全局代理必须收到请求");
        assert!(
            raw.starts_with("CONNECT example.test:80 ")
                || raw.starts_with("GET http://example.test/global-proxy "),
            "请求必须交给全局代理：{raw}"
        );
    }

    /// 文件夹菜单打开设置弹框，保存后配置落加密存储；鉴权字段随类型切换回填。
    #[gpui::test]
    fn folder_settings_modal_saves_shared_config(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let library_script_id =
            create_library_script(cx, &view, "sign", "module.exports = {};");
        click_collection_action(cx, "新建文件夹", selector("http-new-folder".into()));
        type_input(cx, &view, |app| app.http_collection_input.clone(), "Team");
        click(cx, "确认文件夹", selector("http-collection-add".into()));
        let folder_id = wait_until(cx, "文件夹落库", |_| {
            storage
                .load_http_folders()
                .ok()
                .and_then(|folders| folders.first().map(|folder| folder.id.clone()))
        });
        click(
            cx,
            "文件夹菜单",
            selector(format!("http-folder-menu:{folder_id}")),
        );
        click(
            cx,
            "文件夹设置",
            selector("http-menu-folder-settings".into()),
        );
        assert!(
            redraw_and_bounds(cx, "http-folder-settings-headers").is_some(),
            "文件夹设置弹框必须打开"
        );
        click(
            cx,
            "添加请求头",
            selector("http-folder-settings-add:headers".into()),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_folder_settings_modal
                    .as_ref()
                    .expect("设置弹框")
                    .header_rows[0]
                    .key
                    .clone()
            },
            "X-Team",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_folder_settings_modal
                    .as_ref()
                    .expect("设置弹框")
                    .header_rows[0]
                    .value
                    .clone()
            },
            "{{teamToken}}",
        );
        click(
            cx,
            "变量页签",
            selector("http-folder-settings-tab:variables".into()),
        );
        click(
            cx,
            "添加变量",
            selector("http-folder-settings-add:variables".into()),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_folder_settings_modal
                    .as_ref()
                    .expect("设置弹框")
                    .variable_rows[0]
                    .key
                    .clone()
            },
            "teamToken",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_folder_settings_modal
                    .as_ref()
                    .expect("设置弹框")
                    .variable_rows[0]
                    .value
                    .clone()
            },
            "abc",
        );
        click(
            cx,
            "鉴权页签",
            selector("http-folder-settings-tab:auth".into()),
        );
        click(
            cx,
            "鉴权类型",
            selector("http-folder-auth-kind-trigger".into()),
        );
        click(
            cx,
            "Bearer 鉴权",
            selector("http-folder-auth-kind:bearer".into()),
        );
        let token_input = wait_until(cx, "Bearer 字段", |cx| {
            redraw_and_bounds(cx, "http-folder-auth-field:token");
            cx.update(|_, cx| {
                view.read(cx)
                    .http_folder_settings_modal
                    .as_ref()
                    .and_then(|modal| modal.auth_fields.get("token").cloned())
            })
        });
        type_textarea(cx, &view, move |_| token_input.clone(), "team-secret");
        click(
            cx,
            "脚本页签",
            selector("http-folder-settings-tab:scripts".into()),
        );
        click(
            cx,
            "脚本库下拉",
            selector("http-folder-settings-script-library".into()),
        );
        click(
            cx,
            "插入脚本库脚本",
            selector(format!("http-folder-settings-script:pre:{library_script_id}")),
        );
        let pre_source = cx.update(|_, cx| {
            view.read(cx)
                .http_folder_settings_modal
                .as_ref()
                .expect("设置弹框")
                .pre_source
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(pre_source, "module.exports = {};");
        click(
            cx,
            "保存文件夹设置",
            selector("http-folder-settings-save".into()),
        );
        let saved = wait_until(cx, "文件夹设置落库", |_| {
            storage
                .load_http_folder_settings()
                .ok()
                .and_then(|settings| settings.get(&folder_id).cloned())
        });
        assert_eq!(saved.headers, "X-Team: {{teamToken}}");
        assert_eq!(saved.variables, "teamToken=abc");
        assert_eq!(saved.pre_request_source, "module.exports = {};");
        assert_eq!(saved.auth_kind, "bearer");
        assert_eq!(
            saved.auth_fields.get("token").map(String::as_str),
            Some("team-secret")
        );
        assert!(
            redraw_and_bounds(cx, "http-folder-settings-headers").is_none(),
            "保存后弹框应关闭"
        );
    }

    #[gpui::test]
    fn draft_request_stays_out_of_tree_and_discards_on_close(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let existing: Vec<TabId> = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect()
        });

        click_collection_action(cx, "添加 HTTP 接口", selector("http-new-request".into()));
        let draft_id = wait_until(cx, "草稿标签", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| {
                        matches!(tab.kind, TabKind::HttpRequest(_)) && !existing.contains(&tab.id)
                    })
                    .map(|tab| tab.id)
            })
        });
        cx.update(|_, cx| {
            assert!(
                view.read(cx).http_pending_folders.contains_key(&draft_id),
                "草稿标签必须记录保存落点"
            );
        });
        assert!(
            storage
                .load_http_saved_requests()
                .expect("requests")
                .is_empty(),
            "未保存的草稿不得写入文件夹"
        );

        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(AppCommand::CloseTabs(vec![draft_id]), cx);
            });
        });
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert!(!app.http_pending_folders.contains_key(&draft_id));
            assert_eq!(
                app.app_message.as_ref().map(|message| message.text.as_str()),
                Some("Discarded unsaved request")
            );
        });
        assert!(
            storage
                .load_http_saved_requests()
                .expect("requests after close")
                .is_empty()
        );
    }

    #[gpui::test]
    fn form_data_file_field_uploads_raw_bytes(cx: &mut TestAppContext) {
        let (base_url, requests) = spawn_echo_server();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let file_path = std::env::temp_dir().join(format!("fluxdb-e2e-upload-{nanos}.txt"));
        std::fs::write(&file_path, "upload-payload-正文").expect("write upload file");
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{base_url}/upload"),
        );
        click(
            cx,
            "方法下拉",
            selector(format!("http-method-trigger:{}", tab_id.0)),
        );
        click(
            cx,
            "POST 方法",
            selector(format!("http-method:POST:{}", tab_id.0)),
        );
        click(
            cx,
            "Body 分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        click(
            cx,
            "form-data 类型",
            selector(format!("http-body-kind:form_data:{}", tab_id.0)),
        );
        click(
            cx,
            "添加字段",
            selector(format!("http-body-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_name_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("字段名输入框")
            },
            "file",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_body_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("字段值输入框")
            },
            &file_path.display().to_string(),
        );
        // 原生文件选择框无法在无头测试中驱动；这里只预置已选文件，发送与读取走真实路径。
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.http_body_is_file.insert((tab_id, 0), true);
            });
        });
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        let raw = requests
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server received request");
        let _ = std::fs::remove_file(&file_path);
        assert!(
            raw.to_ascii_lowercase()
                .contains("content-type: multipart/form-data; boundary="),
            "{raw}"
        );
        assert!(raw.contains("name=\"file\""), "{raw}");
        assert!(raw.contains("filename=\"fluxdb-e2e-upload-"), "{raw}");
        assert!(
            raw.contains("Content-Type: application/octet-stream"),
            "文件段应使用默认 Content-Type：{raw}"
        );
        assert!(raw.contains("upload-payload-正文"), "{raw}");
    }

    #[gpui::test]
    fn binary_body_uploads_exact_file_bytes(cx: &mut TestAppContext) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind server");
        let address = listener.local_addr().expect("local addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break raw.len(),
                    Ok(read) => {
                        raw.extend_from_slice(&chunk[..read]);
                        if let Some(index) = raw.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            break index + 4;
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
            let _ = tx.send((head, raw[header_end..].to_vec()));
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            );
        });
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let file_path = std::env::temp_dir().join(format!("fluxdb-e2e-binary-{nanos}.bin"));
        let bytes = [0u8, 1, 2, 3, 0xff, 0xfe, b'x', 0, b'y'];
        std::fs::write(&file_path, bytes).expect("write binary body");
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("http://{address}/binary"),
        );
        click(
            cx,
            "方法下拉",
            selector(format!("http-method-trigger:{}", tab_id.0)),
        );
        click(
            cx,
            "POST 方法",
            selector(format!("http-method:POST:{}", tab_id.0)),
        );
        click(
            cx,
            "Body 分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        click(
            cx,
            "binary 类型",
            selector(format!("http-body-kind:binary:{}", tab_id.0)),
        );
        // 原生文件选择框无法无头驱动；预置路径后发送仍走真实文件读取。
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body editor")
                    .update(cx, |editor, cx| {
                        editor.set_value(file_path.display().to_string(), window, cx)
                    });
            });
        });
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        let (head, body) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server received request");
        let _ = std::fs::remove_file(&file_path);
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: application/octet-stream"),
            "{head}"
        );
        assert_eq!(body, bytes, "二进制请求体必须逐字节一致");
    }

    #[gpui::test]
    fn path_variables_table_resolves_and_encodes_segment(cx: &mut TestAppContext) {
        let (address, rx) = capture_one_request();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("http://{address}/users/:id/books"),
        );
        let value_input = wait_until(cx, "路径变量表格", |cx| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            cx.update(|_, cx| {
                view.read(cx)
                    .http_path_param_inputs
                    .get(&(tab_id, "id".to_string()))
                    .map(|(value, _)| value.clone())
            })
        });
        type_input(cx, &view, move |_| value_input.clone(), "a b/c");
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        let head = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server received request");
        let request_line = head.lines().next().unwrap_or_default();
        assert_eq!(
            request_line, "GET /users/a%20b%2Fc/books HTTP/1.1",
            "路径变量值必须按单个路径段编码：{head}"
        );
    }

    #[gpui::test]
    fn dynamic_variables_generate_once_per_send(cx: &mut TestAppContext) {
        let (address, rx) = capture_one_request();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("http://{address}/echo/:token"),
        );
        let value_input = wait_until(cx, "路径变量表格", |cx| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            cx.update(|_, cx| {
                view.read(cx)
                    .http_path_param_inputs
                    .get(&(tab_id, "token".to_string()))
                    .map(|(value, _)| value.clone())
            })
        });
        type_input(cx, &view, move |_| value_input.clone(), "{{$guid}}");
        // 请求头与路径里的动态变量共用一次发送的缓存，必须得到同一个 UUID。
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "批量编辑请求头",
            selector(format!("http-header-bulk:{}", tab_id.0)),
        );
        type_textarea(
            cx,
            &view,
            |app| {
                app.http_headers_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("headers input")
            },
            "X-Guid: {{$guid}}",
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        let head = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server received request");
        let token = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|target| target.strip_prefix("/echo/"))
            .expect("request target");
        let header = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("x-guid").then(|| value.trim())
            })
            .expect("X-Guid header");
        assert!(!token.contains("{{"), "{token}");
        assert_eq!(token.len(), 36, "guid 应为 UUID：{token}");
        assert_eq!(header, token, "同一请求内的动态变量必须复用");
    }

    #[gpui::test]
    fn unsaved_http_request_blocks_close_and_save_clears_dirty(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            "http://example.test/dirty",
        );
        cx.update(|_, cx| {
            let tab = view
                .read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .cloned()
                .expect("请求标签页");
            assert!(tab.dirty, "编辑请求后必须标记未保存");
        });

        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(AppCommand::CloseTab(tab_id), cx);
            });
        });
        cx.update(|_, cx| {
            let state = view.read(cx).controller.state();
            assert!(
                state.tabs.iter().any(|tab| tab.id == tab_id),
                "未保存的请求不能直接关闭"
            );
            assert_eq!(state.pending_dirty_tab_close, Some(tab_id));
        });
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(AppCommand::ConfirmCloseDirtyTab(tab_id), cx);
            });
        });
        cx.update(|_, cx| {
            assert!(
                !view
                    .read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .any(|tab| tab.id == tab_id),
                "确认后关闭标签页"
            );
        });

        click_collection_action(cx, "添加 HTTP 接口", selector("http-new-request".into()));
        let tab_id = wait_until(cx, "新草稿标签", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .rev()
                    .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                    .map(|tab| tab.id)
            })
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            "http://example.test/saved",
        );
        click(cx, "保存请求", selector(format!("http-save:{}", tab_id.0)));
        wait_until(cx, "保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });
        cx.update(|_, cx| {
            let tab = view
                .read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .cloned()
                .expect("请求标签页");
            assert!(!tab.dirty, "保存后必须清除未保存标记");
            view.update(cx, |app, cx| {
                app.dispatch(AppCommand::CloseTab(tab_id), cx);
            });
        });
        cx.update(|_, cx| {
            let state = view.read(cx).controller.state();
            assert!(
                !state.tabs.iter().any(|tab| tab.id == tab_id),
                "已保存请求关闭时不应再次拦截"
            );
            assert_eq!(state.pending_dirty_tab_close, None);
        });
    }

    #[gpui::test]
    fn breadcrumb_renames_draft_and_saved_request(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });

        // 草稿：面包屑改名后标签标题跟随，保存时使用该名称。
        click(
            cx,
            "请求名",
            selector(format!("http-request-title:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| app.http_title_input.clone(),
            "Draft name",
        );
        cx.simulate_keystrokes("enter");
        cx.update(|_, cx| {
            let app = view.read(cx);
            let tab = app
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .expect("tab");
            assert_eq!(crate::localized_tab_title(tab), "Draft name");
            assert!(app.http_title_edit.is_none());
        });

        click(cx, "保存请求", selector(format!("http-save:{}", tab_id.0)));
        let saved_id = wait_until(cx, "保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });
        let saved = storage.load_http_saved_requests().expect("saved");
        assert_eq!(saved[0].name, "Draft name");

        // 已保存：面包屑再次改名直接写回加密存储。
        click(
            cx,
            "请求名",
            selector(format!("http-request-title:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| app.http_title_input.clone(),
            "Saved name",
        );
        cx.simulate_keystrokes("enter");
        let renamed = wait_until(cx, "改名落库", |_| {
            storage
                .load_http_saved_requests()
                .ok()
                .and_then(|requests| {
                    requests
                        .iter()
                        .find(|request| request.id == saved_id)
                        .map(|request| request.name.clone())
                })
                .filter(|name| name == "Saved name")
        });
        assert_eq!(renamed, "Saved name");
        cx.update(|_, cx| {
            let tab = view
                .read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .expect("tab");
            assert_eq!(crate::localized_tab_title(tab), "Saved name");
        });
    }

    #[gpui::test]
    fn history_delete_and_two_step_clear(cx: &mut TestAppContext) {
        let (first_url, first_received) = spawn_echo_server();
        let (second_url, second_received) = spawn_echo_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &first_url,
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        first_received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("first server receives");
        let first_id = wait_until(cx, "第一条历史落库", |_| {
            storage
                .load_http_history()
                .ok()
                .and_then(|records| records.first().map(|record| record.id.clone()))
        });
        let first_row = selector(format!("http-history:{first_id}"));
        assert!(redraw_and_bounds(cx, first_row).is_some());
        click(
            cx,
            "删除历史",
            selector(format!("http-history-delete:{first_id}")),
        );
        assert!(
            storage
                .load_http_history()
                .expect("history after delete")
                .is_empty()
        );

        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &second_url,
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        second_received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("second server receives");
        let second_id = wait_until(cx, "第二条历史落库", |_| {
            storage
                .load_http_history()
                .ok()
                .and_then(|records| records.first().map(|record| record.id.clone()))
        });
        let second_row = selector(format!("http-history:{second_id}"));
        assert!(redraw_and_bounds(cx, second_row).is_some());
        click(cx, "清空历史", selector("http-history-clear".into()));
        assert!(redraw_and_bounds(cx, selector("http-history-clear-confirm".into())).is_some());
        click(
            cx,
            "取消清空",
            selector("http-history-clear-cancel".into()),
        );
        assert!(redraw_and_bounds(cx, selector("http-history-clear-confirm".into())).is_none());
        assert_eq!(
            storage
                .load_http_history()
                .expect("history after cancel")
                .len(),
            1
        );

        click(cx, "清空历史", selector("http-history-clear".into()));
        click(
            cx,
            "确认清空",
            selector("http-history-clear-confirm".into()),
        );
        assert!(
            storage
                .load_http_history()
                .expect("history after clear")
                .is_empty()
        );
        assert!(redraw_and_bounds(cx, second_row).is_none());
    }

    #[gpui::test]
    fn response_body_search_finds_matches_and_closes(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &base_url,
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives");
        wait_until(cx, "响应落地", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.response.as_ref(),
                        _ => None,
                    })
                    .map(|response| response.body.clone())
            })
        });

        click(
            cx,
            "响应体查找",
            selector(format!("http-response-search-toggle:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_response_search_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("search input")
            },
            "po",
        );
        let (label, case_insensitive, active) = cx.update(|_, cx| {
            let editor = view
                .read(cx)
                .http_response_body_inputs
                .get(&tab_id)
                .cloned()
                .expect("response body editor");
            let session = editor.read(cx).search_session();
            (
                session.matcher.label(),
                session.case_insensitive,
                session.is_active(),
            )
        });
        assert_eq!(label, "1/1");
        assert!(case_insensitive);
        assert!(active);

        click(
            cx,
            "区分大小写",
            selector(format!("http-response-search-case:{}", tab_id.0)),
        );
        let case_insensitive = cx.update(|_, cx| {
            view.read(cx)
                .http_response_body_inputs
                .get(&tab_id)
                .expect("response body editor")
                .read(cx)
                .search_session()
                .case_insensitive
        });
        assert!(!case_insensitive);

        click(
            cx,
            "关闭查找",
            selector(format!("http-response-search-close:{}", tab_id.0)),
        );
        let (open, active) = cx.update(|_, cx| {
            let app = view.read(cx);
            let active = app
                .http_response_body_inputs
                .get(&tab_id)
                .expect("response body editor")
                .read(cx)
                .search_session()
                .is_active();
            (app.http_response_search_open.contains(&tab_id), active)
        });
        assert!(!open);
        assert!(!active);
    }

    #[gpui::test]
    fn request_panel_drag_resizes_with_minimum(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        let handle_selector = selector(format!("http-request-panel-resize:{}", tab_id.0));
        let handle = wait_until(cx, "分隔条", |cx| redraw_and_bounds(cx, handle_selector)).center();
        let before = cx.update(|_, cx| {
            view.read(cx)
                .http_request_panel_heights
                .get(&tab_id)
                .copied()
                .unwrap_or(360.)
        });
        let down = handle + gpui::point(px(0.), px(80.));
        cx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(
            handle + gpui::point(px(0.), px(3.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.simulate_mouse_move(down, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(down, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        let after = cx.update(|_, cx| {
            view.read(cx)
                .http_request_panel_heights
                .get(&tab_id)
                .copied()
                .expect("拖拽后必须记录高度")
        });
        assert!(
            after >= before + 70.,
            "向下拖动后请求面板应变高：{before} -> {after}"
        );

        // 反向拖回顶部：受最小高度 160 约束。
        let handle = wait_until(cx, "分隔条", |cx| redraw_and_bounds(cx, handle_selector)).center();
        let up = gpui::point(handle.x, px(1.));
        cx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(
            handle + gpui::point(px(0.), px(-3.)),
            Some(MouseButton::Left),
            Modifiers::default(),
        );
        cx.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        let height = cx.update(|_, cx| {
            view.read(cx)
                .http_request_panel_heights
                .get(&tab_id)
                .copied()
                .expect("拖拽后必须记录高度")
        });
        assert_eq!(height, 160.);
    }

    #[gpui::test]
    fn cookies_are_encrypted_and_sent_back(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_cookie_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &base_url,
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("first server receives");
        let cookie_id = wait_until(cx, "Cookie 入库", |cx| {
            cx.update(|_, cx| {
                let cookies = &view.read(cx).http_cookies;
                (cookies.len() == 1).then(|| cookies[0].id.clone())
            })
        });
        let db = std::fs::read(storage.root_dir().join("fluxdb.sqlite")).expect("sqlite bytes");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("cookie-secret"));

        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let second = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("second server receives");
        assert!(
            second
                .to_ascii_lowercase()
                .contains("cookie: sid=cookie-secret"),
            "cookie must reach the wire: {second}"
        );

        click(cx, "环境管理", selector("http-env-manage".into()));
        click(
            cx,
            "Cookie 设置分区",
            selector("http-env-sidebar:cookies".into()),
        );
        let cookie_row = selector(format!("http-cookie-row:{cookie_id}"));
        assert!(redraw_and_bounds(cx, cookie_row).is_some());
        click(
            cx,
            "删除 Cookie",
            selector(format!("http-cookie-delete:{cookie_id}")),
        );
        assert!(
            storage
                .load_http_cookies()
                .expect("cookies after delete")
                .is_empty()
        );
        assert!(redraw_and_bounds(cx, cookie_row).is_none());
    }

    #[gpui::test]
    fn cookie_manager_adds_edits_and_sends_manual_cookie(cx: &mut TestAppContext) {
        let (base_url, requests) = spawn_echo_server_count(2);
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &base_url,
        );
        click(cx, "环境管理", selector("http-env-manage".into()));
        click(
            cx,
            "Cookie 设置分区",
            selector("http-env-sidebar:cookies".into()),
        );
        click(cx, "新增 Cookie", selector("http-cookie-add".into()));
        type_input(
            cx,
            &view,
            |app| {
                app.http_cookie_modal
                    .as_ref()
                    .expect("cookie modal")
                    .domain
                    .clone()
            },
            "127.0.0.1",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_cookie_modal
                    .as_ref()
                    .expect("cookie modal")
                    .name
                    .clone()
            },
            "manual",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_cookie_modal
                    .as_ref()
                    .expect("cookie modal")
                    .value
                    .clone()
            },
            "manual-secret",
        );
        click(cx, "保存 Cookie", selector("http-cookie-save".into()));
        let cookie_id = wait_until(cx, "手动 Cookie 入库", |cx| {
            cx.update(|_, cx| {
                let cookies = &view.read(cx).http_cookies;
                (cookies.len() == 1).then(|| cookies[0].id.clone())
            })
        });
        assert_eq!(cookie_id, "127.0.0.1|/|manual");
        assert_eq!(
            storage.load_http_cookies().expect("cookies after add").len(),
            1
        );
        let db_text = String::from_utf8_lossy(
            &std::fs::read(storage.root_dir().join("fluxdb.sqlite")).expect("sqlite bytes"),
        )
        .into_owned();
        assert!(!db_text.contains("manual-secret"));

        click(
            cx,
            "关闭环境管理",
            selector("http-env-manager-cancel".into()),
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        let first = requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("first server receives");
        assert!(
            first
                .to_ascii_lowercase()
                .contains("cookie: manual=manual-secret"),
            "manual cookie must reach the wire: {first}"
        );

        click(cx, "环境管理", selector("http-env-manage".into()));
        click(
            cx,
            "Cookie 设置分区",
            selector("http-env-sidebar:cookies".into()),
        );
        click(
            cx,
            "编辑 Cookie",
            selector(format!("http-cookie-edit:{cookie_id}")),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_cookie_modal
                    .as_ref()
                    .expect("cookie modal")
                    .value
                    .clone()
            },
            "manual-updated",
        );
        click(cx, "保存 Cookie", selector("http-cookie-save".into()));
        let stored = storage.load_http_cookies().expect("cookies after edit");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].value, "manual-updated");
        assert_eq!(stored[0].id, cookie_id);

        click(
            cx,
            "关闭环境管理",
            selector("http-env-manager-cancel".into()),
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        let second = requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("second server receives");
        assert!(
            second
                .to_ascii_lowercase()
                .contains("cookie: manual=manual-updated"),
            "edited cookie must replace the old value: {second}"
        );

        click(
            cx,
            "响应 Cookies 分区",
            selector(format!("http-response-section:cookies:{}", tab_id.0)),
        );
        click(
            cx,
            "管理 Cookie Jar",
            selector(format!("http-cookie-manage:{}", tab_id.0)),
        );
        assert!(
            redraw_and_bounds(cx, selector("http-cookies-settings".into())).is_some(),
            "响应区入口必须打开 Cookie 管理"
        );
        click(cx, "清空 Cookie", selector("http-cookie-clear".into()));
        assert_eq!(
            storage.load_http_cookies().expect("cookies after first clear").len(),
            1,
            "第一次点击只能进入确认态"
        );
        click(
            cx,
            "确认清空 Cookie",
            selector("http-cookie-clear-confirm".into()),
        );
        assert!(
            storage
                .load_http_cookies()
                .expect("cookies after confirm")
                .is_empty()
        );
    }

    #[gpui::test]
    fn request_settings_links_to_cookie_manager(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        click(
            cx,
            "请求设置分区",
            selector(format!("http-request-section:settings:{}", tab_id.0)),
        );
        click(
            cx,
            "管理 Cookie",
            selector(format!("http-cookie-manage-settings:{}", tab_id.0)),
        );
        assert!(
            redraw_and_bounds(cx, selector("http-cookies-settings".into())).is_some(),
            "请求设置入口必须打开 Cookie 管理"
        );
    }

    #[gpui::test]
    fn export_openapi_omits_values_and_import_restores_structure(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            "http://example.test/export",
        );
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "批量编辑请求头",
            selector(format!("http-header-bulk:{}", tab_id.0)),
        );
        type_textarea(
            cx,
            &view,
            |app| {
                app.http_headers_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("headers input")
            },
            "Authorization: Bearer export-secret\nX-Trace: trace-secret",
        );
        click(
            cx,
            "Body 分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| {
                app.http_body_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("body input")
            },
            "{\"password\":\"body-secret\"}",
        );
        click(cx, "保存", selector(format!("http-save:{}", tab_id.0)));
        let saved_id = wait_until(cx, "保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导出", selector("http-menu-export".into()));
        click(
            cx,
            "OpenAPI 3.0",
            selector("http-export-format:openapi-3.0".into()),
        );
        click(cx, "导出", selector("http-export-run".into()));
        let exported = export_to_path(cx, &storage.root_dir().join("api-openapi-3.0.json"));
        assert!(exported.contains("\"openapi\": \"3.0.3\""));
        assert!(exported.contains("\"/export\""));
        assert!(exported.contains("\"password\""));
        assert!(!exported.contains("Authorization"));
        assert!(!exported.contains("X-Trace"));
        assert!(!exported.contains("export-secret"));
        assert!(!exported.contains("trace-secret"));
        assert!(!exported.contains("body-secret"));

        // 默认 3.1 + YAML：版本号随格式切换，仍不含任何凭据或正文值。
        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导出", selector("http-menu-export".into()));
        click(cx, "YAML", selector("http-export-file:yaml".into()));
        click(cx, "导出", selector("http-export-run".into()));
        let yaml = export_to_path(cx, &storage.root_dir().join("api-openapi-3.1.yaml"));
        assert!(yaml.contains("openapi: 3.1.0"));
        assert!(!yaml.contains("export-secret"));
        assert!(!yaml.contains("body-secret"));

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导出", selector("http-menu-export".into()));
        click(cx, "Postman", selector("http-export-format:postman".into()));
        click(cx, "导出", selector("http-export-run".into()));
        let postman = export_to_path(cx, &storage.root_dir().join("api-postman.json"));
        assert!(postman.contains("getpostman.com"));
        assert!(postman.contains("\"method\": \""));
        assert!(postman.contains("http://example.test/export"));
        assert!(!postman.contains("export-secret"));
        assert!(!postman.contains("body-secret"));

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导出", selector("http-menu-export".into()));
        click(cx, "HTML", selector("http-export-format:html".into()));
        click(cx, "导出", selector("http-export-run".into()));
        let html = export_to_path(cx, &storage.root_dir().join("api-docs.html"));
        assert!(html.contains("<!doctype html>"));
        assert!(html.contains("/export"));
        assert!(!html.contains("export-secret"));
        assert!(!html.contains("body-secret"));

        click(
            cx,
            "请求菜单",
            selector(format!("http-saved-request-menu:{}", saved_id)),
        );
        click(cx, "删除请求", selector("http-menu-delete".into()));
        assert!(
            storage
                .load_http_saved_requests()
                .expect("requests after delete")
                .is_empty()
        );

        let import_path = storage.root_dir().join("import-openapi.json");
        std::fs::write(&import_path, &exported).expect("write import file");
        // 删除请求会关闭其标签；重新打开 API 模块以恢复侧边栏再导入。
        open_http_request_module(cx);
        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        for format in ["openapi", "swagger", "curl", "har", "custom"] {
            assert!(
                redraw_and_bounds(cx, selector(format!("http-import-format:{format}"))).is_some(),
                "导入弹框必须提供 {format} 类型"
            );
        }
        import_file(cx, &view, &import_path);
        let imported = storage
            .load_http_saved_requests()
            .expect("imported requests");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].url, "http://example.test/export");
        // OpenAPI 导出不带请求头值；导入只恢复结构，正文由 schema 生成空值。
        assert!(imported[0].headers.is_empty());
        assert!(!imported[0].body.contains("body-secret"));
        assert!(imported[0].body.contains("\"password\""));
    }

    /// cURL 走粘贴文本导入，不再要求先选择文件。
    #[gpui::test]
    fn curl_import_accepts_pasted_command(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(cx, "cURL", selector("http-import-format:curl".into()));
        assert!(
            redraw_and_bounds(cx, selector("http-import-file".into())).is_none(),
            "cURL 导入应提供粘贴框而不是文件选择"
        );
        assert!(
            redraw_and_bounds(cx, selector("http-import-curl-text".into())).is_some(),
            "cURL 导入必须显示粘贴文本框"
        );

        type_textarea(
            cx,
            &view,
            |app| {
                app.http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .curl_text
                    .clone()
            },
            "curl 'https://api.test/users' -X POST -H 'Content-Type: application/json' --data-raw '{\"name\":\"a\"}'",
        );
        click(cx, "执行导入", selector("http-import-run".into()));
        wait_until(cx, "导入完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_import_modal.is_none())
                .then_some(())
        });

        let imported = storage
            .load_http_saved_requests()
            .expect("curl imported requests");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].url, "https://api.test/users");
        assert_eq!(imported[0].method, "POST");
        assert!(
            storage.load_http_folders().expect("folders").is_empty(),
            "cURL 导入不应凭空创建文件夹"
        );
        assert_eq!(imported[0].folder_id, None);
        assert_eq!(imported[0].collection, "");
    }

    #[gpui::test]
    fn import_modal_preview_folder_picker_and_har_filters(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        click_collection_action(cx, "新建文件夹", selector("http-new-folder".into()));
        type_input(cx, &view, |app| app.http_collection_input.clone(), "Team");
        click(cx, "确认文件夹", selector("http-collection-add".into()));
        let team_id = wait_until(cx, "Team 文件夹落库", |_| {
            storage.load_http_folders().ok().and_then(|folders| {
                folders
                    .into_iter()
                    .find(|folder| folder.name == "Team")
                    .map(|folder| folder.id)
            })
        });

        let spec = storage.root_dir().join("capture.har");
        std::fs::write(
            &spec,
            r#"{"log":{"version":"1.2","entries":[
                {"_resourceType":"xhr","request":{"method":"GET","url":"https://api.test/users","headers":[]}},
                {"_resourceType":"image","request":{"method":"GET","url":"https://api.test/logo.png","headers":[]}},
                {"_resourceType":"document","request":{"method":"GET","url":"https://api.test/page","headers":[]}}
            ]}}"#,
        )
        .expect("write har");

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(cx, "HAR", selector("http-import-format:har".into()));
        click(cx, "选择导入文件", selector("http-import-choose".into()));
        let path = spec.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![path.clone()]));
        wait_until(cx, "HAR 预览解析完成", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_preview
                    .as_ref()
                    .and_then(|preview| preview.bundle.as_ref().ok())
                    .filter(|bundle| bundle.requests.len() == 1)
                    .map(|bundle| (bundle.har_skipped_static, bundle.har_skipped_non_xhr))
            })
        });
        let (skipped_static, skipped_non_xhr) = cx.update(|_, cx| {
            let preview = view
                .read(cx)
                .http_import_preview
                .as_ref()
                .expect("preview");
            let bundle = preview.bundle.as_ref().expect("bundle");
            (bundle.har_skipped_static, bundle.har_skipped_non_xhr)
        });
        assert_eq!((skipped_static, skipped_non_xhr), (1, 1));

        click(cx, "查看预览", selector("http-import-preview-toggle".into()));
        assert!(
            redraw_and_bounds(cx, selector("http-import-preview".into())).is_some(),
            "点击查看预览后应显示预览面板"
        );

        click(cx, "目标文件夹", selector("http-import-target".into()));
        assert!(
            redraw_and_bounds(cx, selector("http-import-folder-popover".into())).is_some(),
            "点击更改应打开目标文件夹浮层"
        );
        click(
            cx,
            "选择 Team 文件夹",
            selector(format!("http-import-folder-option:{team_id}")),
        );
        assert!(
            redraw_and_bounds(cx, selector("http-import-folder-popover".into())).is_none(),
            "选择文件夹后浮层应关闭"
        );
        let selected_folder = cx.update(|_, cx| {
            view.read(cx)
                .http_import_modal
                .as_ref()
                .and_then(|draft| draft.folder.clone())
        });
        assert_eq!(selected_folder, Some(team_id.clone()));

        click(
            cx,
            "跳过静态资源",
            selector("http-import-har-skip-static".into()),
        );
        wait_until(cx, "关闭静态资源过滤", |cx| {
            cx.update(|_, cx| {
                let bundle = view
                    .read(cx)
                    .http_import_preview
                    .as_ref()
                    .and_then(|preview| preview.bundle.as_ref().ok())?;
                (bundle.har_skipped_static == 0 && bundle.har_skipped_non_xhr == 2)
                    .then_some(())
            })
        });
        click(
            cx,
            "只导入 XHR",
            selector("http-import-har-only-xhr".into()),
        );
        wait_until(cx, "关闭 XHR 过滤", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_preview
                    .as_ref()
                    .and_then(|preview| preview.bundle.as_ref().ok())
                    .filter(|bundle| bundle.requests.len() == 3)
                    .map(|_| ())
            })
        });

        click(cx, "执行导入", selector("http-import-run".into()));
        wait_until(cx, "导入完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_import_modal.is_none())
                .then_some(())
        });
        let imported = storage
            .load_http_saved_requests()
            .expect("requests after har import");
        assert_eq!(imported.len(), 3);
        assert!(
            imported
                .iter()
                .all(|request| request.collection.starts_with("Team")),
            "导入结果应落在选中的目标文件夹下"
        );
    }

    #[gpui::test]
    fn openapi_import_selects_server_option(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let spec = storage.root_dir().join("servers.json");
        std::fs::write(
            &spec,
            r#"{"openapi":"3.0.0","info":{"title":"Spec","version":"1"},"servers":[{"url":"https://one.test"},{"url":"https://two.test"}],"paths":{"/ping":{"get":{"summary":"Ping"}}}}"#,
        )
        .expect("write openapi");

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(cx, "选择导入文件", selector("http-import-choose".into()));
        let path = spec.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![path.clone()]));
        wait_until(cx, "OpenAPI 预览解析完成", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_preview
                    .as_ref()
                    .and_then(|preview| preview.bundle.as_ref().ok())
                    .filter(|bundle| bundle.server_urls.len() == 2)
                    .map(|_| ())
            })
        });
        click(
            cx,
            "选择接口地址",
            selector("http-import-server-select".into()),
        );
        click(
            cx,
            "第二个接口地址",
            selector("http-import-server-option:1".into()),
        );
        wait_until(cx, "切换接口地址", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_preview
                    .as_ref()
                    .and_then(|preview| preview.bundle.as_ref().ok())
                    .filter(|bundle| {
                        bundle.requests.len() == 1
                            && bundle.requests[0].url.starts_with("https://two.test")
                    })
                    .map(|_| ())
            })
        });
        click(cx, "执行导入", selector("http-import-run".into()));
        wait_until(cx, "导入完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_import_modal.is_none())
                .then_some(())
        });
        let imported = storage
            .load_http_saved_requests()
            .expect("requests after openapi import");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].url, "https://two.test/ping");
    }

    #[gpui::test]
    fn custom_script_import_converts_file_to_openapi(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);

        let source_path = storage.root_dir().join("custom-input.json");
        std::fs::write(
            &source_path,
            r#"{"endpoint":"/custom","title":"Custom endpoint"}"#,
        )
        .expect("write custom input");
        let script_path = storage.root_dir().join("convert.js");
        std::fs::write(
            &script_path,
            r#"
var path = input.data.endpoint;
return {
  openapi: "3.0.3",
  info: { title: "Custom", version: "1" },
  paths: { [path]: { get: { summary: input.data.title } } }
};
"#,
        )
        .expect("write conversion script");

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(
            cx,
            "自定义脚本",
            selector("http-import-format:custom".into()),
        );

        click(cx, "选择导入文件", selector("http-import-choose".into()));
        let source = source_path.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![source.clone()]));
        wait_until(cx, "自定义导入数据文件已选", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.file.clone())
            })
        });

        click(
            cx,
            "选择转换脚本",
            selector("http-import-choose-script".into()),
        );
        let script = script_path.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![script.clone()]));
        wait_until(cx, "自定义导入脚本已选", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.script.as_ref().map(|_| ()))
            })
        });

        click(cx, "执行导入", selector("http-import-run".into()));
        wait_until(cx, "自定义导入完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_import_modal.is_none())
                .then_some(())
        });

        let imported = storage
            .load_http_saved_requests()
            .expect("custom imported requests");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].url, "/custom");
        assert_eq!(imported[0].name, "Custom endpoint");
    }

    /// 导入脚本存于脚本库独立 tab，可被自定义导入选用，且不会出现在请求脚本列表。
    #[gpui::test]
    fn import_script_library_isolated_and_usable_for_custom_import(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );

        click(cx, "脚本库", selector("http-script-library-open".into()));
        click(
            cx,
            "导入脚本 tab",
            selector("http-script-library-tab:import".into()),
        );
        click(cx, "新建脚本", selector("http-script-library-new".into()));
        type_input(
            cx,
            &view,
            |app| app.http_script_name_input.clone(),
            "to-openapi",
        );
        let script_source = r#"
var path = input.data.endpoint;
return {
  openapi: "3.0.3",
  info: { title: "Custom", version: "1" },
  paths: { [path]: { get: { summary: input.data.title } } }
};
"#;
        type_editor(
            cx,
            &view,
            |app| app.http_script_source_input.clone(),
            script_source,
        );
        click(cx, "保存脚本", selector("http-script-library-save".into()));
        let script = storage
            .load_http_scripts()
            .expect("load scripts")
            .into_iter()
            .next()
            .expect("import script saved");
        assert_eq!(script.name, "to-openapi");
        assert_eq!(script.kind, fluxdb_core::HttpScriptKind::Import);
        let import_selector = selector(format!("http-script-library-item:{}", script.id));

        click(
            cx,
            "请求脚本 tab",
            selector("http-script-library-tab:request".into()),
        );
        assert!(
            redraw_and_bounds(cx, import_selector).is_none(),
            "导入脚本不能出现在请求脚本 tab"
        );
        click(
            cx,
            "导入脚本 tab",
            selector("http-script-library-tab:import".into()),
        );
        assert!(
            redraw_and_bounds(cx, import_selector).is_some(),
            "导入脚本应留在导入脚本 tab"
        );
        click(
            cx,
            "关闭脚本库",
            selector("http-script-library-close".into()),
        );

        let source_path = storage.root_dir().join("library-input.json");
        std::fs::write(
            &source_path,
            r#"{"endpoint":"/from-library","title":"Library endpoint"}"#,
        )
        .expect("write custom input");
        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(
            cx,
            "自定义脚本",
            selector("http-import-format:custom".into()),
        );
        click(cx, "选择导入文件", selector("http-import-choose".into()));
        let source = source_path.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![source.clone()]));
        wait_until(cx, "导入数据文件已选", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.file.clone().map(|_| ()))
            })
        });

        click(
            cx,
            "脚本库下拉",
            selector("http-import-choose-library".into()),
        );
        click(
            cx,
            "选择导入脚本",
            selector(format!("http-import-script-library:{}", script.id)),
        );
        wait_until(cx, "导入脚本已从库中选择", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.script.as_ref().map(|_| ()))
            })
        });
        click(cx, "执行导入", selector("http-import-run".into()));
        wait_until(cx, "库脚本导入完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_import_modal.is_none())
                .then_some(())
        });

        let imported = storage
            .load_http_saved_requests()
            .expect("library imported requests");
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].url, "/from-library");
        assert_eq!(imported[0].name, "Library endpoint");
    }

    /// 自定义导入可直接执行已保存请求：环境、鉴权、请求头与前置脚本生效，
    /// 非 GET 需要二次确认，响应正文交给转换脚本。
    #[gpui::test]
    fn custom_import_uses_saved_request_as_data_source(cx: &mut TestAppContext) {
        let (base_url, requests) = spawn_json_server();
        let settings = Settings {
            locale: "en".into(),
            http_environments: vec![HttpEnvironment {
                id: "env-remote".into(),
                name: "remote".into(),
                base_url: base_url.clone(),
                variables: vec![
                    HttpEnvironmentVariable {
                        name: "apiName".into(),
                        value: "orders".into(),
                    },
                    HttpEnvironmentVariable {
                        name: "orgID".into(),
                        value: "ORG001".into(),
                    },
                ],
            }],
            http_active_environment_id: Some("env-remote".into()),
            ..Default::default()
        };
        let saved_body = r#"{"page":1,"filter":{"orgID":"OLD","keep":true},"tags":["a"]}"#;
        let saved = fluxdb_core::SavedHttpRequest {
            id: "saved-remote".into(),
            name: "Remote spec".into(),
            kind: String::new(),
            method: "POST".into(),
            url: "/import-data/{{apiName}}?org={{orgID}}&tenant={{tenant}}".into(),
            host_override: None,
            headers: "X-Saved: yes".into(),
            body: saved_body.into(),
            body_kind: "raw".into(),
            body_language: "json".into(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: Some("env-remote".into()),
            collection: String::new(),
            folder_id: None,
            sort_order: 0,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: "pm.request.headers.set(\"X-Pre\", \"on\");".into(),
            post_response_source: String::new(),
            auth_kind: "bearer".into(),
            auth_fields: [("token".to_string(), "secret".to_string())]
                .into_iter()
                .collect(),
            transport: Default::default(),
        };
        let (view, storage, cx) = launch_app_with_saved_requests(cx, settings, vec![saved], None);
        open_http_request_module(cx);

        let script_path = storage.root_dir().join("remote-convert.js");
        std::fs::write(
            &script_path,
            r#"
return {
  openapi: "3.0.3",
  info: { title: "Remote", version: "1" },
  paths: { "/remote": { get: { summary: input.data.data.token } } }
};
"#,
        )
        .expect("write conversion script");

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(
            cx,
            "自定义脚本",
            selector("http-import-format:custom".into()),
        );
        click(
            cx,
            "数据来源：已有请求",
            selector("http-import-source:request".into()),
        );
        click(
            cx,
            "选择已有请求",
            selector("http-import-request-pick".into()),
        );
        click(
            cx,
            "选择已保存请求",
            selector("http-import-request-option:saved-remote".into()),
        );
        wait_until(cx, "已保存请求已选", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.request_id.clone())
            })
        });
        let values: Vec<(String, String)> = cx.update(|_, cx| {
            view.read(cx)
                .http_import_modal
                .as_ref()
                .expect("import draft")
                .param_rows
                .iter()
                .map(|row| (row.name(cx), row.value(cx)))
                .collect()
        });
        assert_eq!(
            values,
            vec![
                ("apiName".to_string(), "orders".to_string()),
                ("orgID".to_string(), "ORG001".to_string()),
                ("tenant".to_string(), String::new()),
            ],
            "自动变量按环境预填，缺失值留空"
        );
        let body_override_prefill = cx.update(|_, cx| {
            view.read(cx)
                .http_import_modal
                .as_ref()
                .expect("import draft")
                .body_override
                .read(cx)
                .value()
                .to_string()
        });
        assert_eq!(body_override_prefill, saved_body, "Body 覆盖应预填真实正文");
        let api_name_value = |app: &NavicatMain| {
            app.http_import_modal
                .as_ref()
                .expect("import draft")
                .param_rows
                .iter()
                .find(|row| row.name.as_deref() == Some("apiName"))
                .expect("apiName row")
                .value_input
                .clone()
        };
        type_input(cx, &view, api_name_value, "invoices");

        click(
            cx,
            "选择转换脚本",
            selector("http-import-choose-script".into()),
        );
        let script = script_path.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![script.clone()]));
        wait_until(cx, "转换脚本已选", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.script.as_ref().map(|_| ()))
            })
        });
        click(
            cx,
            "添加本次变量",
            selector("http-import-params-add".into()),
        );
        assert_eq!(
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .param_rows
                    .len()
            }),
            4,
            "添加按钮应追加自定义变量行"
        );
        click(
            cx,
            "删除自定义变量",
            selector("http-import-param-remove:3".into()),
        );
        assert_eq!(
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .param_rows
                    .len()
            }),
            3,
            "自定义变量行应可删除"
        );
        click(
            cx,
            "本次参数：Body 覆盖",
            selector("http-import-params-tab:body".into()),
        );
        assert!(
            redraw_and_bounds(cx, selector("http-import-params-body".into())).is_some(),
            "raw JSON 请求应显示 Body 覆盖"
        );
        type_textarea(
            cx,
            &view,
            |app| {
                app.http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .body_override
                    .clone()
            },
            r#"{"filter":"#,
        );
        click(cx, "执行导入", selector("http-import-run".into()));
        let invalid_error = cx.update(|_, cx| {
            view.read(cx)
                .http_import_modal
                .as_ref()
                .expect("invalid body should keep modal")
                .body_override_error
                .clone()
        });
        assert!(invalid_error.is_some(), "非法 Body 覆盖应给出错误");
        assert!(
            requests.try_recv().is_err(),
            "非法 Body 覆盖不应发送请求"
        );
        type_textarea(
            cx,
            &view,
            |app| {
                app.http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .body_override
                    .clone()
            },
            r#"{"filter":{"orgID":"ORG002"},"tags":["b"]}"#,
        );

        click(cx, "执行导入", selector("http-import-run".into()));
        wait_until(cx, "非 GET 请求等待确认", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .is_some_and(|draft| draft.confirm_run)
                    .then_some(())
            })
        });
        assert!(
            requests.try_recv().is_err(),
            "首次点击只提示确认，不应真实发送"
        );

        click(cx, "确认执行导入", selector("http-import-run".into()));
        wait_until(cx, "已有请求导入完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_import_modal.is_none())
                .then_some(())
        });

        let request = requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("saved request should be sent");
        let lower = request.to_ascii_lowercase();
        let (head, sent_body) = request
            .split_once("\r\n\r\n")
            .expect("request should include a body");
        assert!(
            head.starts_with("POST /import-data/invoices?org=ORG001&tenant= "),
            "{head}"
        );
        assert!(lower.contains("x-saved: yes"), "{request}");
        assert!(lower.contains("x-pre: on"), "{request}");
        assert!(lower.contains("authorization: bearer secret"), "{request}");
        let sent_body: serde_json::Value =
            serde_json::from_str(sent_body).expect("body override output should be JSON");
        assert_eq!(sent_body["page"], 1, "未覆盖字段应保留：{sent_body}");
        assert_eq!(sent_body["filter"]["orgID"], "ORG002", "{sent_body}");
        assert_eq!(sent_body["filter"]["keep"], true, "{sent_body}");
        assert_eq!(sent_body["tags"], serde_json::json!(["b"]), "{sent_body}");

        let imported = storage
            .load_http_saved_requests()
            .expect("remote imported requests");
        let imported = imported
            .iter()
            .find(|request| request.url == "/remote")
            .expect("imported request from response body");
        assert_eq!(imported.name, "abc");
        assert_eq!(imported.folder_id, None, "无 tag 时不应生成目录");
        assert_eq!(imported.collection, "");
    }

    /// 自定义导入记住上次的数据来源、请求、脚本与目录策略；失效脚本自动清空。
    #[gpui::test]
    fn custom_import_remembers_last_selection(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let saved = fluxdb_core::SavedHttpRequest {
            id: "saved-restore".into(),
            name: "Restore source".into(),
            kind: String::new(),
            method: "GET".into(),
            url: "/restore".into(),
            host_override: None,
            headers: String::new(),
            body: String::new(),
            body_kind: "none".into(),
            body_language: "json".into(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: None,
            collection: String::new(),
            folder_id: None,
            sort_order: 0,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: String::new(),
            post_response_source: String::new(),
            auth_kind: "none".into(),
            auth_fields: Default::default(),
            transport: Default::default(),
        };
        let (view, storage, cx) = launch_app_with_saved_requests(cx, settings, vec![saved], None);
        open_http_request_module(cx);

        let script_path = storage.root_dir().join("restore-convert.js");
        std::fs::write(&script_path, "return { openapi: \"3.0.3\" };\n")
            .expect("write conversion script");

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(
            cx,
            "自定义脚本",
            selector("http-import-format:custom".into()),
        );
        click(
            cx,
            "数据来源：已有请求",
            selector("http-import-source:request".into()),
        );
        click(
            cx,
            "选择已有请求",
            selector("http-import-request-pick".into()),
        );
        click(
            cx,
            "选择已保存请求",
            selector("http-import-request-option:saved-restore".into()),
        );
        click(
            cx,
            "选择转换脚本",
            selector("http-import-choose-script".into()),
        );
        let script = script_path.clone();
        cx.simulate_path_prompt_response(move |_| Some(vec![script.clone()]));
        wait_until(cx, "转换脚本已选", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .and_then(|draft| draft.script.as_ref().map(|_| ()))
            })
        });
        click(
            cx,
            "新建文件夹策略",
            selector("http-import-folder:new".to_string()),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .folder_name
                    .clone()
            },
            "SavedFolder",
        );
        click(cx, "关闭导入弹框", selector("http-import-close".into()));

        let saved_settings = storage.load_settings().expect("persisted settings");
        assert_eq!(saved_settings.http_import_defaults.source, "request");
        assert_eq!(
            saved_settings.http_import_defaults.request_id.as_deref(),
            Some("saved-restore")
        );
        assert_eq!(
            saved_settings.http_import_defaults.script_path.as_deref(),
            Some(script_path.to_string_lossy().as_ref())
        );
        assert_eq!(saved_settings.http_import_defaults.folder_strategy, "new");
        assert_eq!(saved_settings.http_import_defaults.folder_name, "SavedFolder");

        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        assert_eq!(
            cx.update(|_, cx| {
                view.read(cx)
                    .http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .folder_strategy
            }),
            HttpImportFolderStrategy::Document,
            "普通格式不应自动套用自定义导入的目录策略"
        );
        click(
            cx,
            "自定义脚本",
            selector("http-import-format:custom".into()),
        );
        let restored = cx.update(|_, cx| {
            let draft = view
                .read(cx)
                .http_import_modal
                .as_ref()
                .expect("import draft");
            (
                draft.data_source,
                draft.request_id.clone(),
                draft.folder_strategy,
                draft.folder_name.read(cx).value().to_string(),
                draft.script.as_ref().map(|script| match script {
                    HttpImportScriptSource::File(path) => path.clone(),
                    HttpImportScriptSource::Library { .. } => unreachable!("文件脚本"),
                }),
            )
        });
        assert_eq!(restored.0, HttpImportDataSource::Request);
        assert_eq!(restored.1.as_deref(), Some("saved-restore"));
        assert_eq!(restored.2, HttpImportFolderStrategy::NewFolder);
        assert_eq!(restored.3, "SavedFolder");
        assert_eq!(restored.4.as_deref(), Some(script_path.as_path()));

        std::fs::remove_file(&script_path).expect("remove conversion script");
        click(cx, "关闭导入弹框", selector("http-import-close".into()));
        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "导入", selector("http-menu-import".into()));
        click(
            cx,
            "自定义脚本",
            selector("http-import-format:custom".into()),
        );
        let script_after_removal = cx.update(|_, cx| {
            view.read(cx)
                .http_import_modal
                .as_ref()
                .expect("import draft")
                .script
                .is_some()
        });
        assert!(!script_after_removal, "文件不存在时应清空脚本选择");
    }

    /// 文件夹菜单导出只默认选中该文件夹下的请求；导入内容挂到该文件夹下。
    #[gpui::test]
    fn folder_menu_exports_its_requests_and_imports_under_folder(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        click_collection_action(cx, "新建文件夹", selector("http-new-folder".into()));
        type_input(cx, &view, |app| app.http_collection_input.clone(), "Team");
        click(cx, "确认文件夹", selector("http-collection-add".into()));
        let folder_id = wait_until(cx, "文件夹落库", |_| {
            storage
                .load_http_folders()
                .ok()
                .and_then(|folders| folders.first().map(|folder| folder.id.clone()))
        });

        let existing: Vec<TabId> = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect()
        });
        click(
            cx,
            "文件夹菜单-首次",
            selector(format!("http-folder-menu:{folder_id}")),
        );
        click(
            cx,
            "文件夹内新建请求",
            selector("http-menu-new-request-here".into()),
        );
        let folder_tab = wait_until(cx, "文件夹请求标签", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| {
                        matches!(tab.kind, TabKind::HttpRequest(_)) && !existing.contains(&tab.id)
                    })
                    .map(|tab| tab.id)
            })
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&folder_tab)
                    .cloned()
                    .expect("url")
            },
            "http://example.test/team",
        );
        click(
            cx,
            "保存文件夹请求",
            selector(format!("http-save:{}", folder_tab.0)),
        );
        wait_until(cx, "文件夹请求保存", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&folder_tab).cloned())
        });

        let existing: Vec<TabId> = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect()
        });
        // 点集合标题清空焦点文件夹，确保顶层请求不落进 Team。
        click(cx, "集合标题", selector("http-collections".into()));
        click(cx, "集合菜单", selector("http-collections-more".into()));
        click(cx, "新建请求", selector("http-new-request".into()));
        let other_tab = wait_until(cx, "顶层请求标签", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| {
                        matches!(tab.kind, TabKind::HttpRequest(_)) && !existing.contains(&tab.id)
                    })
                    .map(|tab| tab.id)
            })
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&other_tab)
                    .cloned()
                    .expect("url")
            },
            "http://example.test/other",
        );
        click(
            cx,
            "保存顶层请求",
            selector(format!("http-save:{}", other_tab.0)),
        );
        wait_until(cx, "顶层请求保存", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&other_tab).cloned())
        });

        click(
            cx,
            "文件夹菜单-导出",
            selector(format!("http-folder-menu:{folder_id}")),
        );
        click(cx, "导出", selector("http-menu-export".into()));
        click(cx, "导出", selector("http-export-run".into()));
        let exported = export_to_path(cx, &storage.root_dir().join("team-export.json"));
        assert!(exported.contains("/team"));
        assert!(!exported.contains("/other"));
        assert!(exported.contains("\"title\": \"Team\""));

        let openapi = r#"{"openapi":"3.0.0","info":{"title":"Imported","version":"1.0.0"},"paths":{"/imported":{"get":{"summary":"Imported","tags":["Imported"]}}}}"#;
        let import_path = storage.root_dir().join("import-into-folder.json");
        std::fs::write(&import_path, openapi).expect("write import file");
        click(
            cx,
            "文件夹菜单-导入",
            selector(format!("http-folder-menu:{folder_id}")),
        );
        click(cx, "导入", selector("http-menu-import".into()));
        import_file(cx, &view, &import_path);
        let imported = wait_until(cx, "导入落库", |_| {
            storage
                .load_http_saved_requests()
                .ok()
                .and_then(|requests| requests.into_iter().find(|request| request.name == "Imported"))
        });
        let folders = storage.load_http_folders().expect("folders after import");
        let imported_folder = folders
            .iter()
            .find(|folder| folder.name == "Imported")
            .expect("导入的子文件夹");
        assert_eq!(imported_folder.parent_id.as_deref(), Some(folder_id.as_str()));
        assert_eq!(
            imported.folder_id.as_deref(),
            Some(imported_folder.id.as_str())
        );
        assert_eq!(imported.collection, "Team/Imported");

        // 再次导入同名文件夹：合并到已有文件夹，不新增、不改名。
        click(
            cx,
            "文件夹菜单-再次导入",
            selector(format!("http-folder-menu:{folder_id}")),
        );
        click(cx, "导入", selector("http-menu-import".into()));
        import_file(cx, &view, &import_path);
        wait_until(cx, "再次导入落库", |_| {
            storage
                .load_http_saved_requests()
                .ok()
                .filter(|requests| {
                    requests
                        .iter()
                        .filter(|request| request.name == "Imported")
                        .count()
                        == 2
                })
        });
        let folders = storage.load_http_folders().expect("folders after merge");
        assert_eq!(folders.len(), 2, "同名导入必须合并，不能新增文件夹");
        let merged = storage
            .load_http_saved_requests()
            .expect("requests after merge");
        assert!(merged.iter().all(|request| {
            request.name != "Imported"
                || request.folder_id.as_deref() == Some(imported_folder.id.as_str())
        }));

        // 复制文件夹时名称追加 copy，不改原名。
        click(
            cx,
            "文件夹菜单-复制",
            selector(format!("http-folder-menu:{folder_id}")),
        );
        click(cx, "复制文件夹", selector("http-menu-duplicate".into()));
        let copy = wait_until(cx, "复制文件夹落库", |_| {
            storage
                .load_http_folders()
                .ok()
                .and_then(|folders| folders.into_iter().find(|folder| folder.name == "Team copy"))
        });
        assert_eq!(copy.parent_id, None);
    }

    /// 导入目录策略：默认按 tag 建目录；可改为当前文件夹或新建一层目录。
    #[gpui::test]
    fn import_folder_strategy_controls_placement(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        click_collection_action(cx, "新建文件夹", selector("http-new-folder".into()));
        type_input(cx, &view, |app| app.http_collection_input.clone(), "Team");
        click(cx, "确认文件夹", selector("http-collection-add".into()));
        let team_id = wait_until(cx, "Team 文件夹落库", |_| {
            storage
                .load_http_folders()
                .ok()
                .and_then(|folders| {
                    folders
                        .into_iter()
                        .find(|folder| folder.name == "Team")
                        .map(|folder| folder.id)
                })
        });

        let spec = storage.root_dir().join("folder-strategy.json");
        std::fs::write(
            &spec,
            r#"{"openapi":"3.0.0","info":{"title":"Spec","version":"1"},"paths":{"/tagged":{"get":{"summary":"Tagged","tags":["Tagged"]}}}}"#,
        )
        .expect("write openapi");

        click(
            cx,
            "文件夹菜单-默认导入",
            selector(format!("http-folder-menu:{team_id}")),
        );
        click(cx, "导入", selector("http-menu-import".into()));
        import_file(cx, &view, &spec);
        let folders = storage.load_http_folders().expect("folders after default import");
        let tagged = folders
            .iter()
            .find(|folder| folder.name == "Tagged")
            .expect("tag 目录");
        assert_eq!(tagged.parent_id.as_deref(), Some(team_id.as_str()));
        let imported = storage
            .load_http_saved_requests()
            .expect("requests after default import");
        let tagged_request = imported
            .iter()
            .find(|request| request.url == "/tagged")
            .expect("tagged request");
        assert_eq!(
            tagged_request.folder_id.as_deref(),
            Some(tagged.id.as_str())
        );
        assert_eq!(tagged_request.collection, "Team/Tagged");

        click(
            cx,
            "文件夹菜单-当前目录导入",
            selector(format!("http-folder-menu:{team_id}")),
        );
        click(cx, "导入", selector("http-menu-import".into()));
        click(
            cx,
            "导入到当前文件夹",
            selector("http-import-folder:current".to_string()),
        );
        import_file(cx, &view, &spec);
        let imported = storage
            .load_http_saved_requests()
            .expect("requests after current-folder import");
        assert!(
            imported.iter().any(|request| {
                request.url == "/tagged"
                    && request.folder_id.as_deref() == Some(team_id.as_str())
                    && request.collection == "Team"
            }),
            "当前文件夹策略应忽略 tag 目录"
        );
        assert_eq!(
            storage.load_http_folders().expect("folders").len(),
            folders.len(),
            "当前文件夹策略不应新建目录"
        );

        click(
            cx,
            "文件夹菜单-新目录导入",
            selector(format!("http-folder-menu:{team_id}")),
        );
        click(cx, "导入", selector("http-menu-import".into()));
        click(
            cx,
            "新建文件夹策略",
            selector("http-import-folder:new".to_string()),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_import_modal
                    .as_ref()
                    .expect("import draft")
                    .folder_name
                    .clone()
            },
            "Custom",
        );
        import_file(cx, &view, &spec);
        let folders = storage.load_http_folders().expect("folders after new-folder import");
        let custom = folders
            .iter()
            .find(|folder| folder.name == "Custom")
            .expect("自定义目录");
        assert_eq!(custom.parent_id.as_deref(), Some(team_id.as_str()));
        assert!(
            storage
                .load_http_saved_requests()
                .expect("requests after new-folder import")
                .iter()
                .any(|request| {
                    request.url == "/tagged"
                        && request.folder_id.as_deref() == Some(custom.id.as_str())
                        && request.collection == "Team/Custom"
                }),
            "新目录策略应忽略 tag 子目录"
        );

        // 集合根导入混合文档：有 tag 的进 tag 目录，无 tag 的留在根，不能借用第一个 tag 目录。
        let mixed = storage.root_dir().join("folder-strategy-mixed.json");
        std::fs::write(
            &mixed,
            r#"{"openapi":"3.0.0","info":{"title":"Spec","version":"1"},"paths":{"/tagged":{"get":{"summary":"Tagged","tags":["Tagged"]}},"/plain":{"get":{"summary":"Plain"}}}}"#,
        )
        .expect("write mixed openapi");
        open_collection_menu(cx);
        click(cx, "导入", selector("http-menu-import".into()));
        import_file(cx, &view, &mixed);
        let imported = storage
            .load_http_saved_requests()
            .expect("requests after mixed import");
        assert!(
            imported.iter().any(|request| {
                request.url == "/plain" && request.folder_id.is_none() && request.collection.is_empty()
            }),
            "无 tag 请求应直接落在集合根"
        );
        assert!(
            imported
                .iter()
                .any(|request| { request.url == "/tagged" && request.collection == "Tagged" }),
            "有 tag 请求应落在 tag 目录"
        );
    }

    #[gpui::test]
    fn cancel_request_clears_state_and_skips_history(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                let _ = app.dispatch(AppCommand::BeginHttpRequest { tab_id }, cx);
                let task = cx.spawn(async move |_this, _cx| {});
                app.http_send_tasks.insert(tab_id, task);
                app.cancel_http_request(tab_id, cx);
            });
        });
        let state = cx.update(|_, cx| {
            let app = view.read(cx);
            let tab = app
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .expect("tab alive");
            match &tab.kind {
                TabKind::HttpRequest(request) => (
                    request.sending,
                    request.error.as_ref().map(|error| error.message.clone()),
                    app.http_cancelled_requests.contains(&tab_id),
                ),
                _ => unreachable!(),
            }
        });
        assert_eq!(state, (false, Some("Request cancelled".into()), true));
        assert!(
            storage
                .load_http_history()
                .expect("history after cancel")
                .is_empty()
        );
    }

    #[gpui::test]
    fn javascript_scripts_rewrite_request_and_read_response(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_json_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        click(
            cx,
            "方法下拉",
            selector(format!("http-method-trigger:{}", tab_id.0)),
        );
        click(
            cx,
            "POST 方法",
            selector(format!("http-method:POST:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &base_url,
        );
        click(
            cx,
            "请求体分区",
            selector(format!("http-request-section:body:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| app.http_body_inputs.get(&tab_id).cloned().expect("body"),
            "plain-body",
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let pre_script_id = create_library_script(
            cx,
            &view,
            "hash-body",
            r#"var cryptoJs = require("crypto-js");
pm.request.headers.set("X-Hash", cryptoJs.MD5("abc").toString());
pm.request.body.update("enc:" + pm.request.body.raw);"#,
        );
        add_selected_script(cx, tab_id, "pre", &pre_script_id);
        let post_script_id = create_library_script(
            cx,
            &view,
            "save-token",
            r#"var data = pm.response.json();
pm.variables.set("token", data.data.token);"#,
        );
        click(
            cx,
            "响应后脚本",
            selector(format!("http-script-phase-tab:post:{}", tab_id.0)),
        );
        add_selected_script(cx, tab_id, "post", &post_script_id);
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let request = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-hash: 900150983cd24fb0d6963f7d28e17f72"),
            "crypto-js 应改写请求头: {request}"
        );
        assert!(
            request.contains("enc:plain-body"),
            "应改写请求体: {request}"
        );
        wait_until(cx, "JS 响应脚本变量", |cx| {
            cx.update(|_, cx| {
                let values = view.read(cx).http_script_variables.get(&tab_id)?;
                (values.get("token").map(String::as_str) == Some("abc")).then_some(())
            })
        });
    }

    #[gpui::test]
    fn disabled_script_is_skipped(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_json_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &base_url,
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let script_id = create_library_script(
            cx,
            &view,
            "disabled-script",
            r#"pm.request.headers.set("X-Disabled", "on");"#,
        );
        add_selected_script(cx, tab_id, "pre", &script_id);
        click(
            cx,
            "关闭前置脚本",
            selector(format!(
                "http-script-row-enabled:pre:{}:{script_id}",
                tab_id.0
            )),
        );
        // 点开关只切执行状态，不删除选择。
        cx.update(|_, cx| {
            let app = view.read(cx);
            let selections = app
                .http_pre_script_selections
                .get(&tab_id)
                .expect("pre selections");
            assert_eq!(selections.len(), 1);
            assert!(!selections[0].enabled);
        });
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let request = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives");
        assert!(
            !request.to_ascii_lowercase().contains("x-disabled"),
            "关掉的脚本不应执行: {request}"
        );
    }

    #[gpui::test]
    fn script_order_controls_execution(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server_count(4);
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url"),
            &base_url,
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let first = create_library_script(
            cx,
            &view,
            "order-first",
            r#"pm.request.headers.set("X-Order", "first");"#,
        );
        add_selected_script(cx, tab_id, "pre", &first);
        let second = create_library_script(
            cx,
            &view,
            "order-second",
            r#"pm.request.headers.set("X-Order", "second");"#,
        );
        add_selected_script(cx, tab_id, "pre", &second);

        // 默认按添加顺序执行：后执行的 second 覆盖 first。
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let request = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives first order");
        assert!(
            request.to_ascii_lowercase().contains("x-order: second"),
            "默认顺序应先 first 后 second: {request}"
        );
        wait_send_done(cx, &view, tab_id);

        // 把 second 上移一位，顺序变成 second → first。
        click(
            cx,
            "second 菜单",
            selector(format!(
                "http-script-row-more:pre:{}:{}",
                tab_id.0, second
            )),
        );
        click(
            cx,
            "上移 second",
            selector(format!(
                "http-script-move-up:pre:{}:{}",
                tab_id.0, second
            )),
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let request = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives moved order");
        assert!(
            request.to_ascii_lowercase().contains("x-order: first"),
            "上移后应先 second 后 first: {request}"
        );
        wait_send_done(cx, &view, tab_id);

        // 自定义脚本追加在末尾，默认最后执行并覆盖脚本库条目。
        click(
            cx,
            "添加脚本下拉",
            selector(format!("http-script-add:pre:{}", tab_id.0)),
        );
        click(
            cx,
            "添加自定义脚本",
            selector(format!("http-script-add-custom:pre:{}", tab_id.0)),
        );
        type_editor(
            cx,
            &view,
            |app| {
                app.http_pre_script_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("inline editor")
            },
            r#"pm.request.headers.set("X-Order", "custom");"#,
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let request = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives custom order");
        assert!(
            request.to_ascii_lowercase().contains("x-order: custom"),
            "自定义脚本在末尾时应最后执行: {request}"
        );
        wait_send_done(cx, &view, tab_id);

        // 自定义脚本上移一位后不再是最后一条，first 重新覆盖。
        click(
            cx,
            "自定义脚本菜单",
            selector(format!(
                "http-script-row-more:pre:{}:__inline__",
                tab_id.0
            )),
        );
        click(
            cx,
            "上移自定义脚本",
            selector(format!(
                "http-script-move-up:pre:{}:__inline__",
                tab_id.0
            )),
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let request = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives inline moved order");
        assert!(
            request.to_ascii_lowercase().contains("x-order: first"),
            "自定义脚本上移后应由 first 最后执行: {request}"
        );
    }

    #[gpui::test]
    fn script_phase_tabs_switch_content(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let pre_add = selector(format!("http-script-add:pre:{}", tab_id.0));
        let post_add = selector(format!("http-script-add:post:{}", tab_id.0));
        assert!(
            redraw_and_bounds(cx, pre_add).is_some(),
            "默认显示前置内容"
        );
        assert!(
            redraw_and_bounds(cx, post_add).is_none(),
            "后置内容不应同时渲染"
        );

        click(
            cx,
            "切换到后置操作",
            selector(format!("http-script-phase-tab:post:{}", tab_id.0)),
        );
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).http_script_active_phase.get(&tab_id),
                Some(&true)
            );
        });
        assert!(
            redraw_and_bounds(cx, post_add).is_some(),
            "切换到后置后显示后置内容"
        );
        assert!(
            redraw_and_bounds(cx, pre_add).is_none(),
            "前置内容应隐藏"
        );

        click(
            cx,
            "切换到前置操作",
            selector(format!("http-script-phase-tab:pre:{}", tab_id.0)),
        );
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).http_script_active_phase.get(&tab_id),
                Some(&false)
            );
        });
        assert!(
            redraw_and_bounds(cx, pre_add).is_some(),
            "切回前置后内容恢复"
        );
    }

    #[gpui::test]
    fn script_library_saves_and_is_required(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_json_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &base_url,
        );
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        click(cx, "脚本库", selector("http-script-library-open".into()));
        click(cx, "新建脚本", selector("http-script-library-new".into()));
        type_input(cx, &view, |app| app.http_script_name_input.clone(), "sign");
        type_editor(
            cx,
            &view,
            |app| app.http_script_source_input.clone(),
            r#"var cryptoJs = require("crypto-js");
module.exports.md5 = function (value) { return cryptoJs.MD5(value).toString(); };"#,
        );
        click(cx, "保存脚本", selector("http-script-library-save".into()));
        let scripts = storage.load_http_scripts().expect("load scripts");
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].name, "sign");
        click(
            cx,
            "关闭脚本库",
            selector("http-script-library-close".into()),
        );
        let caller_id = create_library_script(
            cx,
            &view,
            "sign-caller",
            r#"pm.request.headers.set("X-Sign", require("sign").md5("abc"));"#,
        );
        add_selected_script(cx, tab_id, "pre", &caller_id);
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        let request = received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("server receives");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-sign: 900150983cd24fb0d6963f7d28e17f72"),
            "脚本库模块应可被 require: {request}"
        );
    }

    #[gpui::test]
    fn script_library_search_and_delete_confirmation(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("must open HTTP tab")
        });
        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        let alpha_id = create_library_script(cx, &view, "alpha", "module.exports = {};");
        let beta_id = create_library_script(cx, &view, "beta", "module.exports = {};");

        click(cx, "脚本库", selector("http-script-library-open".into()));
        type_input(
            cx,
            &view,
            |app| app.http_script_library_search_input.clone(),
            "alp",
        );
        let alpha_selector = selector(format!("http-script-library-item:{alpha_id}"));
        let beta_selector = selector(format!("http-script-library-item:{beta_id}"));
        assert!(
            redraw_and_bounds(cx, alpha_selector).is_some(),
            "搜索应保留 alpha"
        );
        assert!(
            redraw_and_bounds(cx, beta_selector).is_none(),
            "搜索应过滤 beta"
        );

        let delete_selector = selector(format!("http-script-library-delete:{alpha_id}"));
        click(cx, "删除脚本", delete_selector);
        assert!(
            redraw_and_bounds(
                cx,
                selector("http-script-library-delete-confirm".into())
            )
            .is_some(),
            "删除应先弹确认框"
        );
        click(
            cx,
            "取消删除",
            selector("http-script-library-delete-cancel".into()),
        );
        assert_eq!(storage.load_http_scripts().expect("load scripts").len(), 2);

        click(cx, "删除脚本", delete_selector);
        click(
            cx,
            "确认删除",
            selector("http-script-library-delete-confirm".into()),
        );
        let scripts = storage.load_http_scripts().expect("load scripts");
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].name, "beta");
    }

    #[gpui::test]
    fn global_params_save_to_encrypted_storage(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        click(cx, "环境管理按钮", selector("http-env-manage".into()));

        click(
            cx,
            "全局参数分组",
            selector("http-env-sidebar:global-params".into()),
        );
        click(cx, "添加全局参数", selector("http-global-param-add".into()));
        type_input(
            cx,
            &view,
            |app| {
                app.http_global_param_rows
                    .first()
                    .expect("全局参数行")
                    .name_input
                    .clone()
            },
            "X-Trace",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_global_param_rows
                    .first()
                    .expect("全局参数行")
                    .value_input
                    .clone()
            },
            "trace-secret",
        );

        click(
            cx,
            "保存环境管理弹框",
            selector("http-env-manager-save".into()),
        );

        let params = storage.load_http_global_params().expect("reload params");
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "X-Trace");
        assert_eq!(params[0].value, "trace-secret");
        assert!(params[0].enabled);
        let db = std::fs::read(storage.root_dir().join("fluxdb.sqlite")).expect("read sqlite");
        assert!(!String::from_utf8_lossy(&db).contains("trace-secret"));
        let config =
            std::fs::read_to_string(storage.root_dir().join("config.toml")).expect("read config");
        assert!(!config.contains("trace-secret"));
    }

    #[test]
    fn http_param_bulk_parser_supports_comma_colon_and_equals_modes() {
        let comma = parse_http_param_bulk(
            "true,name,value,description\nfalse,hidden,x,other",
            HttpParamBulkMode::Comma,
        );
        assert_eq!(
            comma
                .iter()
                .map(|row| (row.0, row.1.clone(), row.2.clone()))
                .collect::<Vec<_>>(),
            vec![
                (true, "name".to_string(), "value".to_string()),
                (false, "hidden".to_string(), "x".to_string()),
            ]
        );
        assert_eq!(comma[0].3, "description");
        let colon = parse_http_param_bulk("a:1\nb: 2", HttpParamBulkMode::Colon);
        assert_eq!(
            colon
                .iter()
                .map(|row| (row.0, row.1.clone(), row.2.clone()))
                .collect::<Vec<_>>(),
            vec![
                (true, "a".to_string(), "1".to_string()),
                (true, "b".to_string(), "2".to_string()),
            ]
        );
        // 查询串：& 与换行都可分隔，百分号编码要解码。
        let equals = parse_http_param_bulk(
            "action=zpblog&appname=pcsearch&q=a%20b\nnext=1",
            HttpParamBulkMode::Equals,
        );
        assert_eq!(
            equals
                .iter()
                .map(|row| (row.0, row.1.clone(), row.2.clone()))
                .collect::<Vec<_>>(),
            vec![
                (true, "action".to_string(), "zpblog".to_string()),
                (true, "appname".to_string(), "pcsearch".to_string()),
                (true, "q".to_string(), "a b".to_string()),
                (true, "next".to_string(), "1".to_string()),
            ]
        );
    }

    #[gpui::test]
    fn topbar_api_module_opens_sidebar_and_cmd_s_saves_active_request(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);

        // 顶栏入口与数据库模块一致：首页展开 API 面板，不新建占位标签。
        click(cx, "API 模块", selector("topbar-open-http-request".into()));
        assert!(
            redraw_and_bounds(cx, "http-sidebar").is_some(),
            "顶栏入口必须展开 API 侧边栏"
        );
        assert!(
            redraw_and_bounds(cx, "home-module-http").is_some(),
            "API 模块入口应停留在项目首页"
        );
        assert!(
            cx.update(|_, cx| view.read(cx).controller.state().tabs.is_empty()),
            "打开 API 模块不应创建首页占位标签"
        );

        click_collection_action(cx, "添加 HTTP 接口", selector("http-new-request".into()));
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("API 面板的「新建请求」应打开请求标签")
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url input"),
            "http://example.test/home-save",
        );

        #[cfg(target_os = "macos")]
        cx.simulate_keystrokes("cmd-s");
        #[cfg(not(target_os = "macos"))]
        cx.simulate_keystrokes("ctrl-s");
        let saved_id = wait_until(cx, "快捷键保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });
        let saved = storage.load_http_saved_requests().expect("saved requests");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].url, "http://example.test/home-save");
        assert!(!saved_id.is_empty());

        // 再次点 API 模块：与数据库一致，激活最近一个 API 标签而不是回首页。
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(AppCommand::DeactivateTab, cx);
            });
        });
        click(cx, "API 模块", selector("topbar-open-http-request".into()));
        assert_eq!(
            cx.update(|_, cx| view.read(cx).controller.state().active_tab),
            Some(tab_id)
        );
    }

    #[gpui::test]
    fn home_shows_only_http_module_when_database_disabled(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            database_enabled: false,
            http_enabled: true,
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);

        assert!(
            redraw_and_bounds(cx, "home-module-http").is_some(),
            "启用 API 模块时首页显示 API 卡"
        );
        assert!(
            redraw_and_bounds(cx, "home-module-database").is_none(),
            "未启用数据库模块时首页不显示数据库卡"
        );
        assert!(
            redraw_and_bounds(cx, "connection-browser").is_none(),
            "首页不显示数据库侧边栏"
        );
        assert!(
            redraw_and_bounds(cx, "http-sidebar").is_none(),
            "首页不显示 API 侧边栏"
        );

        // API 卡片按钮：与顶栏 API 模块一致，展开 API 面板且不创建标签。
        click(cx, "API 模块按钮", selector("home-open-http".into()));
        assert!(
            redraw_and_bounds(cx, "http-sidebar").is_some(),
            "API 卡片按钮必须展开 API 侧边栏"
        );
        assert!(
            redraw_and_bounds(cx, "home-module-http").is_some(),
            "API 卡片按钮应停留在工作台"
        );
        assert!(
            cx.update(|_, cx| view.read(cx).controller.state().tabs.is_empty()),
            "API 卡片按钮不应创建标签"
        );

        // 点顶栏 API 模块：展开 API 面板，仍停在首页。
        click(cx, "API 模块", selector("topbar-open-http-request".into()));
        assert!(
            redraw_and_bounds(cx, "http-sidebar").is_some(),
            "首页点 API 模块后必须展开 API 面板"
        );
        assert!(
            redraw_and_bounds(cx, "home-module-http").is_some(),
            "首页点 API 模块后仍显示项目首页"
        );
        assert!(
            cx.update(|_, cx| view.read(cx).controller.state().tabs.is_empty()),
            "API 模块入口不应创建占位标签"
        );
    }

    #[gpui::test]
    fn home_hides_http_module_when_http_disabled(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            database_enabled: true,
            http_enabled: false,
            ..Default::default()
        };
        let (_view, _storage, cx) = launch_app(cx, settings);

        assert!(
            redraw_and_bounds(cx, "home-module-database").is_some(),
            "启用数据库模块时首页显示数据库卡"
        );
        assert!(
            redraw_and_bounds(cx, "home-module-http").is_none(),
            "未启用 API 模块时首页不显示 API 卡"
        );

        // 数据库卡片按钮：与顶栏数据库模块一致，展开连接树。
        click(cx, "数据库模块按钮", selector("home-open-database".into()));
        assert!(
            redraw_and_bounds(cx, "connection-browser").is_some(),
            "数据库卡片按钮必须展开数据库侧边栏"
        );

        // 首页点数据库模块：展开连接树，而不是无响应。
        click(cx, "数据库模块", selector("topbar-database-module".into()));
        assert!(
            redraw_and_bounds(cx, "connection-browser").is_some(),
            "首页点数据库模块后必须展开侧边栏"
        );
    }

    /// 工作台 API 卡的「导入接口」复用侧边栏同一个导入弹框。
    #[gpui::test]
    fn home_http_import_button_opens_import_modal(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);

        click(cx, "导入接口", selector("home-import-http".into()));
        assert!(
            redraw_and_bounds(cx, selector("http-import-format:openapi".into())).is_some(),
            "工作台导入按钮必须打开导入弹框"
        );
        assert!(
            cx.update(|_, cx| view.read(cx).http_import_modal.is_some()),
            "导入草稿应已创建"
        );
    }

    /// 父级文件夹的请求头、变量、鉴权和预请求脚本都参与真实发送；请求自身同名头优先。
    #[gpui::test]
    fn folder_settings_are_inherited_by_saved_position(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.http_folders.push(fluxdb_core::HttpFolder {
                    id: "folder-root".into(),
                    parent_id: None,
                    name: "root".into(),
                    sort_order: 0,
                });
                app.http_folders.push(fluxdb_core::HttpFolder {
                    id: "folder-child".into(),
                    parent_id: Some("folder-root".into()),
                    name: "child".into(),
                    sort_order: 0,
                });
                // 集合根级配置优先于「无文件夹」，并继续被下级覆盖。
                app.http_folder_settings.insert(
                    HTTP_ROOT_SETTINGS_ID.into(),
                    fluxdb_core::HttpFolderSettings {
                        headers: "X-Root: {{rootVar}}".into(),
                        variables: "rootVar=root-hv".into(),
                        auth_kind: "bearer".into(),
                        auth_fields: [("token".to_string(), "folder-secret".to_string())]
                            .into_iter()
                            .collect(),
                        pre_request_source: String::new(),
                        post_response_source: String::new(),
                    },
                );
                app.http_folder_settings.insert(
                    "folder-root".into(),
                    fluxdb_core::HttpFolderSettings {
                        headers:
                            "X-Folder: {{folderHeader}}\nX-Var: {{folderHeader}}\nX-Override: folder"
                                .into(),
                        variables: "folderToken=from-folder\nfolderHeader=hv".into(),
                        pre_request_source:
                            "pm.request.headers.set(\"X-Pre\", \"folder-pre\"); console.log(\"folder-pre-ran\");"
                                .into(),
                        post_response_source: String::new(),
                        ..Default::default()
                    },
                );
                // 子文件夹没有鉴权配置，鉴权继续向父级继承；头和变量由子级覆盖。
                app.http_folder_settings.insert(
                    "folder-child".into(),
                    fluxdb_core::HttpFolderSettings {
                        headers: "X-Folder: child".into(),
                        variables: "folderToken=from-child\nfolderHeader=child-hv".into(),
                        ..Default::default()
                    },
                );
                app.http_pending_folders
                    .insert(tab_id, Some("folder-child".into()));
            });
        });
        type_input(
            cx,
            &view,
            |app| app.http_url_inputs.get(&tab_id).cloned().expect("url"),
            &format!("{base_url}/inherit"),
        );
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "批量编辑请求头",
            selector(format!("http-header-bulk:{}", tab_id.0)),
        );
        type_textarea(
            cx,
            &view,
            |app| {
                app.http_headers_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("请求头输入框必须已创建")
            },
            "X-Override: request",
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));

        let raw = received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("本地服务必须收到请求");
        let lower = raw.to_ascii_lowercase();
        assert!(raw.starts_with("GET /inherit "), "请求应发出：{raw}");
        assert!(
            lower.contains("x-folder: child") && !lower.contains("x-folder: hv"),
            "子文件夹请求头应覆盖父级：{raw}"
        );
        assert!(
            lower.contains("x-var: child-hv"),
            "子文件夹变量应覆盖父级并替换请求头模板：{raw}"
        );
        assert!(
            lower.contains("x-root: root-hv"),
            "集合根级共享请求头应参与发送：{raw}"
        );
        assert!(
            lower.contains("x-override: request") && !lower.contains("x-override: folder"),
            "请求自身同名头应覆盖父级：{raw}"
        );
        assert!(
            lower.contains("authorization: bearer folder-secret"),
            "请求鉴权为继承时应使用父级 Bearer：{raw}"
        );
        assert!(lower.contains("x-pre: folder-pre"), "父级预请求脚本应执行：{raw}");

        wait_until(cx, "响应完成", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(state) => state.response.is_some().then_some(()),
                        _ => None,
                    })
            })
        });
        cx.update(|_, cx| {
            let logs = view.read(cx).http_script_logs.get(&tab_id).cloned();
            let logs = logs.expect("预请求脚本日志应进入控制台");
            assert!(
                logs.iter()
                    .any(|log| !log.post && log.message.contains("folder-pre-ran")),
                "前置脚本 console.log 应被记录"
            );
        });
        click(
            cx,
            "控制台分区",
            selector(format!("http-response-section:console:{}", tab_id.0)),
        );
        assert!(
            redraw_and_bounds(cx, selector(format!("http-script-console:{}", tab_id.0))).is_some(),
            "控制台分区应渲染脚本日志列表"
        );
    }

    #[gpui::test]
    fn settings_sidebar_follows_last_workspace_module(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        assert!(
            redraw_and_bounds(cx, "http-sidebar").is_some(),
            "API 标签激活时显示 API 侧边栏"
        );

        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.dispatch(AppCommand::OpenSettings, cx);
            });
        });
        // 设置页是全局页面，沿用进入前的 API 模块，而不是退回数据库侧边栏。
        assert!(
            redraw_and_bounds(cx, "http-sidebar").is_some(),
            "从 API 进入设置后仍显示 API 侧边栏"
        );
        assert!(
            redraw_and_bounds(cx, "connection-browser").is_none(),
            "从 API 进入设置后不应显示数据库侧边栏"
        );
    }

    #[gpui::test]
    fn settings_module_toggle_applies_immediately_and_hides_database_sections(
        cx: &mut TestAppContext,
    ) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);

        click(cx, "打开设置", selector("home-settings".into()));
        assert!(
            redraw_and_bounds(cx, selector("settings-module-card:settings-module-database".into()))
                .is_some(),
            "设置默认打开功能模块分区"
        );
        assert!(
            redraw_and_bounds(cx, selector("settings-module-card:settings-module-http".into()))
                .is_some(),
            "功能模块分区应显示 API 请求卡片"
        );

        click(
            cx,
            "关闭数据库模块",
            selector("settings-module-database-switch".into()),
        );
        let saved = wait_until(cx, "数据库模块关闭落盘", |_| {
            storage
                .load_settings()
                .ok()
                .filter(|saved| !saved.database_enabled)
        });
        assert!(!saved.database_enabled, "模块开关应即时保存");
        cx.update(|_, cx| {
            assert!(
                !view.read(cx).settings_editor_draft.database_enabled,
                "草稿应与已保存设置一致"
            );
            // 即使当前分区指向已隐藏的数据库分区，也应回落到功能模块。
            view.update(cx, |app, _| {
                app.settings_panel_section = SettingsPanelSection::Editor;
            });
        });
        assert!(
            redraw_and_bounds(cx, selector("settings-module-card:settings-module-database".into()))
                .is_some(),
            "数据库分区隐藏后应回落到功能模块"
        );
        assert!(
            redraw_and_bounds(cx, selector("settings-editor-save".into())).is_none(),
            "数据库模块关闭后不应渲染查询编辑器设置"
        );
    }

    #[gpui::test]
    fn settings_network_page_saves_global_proxy(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        click(cx, "打开设置", selector("home-settings".into()));
        cx.update(|window, cx| {
            view.update(cx, |app, cx| {
                app.settings_panel_section = SettingsPanelSection::HttpEnvironments;
                app.http_network_load_inputs(window, cx);
            });
        });
        type_input(
            cx,
            &view,
            |app| app.http_network_proxy_input.clone(),
            "http://127.0.0.1:8080",
        );
        click(
            cx,
            "保存网络设置",
            selector("settings-HttpEnvironments-save".into()),
        );
        let saved = wait_until(cx, "全局代理落盘", |_| {
            storage
                .load_settings()
                .ok()
                .filter(|saved| saved.http_network.proxy_url == "http://127.0.0.1:8080")
        });
        assert_eq!(saved.http_network.proxy_url, "http://127.0.0.1:8080");
    }

    #[gpui::test]
    fn settings_ai_and_mcp_hide_database_items_when_database_disabled(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            database_enabled: false,
            http_enabled: true,
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);

        click(cx, "打开设置", selector("home-settings".into()));
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.settings_panel_section = SettingsPanelSection::AiToolsMcp;
                app.ai_tools_tab = crate::AiToolsTab::Tools;
            });
        });
        assert!(
            redraw_and_bounds(cx, selector("ai-tool:file.read".into())).is_some(),
            "非数据库工具应保留"
        );
        assert!(
            redraw_and_bounds(cx, selector("ai-tool:db.run".into())).is_none(),
            "数据库模块关闭后应隐藏 SQL 工具"
        );
        assert!(
            redraw_and_bounds(cx, selector("ai-tool:page.find_table".into())).is_none(),
            "数据库模块关闭后应隐藏数据库页面工具"
        );
        assert!(
            redraw_and_bounds(cx, selector("ai-tool:connections.list".into())).is_none(),
            "数据库模块关闭后应隐藏连接列表工具"
        );

        click(cx, "本地 MCP 页签", selector("ai-tools-tab:Local MCP".into()));
        assert!(
            redraw_and_bounds(cx, selector("ai-mcp-datasource-new".into())).is_none(),
            "数据库模块关闭后应隐藏 MCP 数据库数据源入口"
        );
        assert!(
            redraw_and_bounds(cx, selector("ai-mcp-global-policy".into())).is_none(),
            "数据库模块关闭后应隐藏 MCP 默认写入策略"
        );
    }

    // ---- P1/P2：SSE、响应预览、响应示例、WebSocket ----

    /// 一次 SSE 响应：先发一个事件，间隔后再发第二个并关闭。
    fn spawn_sse_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind sse server");
        let address = listener.local_addr().expect("sse addr");
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            );
            let _ = stream.write_all(b"d\r\ndata: first\n\n\r\n");
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(600));
            let _ = stream.write_all(b"e\r\ndata: second\n\n\r\n0\r\n\r\n");
        });
        format!("http://{address}")
    }

    fn spawn_markdown_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind markdown server");
        let address = listener.local_addr().expect("markdown addr");
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            }
            let body = b"# Heading\n\n**bold**";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/markdown\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(body);
        });
        format!("http://{address}")
    }

    /// 最小 WebSocket 服务：回一条文本，再回显客户端文本；收到关闭帧后退出。
    fn spawn_websocket_server() -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ws server");
        let address = listener.local_addr().expect("ws addr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => raw.extend_from_slice(&chunk[..read]),
                }
            }
            let request = String::from_utf8_lossy(&raw).to_string();
            use base64::Engine as _;
            use sha1::{Digest as _, Sha1};
            let Some(key) = request.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| value.trim().to_string())
            }) else {
                return;
            };
            let digest = Sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
            let accept = base64::engine::general_purpose::STANDARD.encode(digest);
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                )
                .as_bytes(),
            );
            let write_text = |stream: &mut std::net::TcpStream, text: &str| {
                let mut frame = vec![0x81, text.len() as u8];
                frame.extend_from_slice(text.as_bytes());
                let _ = stream.write_all(&frame);
            };
            write_text(&mut stream, "hello-from-server");
            loop {
                let mut head = [0u8; 2];
                if stream.read_exact(&mut head).is_err() {
                    return;
                }
                let opcode = head[0] & 0x0f;
                let masked = head[1] & 0x80 != 0;
                let mut len = (head[1] & 0x7f) as usize;
                if len == 126 {
                    let mut extended = [0u8; 2];
                    if stream.read_exact(&mut extended).is_err() {
                        return;
                    }
                    len = u16::from_be_bytes(extended) as usize;
                }
                let mut mask = [0u8; 4];
                if masked && stream.read_exact(&mut mask).is_err() {
                    return;
                }
                let mut payload = vec![0u8; len];
                if stream.read_exact(&mut payload).is_err() {
                    return;
                }
                if masked {
                    for (index, byte) in payload.iter_mut().enumerate() {
                        *byte ^= mask[index % 4];
                    }
                }
                match opcode {
                    0x8 => return,
                    0x1 => {
                        let text = String::from_utf8_lossy(&payload).to_string();
                        let _ = tx.send(text.clone());
                        write_text(&mut stream, &format!("echo:{text}"));
                    }
                    _ => {}
                }
            }
        });
        (format!("ws://{address}"), rx)
    }

    fn http_tab_request(
        view: &gpui::Entity<NavicatMain>,
        cx: &mut VisualTestContext,
        tab_id: TabId,
    ) -> fluxdb_app::HttpRequestState {
        cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| match &tab.kind {
                    TabKind::HttpRequest(request) => Some(request.clone()),
                    _ => None,
                })
                .expect("HTTP 请求标签页")
        })
    }

    #[gpui::test]
    fn sse_response_streams_into_the_open_tab(cx: &mut TestAppContext) {
        let url = spawn_sse_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{url}/events"),
        );
        // 增量渲染由 fluxdb-app 的 streaming 单测覆盖；此处验证真实视图的
        // 发送、最终正文与历史落库；测试驱动器会等待后台任务，无法在中间帧取样，
        // 增量回调顺序由 fluxdb-app 的 streaming 单测保证。
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        let request = http_tab_request(&view, cx, tab_id);
        let body = request.response.expect("最终响应").body;
        assert!(body.contains("data: first"), "{body}");
        assert!(body.contains("data: second"), "{body}");
        assert_eq!(
            storage.load_http_history().expect("history").len(),
            1,
            "流式请求完成后仍应写入一条历史"
        );
    }

    #[gpui::test]
    fn markdown_response_preview_toggles_without_leaving_target_view(
        cx: &mut TestAppContext,
    ) {
        let url = spawn_markdown_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{url}/readme"),
        );
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);
        click(
            cx,
            "预览切换",
            selector(format!("http-response-preview-toggle:{}", tab_id.0)),
        );
        cx.update(|_, cx| {
            assert!(
                view.read(cx).http_response_preview.contains(&tab_id),
                "点击后进入预览模式"
            );
        });
        click(
            cx,
            "退出预览",
            selector(format!("http-response-preview-toggle:{}", tab_id.0)),
        );
        cx.update(|_, cx| {
            assert!(
                !view.read(cx).http_response_preview.contains(&tab_id),
                "再次点击回到源码视图"
            );
        });
    }

    #[test]
    fn preview_kind_recognizes_images_and_rejects_truncated_bodies() {
        let mut response = fluxdb_app::HttpResponseState {
            headers: vec![("Content-Type".into(), "image/png".into())],
            body_raw: b"\x89PNG\r\n\x1a\n".to_vec(),
            ..Default::default()
        };
        assert_eq!(
            crate::http_response_preview_kind(&response, crate::HttpResponseBodyFormat::Raw),
            Some(crate::HttpResponsePreviewKind::Image(gpui::ImageFormat::Png))
        );
        response.truncated = true;
        assert_eq!(
            crate::http_response_preview_kind(&response, crate::HttpResponseBodyFormat::Raw),
            None,
            "截断的正文不能按残缺图片渲染"
        );
        assert_eq!(
            crate::http_response_preview_kind(
                &fluxdb_app::HttpResponseState::default(),
                crate::HttpResponseBodyFormat::Markdown
            ),
            Some(crate::HttpResponsePreviewKind::Markdown)
        );
    }

    #[gpui::test]
    fn response_case_saves_encrypted_restores_and_deletes(cx: &mut TestAppContext) {
        let (url, _request_rx) = spawn_json_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("url input")
            },
            &format!("{url}/profile"),
        );
        click(cx, "保存请求", selector(format!("http-save:{}", tab_id.0)));
        let saved_id = wait_until(cx, "保存完成", |cx| {
            cx.update(|_, cx| view.read(cx).http_tab_saved_id.get(&tab_id).cloned())
        });
        click(cx, "发送", selector(format!("http-send:{}", tab_id.0)));
        wait_send_done(cx, &view, tab_id);

        // 拆分按钮右侧箭头打开菜单，再点「保存为用例」。
        let split = wait_until(cx, "保存拆分按钮", |cx| {
            redraw_and_bounds(cx, selector(format!("http-save-split:{}", tab_id.0)))
        });
        cx.simulate_click(
            point(split.origin.x + split.size.width - px(6.), split.center().y),
            Modifiers::default(),
        );
        cx.run_until_parked();
        click(cx, "保存为用例", selector("http-save-as-case".into()));
        click(cx, "测试用例", selector("http-case-type-test".into()));
        type_input(
            cx,
            &view,
            |app| {
                app.http_case_dialog
                    .as_ref()
                    .map(|dialog| dialog.name_input.clone())
                    .expect("用例名称输入框")
            },
            "成功",
        );
        click(cx, "确认保存用例", selector("http-case-confirm".into()));
        let examples = wait_until(cx, "用例写入", |cx| {
            cx.update(|_, _| {
                let examples = storage.load_http_examples().unwrap_or_default();
                (!examples.is_empty()).then_some(examples)
            })
        });
        assert_eq!(examples[0].request_id, saved_id);
        assert_eq!(examples[0].name, "成功");
        assert_eq!(examples[0].case_kind, "test");
        assert!(examples[0].save_response);
        assert_eq!(examples[0].status, 200);
        assert!(examples[0].body.contains("\"token\":\"abc\""));
        assert!(
            cx.debug_bounds(selector(format!("http-case-row:{}", examples[0].id)))
                .is_some(),
            "用例应出现在接口的二级节点"
        );

        // 密文落库：整库二进制里不能出现用例正文。
        let db = std::fs::read(storage.root_dir().join("fluxdb.sqlite")).expect("sqlite");
        assert!(
            !String::from_utf8_lossy(&db).contains("\"token\":\"abc\""),
            "用例响应正文必须加密存储"
        );

        // 先清空当前响应，再点侧边栏用例，确认恢复走的是生产命令链。
        cx.update(|_, cx| {
            let event = view.update(cx, |app, cx| {
                app.dispatch(
                    fluxdb_app::AppCommand::UpdateHttpResponseStream {
                        tab_id,
                        response: fluxdb_app::HttpResponseState::default(),
                    },
                    cx,
                )
            });
            view.update(cx, |app, cx| app.apply_app_event(&event, cx));
        });
        click(
            cx,
            "打开用例",
            selector(format!("http-case-row:{}", examples[0].id)),
        );
        let restored = http_tab_request(&view, cx, tab_id)
            .response
            .expect("恢复后的响应");
        assert!(restored.body.contains("\"token\":\"abc\""), "{}", restored.body);

        // 删除需要二次确认。
        click(
            cx,
            "删除用例",
            selector(format!("http-case-delete:{}", examples[0].id)),
        );
        assert!(
            storage.load_http_examples().expect("examples").len() == 1,
            "第一次点击只进入确认态"
        );
        click(
            cx,
            "确认删除用例",
            selector(format!("http-case-delete:{}", examples[0].id)),
        );
        wait_until(cx, "用例删除", |cx| {
            cx.update(|_, _| storage.load_http_examples().unwrap_or_default().is_empty().then_some(()))
        });
    }

    #[gpui::test]
    fn websocket_tab_connects_sends_receives_and_disconnects(cx: &mut TestAppContext) {
        let (url, server_rx) = spawn_websocket_server();
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, _storage, cx) = launch_app(cx, settings);
        click(cx, "API 模块", selector("topbar-open-http-request".into()));
        click_collection_websocket(cx);
        let tab_id = wait_until(cx, "WebSocket 标签打开", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| matches!(tab.kind, TabKind::WebSocket(_)))
                    .map(|tab| tab.id)
            })
        });
        type_input(
            cx,
            &view,
            |app| {
                app.websocket_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("ws url input")
            },
            &url,
        );
        click(
            cx,
            "连接 WebSocket",
            selector(format!("websocket-connect:{}", tab_id.0)),
        );
        wait_until(cx, "收到服务端消息", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::WebSocket(state)
                            if state.status == fluxdb_app::WebSocketStatus::Connected =>
                        {
                            state
                                .messages
                                .iter()
                                .any(|message| message.text == "hello-from-server")
                                .then_some(())
                        }
                        _ => None,
                    })
            })
        });

        type_input(
            cx,
            &view,
            |app| {
                app.websocket_message_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("ws message input")
            },
            "hi-from-client",
        );
        click(
            cx,
            "发送 WebSocket 消息",
            selector(format!("websocket-send:{}", tab_id.0)),
        );
        assert_eq!(
            server_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("服务端收到文本帧"),
            "hi-from-client"
        );
        wait_until(cx, "回显到达", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::WebSocket(state) => state
                            .messages
                            .iter()
                            .any(|message| message.text == "echo:hi-from-client")
                            .then_some(()),
                        _ => None,
                    })
            })
        });

        click(
            cx,
            "断开 WebSocket",
            selector(format!("websocket-connect:{}", tab_id.0)),
        );
        wait_until(cx, "断开完成", |cx| {
            cx.update(|_, cx| {
                let app = view.read(cx);
                let status = app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::WebSocket(state) => Some(state.status),
                        _ => None,
                    });
                (status == Some(fluxdb_app::WebSocketStatus::Disconnected)
                    && !app.websocket_sessions.contains_key(&tab_id))
                .then_some(())
            })
        });
    }

    #[gpui::test]
    fn websocket_request_saves_and_reopens(cx: &mut TestAppContext) {
        let settings = Settings {
            locale: "en".into(),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        click(cx, "API 模块", selector("topbar-open-http-request".into()));
        click_collection_websocket(cx);
        let tab_id = wait_until(cx, "WebSocket 标签打开", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| matches!(tab.kind, TabKind::WebSocket(_)))
                    .map(|tab| tab.id)
            })
        });
        let url = "wss://example.test/socket";
        type_input(
            cx,
            &view,
            |app| {
                app.websocket_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("ws url input")
            },
            url,
        );
        click(
            cx,
            "保存 WebSocket",
            selector(format!("websocket-save:{}", tab_id.0)),
        );
        let saved_id = wait_until(cx, "WebSocket 保存完成", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .websocket_tab_saved_id
                    .get(&tab_id)
                    .cloned()
            })
        });
        let saved = storage
            .load_http_saved_requests()
            .expect("load saved requests");
        assert_eq!(saved.len(), 1);
        assert!(saved[0].is_websocket());
        assert_eq!(saved[0].method, "WS");
        assert_eq!(saved[0].url, url);
        assert_eq!(saved[0].name, url);
        cx.update(|_, cx| {
            let app = view.read(cx);
            let tab = app
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .expect("ws tab");
            assert!(!tab.dirty);
        });

        // 解除绑定后点侧栏行，模拟关闭标签后重新打开。
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.websocket_tab_saved_id.remove(&tab_id);
            });
        });
        click(
            cx,
            "打开已保存 WebSocket",
            selector(format!("http-saved-request:{}", saved_id)),
        );
        let reopened = wait_until(cx, "WebSocket 重新打开", |cx| {
            cx.update(|_, cx| {
                let app = view.read(cx);
                app.controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| {
                        tab.id != tab_id
                            && matches!(
                                &tab.kind,
                                TabKind::WebSocket(state) if state.url == url
                            )
                    })
                    .map(|tab| tab.id)
            })
        });
        cx.update(|_, cx| {
            let app = view.read(cx);
            let tab = app
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == reopened)
                .expect("reopened ws tab");
            match &tab.kind {
                TabKind::WebSocket(state) => {
                    assert_eq!(state.name.as_deref(), Some(url));
                    assert_eq!(state.url, url);
                }
                _ => panic!("应重新打开 WebSocket 标签"),
            }
            assert_eq!(
                app.websocket_tab_saved_id.get(&reopened).map(String::as_str),
                Some(saved_id.as_str())
            );
        });
    }

    #[gpui::test]
    fn failed_request_keeps_response_panel_with_error_and_request_headers(
        cx: &mut TestAppContext,
    ) {
        // 127.0.0.1:1 没有监听：稳定触发传输层失败，不需要外部网络。
        let settings = seeded_settings("http://127.0.0.1:1");
        let (view, _storage, cx) = launch_app(cx, settings);
        open_http_request_module(cx);
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| matches!(tab.kind, TabKind::HttpRequest(_)))
                .map(|tab| tab.id)
                .expect("必须新建 HTTP 请求标签页")
        });
        type_input(
            cx,
            &view,
            |app| {
                app.http_url_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("URL 输入框必须已创建")
            },
            "http://127.0.0.1:1/health",
        );
        // 给本次请求加一个头，失败后「请求头」分区应展示真正发出的值。
        click(
            cx,
            "请求头分区",
            selector(format!("http-request-section:headers:{}", tab_id.0)),
        );
        click(
            cx,
            "添加请求头行",
            selector(format!("http-header-add-row:{}", tab_id.0)),
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_header_key_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("请求头 Key 输入框必须已创建")
            },
            "X-Failed-Test",
        );
        type_input(
            cx,
            &view,
            |app| {
                app.http_header_value_inputs
                    .get(&(tab_id, 0))
                    .cloned()
                    .expect("请求头 Value 输入框必须已创建")
            },
            "kept",
        );

        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        let message = wait_until(cx, "请求失败", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(state) => {
                            state.error.as_ref().map(|error| error.message.clone())
                        }
                        _ => None,
                    })
            })
        });
        assert!(
            message.contains("无法连接") || message.contains("请求失败"),
            "失败原因必须具体：{message}"
        );

        // 默认落在「请求异常」分区，而不是只剩一行红字。
        assert!(
            redraw_and_bounds(cx, "http-error-content").is_some(),
            "失败后必须显示响应窗口与异常分区"
        );
        click(
            cx,
            "请求头分区",
            selector(format!("http-response-section:headers:{}", tab_id.0)),
        );
        assert!(
            redraw_and_bounds(cx, "http-headers-table").is_some(),
            "失败后请求头分区应展示实际发出的请求头"
        );
        click(
            cx,
            "控制台分区",
            selector(format!("http-response-section:console:{}", tab_id.0)),
        );
        assert!(
            redraw_and_bounds(
                cx,
                selector(format!("http-script-console:{}", tab_id.0))
            )
            .is_some(),
            "失败后仍应能查看脚本控制台"
        );
    }

    #[gpui::test]
    fn opening_saved_request_keeps_selected_environment_for_scripts(cx: &mut TestAppContext) {
        let (base_url, received) = spawn_echo_server();
        let env = |id: &str, name: &str, who: &str| HttpEnvironment {
            id: id.into(),
            name: name.into(),
            base_url: base_url.clone(),
            variables: vec![HttpEnvironmentVariable {
                name: "who".into(),
                value: who.into(),
            }],
        };
        let settings = Settings {
            locale: "en".into(),
            http_environments: vec![env("a", "A", "alice"), env("b", "B", "bob")],
            http_active_environment_id: Some("a".into()),
            ..Default::default()
        };
        let (view, storage, cx) = launch_app(cx, settings);
        let saved = fluxdb_core::SavedHttpRequest {
            id: "saved-b".into(),
            name: "uses b".into(),
            kind: String::new(),
            method: "GET".into(),
            url: format!("{base_url}/probe"),
            host_override: None,
            headers: String::new(),
            body: String::new(),
            body_kind: String::new(),
            body_language: String::new(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: Some("b".into()),
            collection: String::new(),
            folder_id: None,
            sort_order: 0,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: String::new(),
            post_response_source: String::new(),
            auth_kind: String::new(),
            auth_fields: Default::default(),
            transport: Default::default(),
        };
        storage.save_http_saved_request(&saved).expect("save");
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.http_saved_requests.push(saved.clone());
                cx.notify();
            });
        });
        click(
            cx,
            "API 模块",
            selector("topbar-open-http-request".into()),
        );
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.http_collections_open = true;
                app.http_folder_collapsed.clear();
                cx.notify();
            });
        });
        click(
            cx,
            "打开已保存请求",
            selector("http-saved-request:saved-b".into()),
        );
        let (tab_id, active_env) = cx.update(|_, cx| {
            let app = view.read(cx);
            let tab_id = app
                .controller
                .state()
                .active_tab()
                .map(|tab| tab.id)
                .expect("已保存请求应打开标签");
            (tab_id, app.http_active_environment.clone())
        });
        assert_eq!(
            active_env.as_deref(),
            Some("a"),
            "打开请求不得静默切换当前环境"
        );

        click(
            cx,
            "脚本分区",
            selector(format!("http-request-section:scripts:{}", tab_id.0)),
        );
        add_custom_script(cx, tab_id, "pre");
        type_editor(
            cx,
            &view,
            |app| {
                app.http_pre_script_inputs
                    .get(&tab_id)
                    .cloned()
                    .expect("前置脚本编辑器必须已创建")
            },
            r#"console.log("who", pm.environment.get("who"));"#,
        );
        click(cx, "发送请求", selector(format!("http-send:{}", tab_id.0)));
        received
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("本地服务必须收到请求");
        wait_until(cx, "响应落地", |cx| {
            cx.update(|_, cx| {
                view.read(cx)
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.response.is_some().then_some(()),
                        _ => None,
                    })
            })
        });
        cx.update(|_, cx| {
            let logs = view.read(cx).http_script_logs.get(&tab_id).cloned();
            let logs = logs.expect("前置脚本日志应进入控制台");
            assert!(
                logs.iter()
                    .any(|log| !log.post && log.message.contains("who alice")),
                "脚本必须读取当前环境变量：{:?}",
                logs.iter().map(|log| log.message.as_str()).collect::<Vec<_>>()
            );
        });
    }
}
