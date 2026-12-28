/// MongoDB 命令工作台语义投影：草稿与运行候选进入发布物，写动作需审批，本地动作走能力入口。
#[gpui::test]
fn mongo_workbench_surface_projects_and_updates_draft(cx: &mut TestAppContext) {
    use fluxdb_app::{AppCommand, AppEvent, CandidateId, PageAction, ReceiptOutcome, TabKind};
    use fluxdb_core::{ConnectionConfig, ConnectionId, DatabaseKind, Endpoint};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut controller = AppController::new();
    controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
        id: ConnectionId(1),
        name: "Mongo workbench".into(),
        kind: DatabaseKind::MongoDb,
        endpoint: Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 27017,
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
    }]));
    let AppEvent::TabOpened(tab_id) = controller.dispatch(AppCommand::OpenMongoWorkbench {
        connection_id: ConnectionId(1),
        database: "app".into(),
    }) else {
        panic!("mongo workbench tab");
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
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();

    view.update_in(cx, |app, _window, cx| {
        app.dispatch(
            AppCommand::UpdateMongoWorkbenchText {
                tab_id,
                text: "db.users.find({})".into(),
            },
            cx,
        );
        app.pilot_publish_active_page(cx);
    });
    let page_action = view.update_in(cx, |app, _window, _cx| {
        let broker = app.controller.ui_page_broker();
        let page = broker.active_page().expect("active page");
        let publication = broker.latest(&page).expect("publication");
        let run = publication
            .candidate(&CandidateId(
                "mongo-command/run_mongo_workbench".into(),
            ))
            .expect("run candidate");
        assert!(run.requires_approval, "shell execution requires approval");
        assert_eq!(run.effect, fluxdb_app::CandidateEffect::ExternalSideEffect);
        assert!(
            publication
                .candidate(&CandidateId(
                    "mongo-command/set_mongo_workbench_text".into()
                ))
                .is_some(),
            "draft mutation must be exposed"
        );
        let revision = publication.revision;
        PageAction {
            action_id: fluxdb_app::ActionId("mongo-set-text".into()),
            page,
            expected_revision: revision,
            candidate_id: CandidateId("mongo-command/set_mongo_workbench_text".into()),
            args: serde_json::json!({ "text": "db.users.countDocuments({})" }),
        }
    });
    let action_id = page_action.action_id.clone();
    view.update_in(cx, |app, window, cx| {
        app.apply_ai_page_action(page_action, window, cx);
    });
    let receipt = cx
        .update(|_, cx| {
            view.read(cx)
                .controller
                .ui_page_broker()
                .take_receipt(&action_id)
        })
        .expect("receipt");
    assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
    cx.update(|_, cx| {
        let state = view.read(cx).controller.state();
        let tab = state.tabs.iter().find(|tab| tab.id == tab_id).expect("tab");
        match &tab.kind {
            TabKind::MongoWorkbench(workbench) => {
                assert_eq!(workbench.text, "db.users.countDocuments({})");
            }
            _ => panic!("mongo workbench tab expected"),
        }
    });
}
