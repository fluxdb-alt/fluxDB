/// 页面写操作审批：审批卡未批准前不执行，拒绝不改状态，批准后走同一能力入口执行。
#[gpui::test]
fn page_write_action_requires_confirmation_before_executing(cx: &mut TestAppContext) {
    use fluxdb_app::{AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome};
    use fluxdb_core::{ConnectionConfig, ConnectionId, DatabaseKind, Endpoint, Settings};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    let settings = Settings {
        locale: "en".into(),
        show_sidebar: false,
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
        name: "Approval scope".into(),
        kind: DatabaseKind::Postgres,
        endpoint: Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 5432,
            database: Some("app".into()),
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
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenQueryEditorInDatabase {
        connection_id: ConnectionId(1),
        database: Some("app".into()),
        schema: None,
    }) else {
        panic!("query tab");
    };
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

    let candidate_id = CandidateId("sql-editor/set_query_text".into());
    let page_action = view.update_in(cx, |app, _window, cx| {
        app.pilot_publish_active_page(cx);
        let broker = app.controller.ui_page_broker();
        let page = broker.active_page().expect("active page");
        let revision = broker.latest(&page).expect("publication").revision;
        let binding = app
            .ai_chat
            .surface_bindings
            .get_mut(&candidate_id)
            .expect("set_query_text binding");
        // 用现有本地动作模拟需要审批的页面动作，避免依赖真实数据库连接。
        binding.requires_approval = true;
        PageAction {
            action_id: fluxdb_app::ActionId("approval-reject".into()),
            page,
            expected_revision: revision,
            candidate_id: candidate_id.clone(),
            args: serde_json::json!({ "text": "SELECT 42" }),
        }
    });
    let reject_action_id = page_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(page_action, window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| view.read(cx).pending_surface_approval.is_some()),
        "approval modal must be visible"
    );

    let reject = cx
        .debug_bounds("page-approval-reject")
        .expect("reject button");
    cx.simulate_click(reject.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).pending_surface_approval.is_none()));
    let rejected = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&reject_action_id)
        })
        .expect("reject receipt");
    assert_eq!(rejected.outcome, ReceiptOutcome::Denied);
    assert_eq!(query_text(&view, cx, tab_id), "");

    let approve_action = view.update_in(cx, |app, _window, _cx| {
        let broker = app.controller.ui_page_broker();
        let page = broker.active_page().expect("active page");
        let revision = broker.latest(&page).expect("publication").revision;
        PageAction {
            action_id: fluxdb_app::ActionId("approval-approve".into()),
            page,
            expected_revision: revision,
            candidate_id: candidate_id.clone(),
            args: serde_json::json!({ "text": "SELECT 42" }),
        }
    });
    let approve_action_id = approve_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(approve_action, window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    let approve = cx
        .debug_bounds("page-approval-approve")
        .expect("approve button");
    cx.simulate_click(approve.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| view.read(cx).pending_surface_approval.is_none()));
    let approved = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&approve_action_id)
        })
        .expect("approve receipt");
    assert_eq!(approved.outcome, ReceiptOutcome::Ok);
    assert_eq!(query_text(&view, cx, tab_id), "SELECT 42");
}

fn query_text(
    view: &gpui::Entity<NavicatMain>,
    cx: &mut VisualTestContext,
    tab_id: fluxdb_app::TabId,
) -> String {
    cx.update(|_, cx| {
        view.read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                fluxdb_app::TabKind::QueryEditor(editor) => Some(editor.active().text.clone()),
                _ => None,
            })
            .unwrap_or_default()
    })
}
