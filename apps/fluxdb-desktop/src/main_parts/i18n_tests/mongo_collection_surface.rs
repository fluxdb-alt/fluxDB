    /// MongoDB 集合页签：共享 TabBar 自动投影分节/展示方式，Agent select 与点击走同一入口。
    #[gpui::test]
    fn mongo_collection_tabs_use_shared_surface(cx: &mut TestAppContext) {
        use fluxdb_app::{ActionId, AppCommand, CandidateId, PageAction, ReceiptOutcome};
        use fluxdb_core::{
            ConnectionConfig, ConnectionId, DatabaseKind, Endpoint, ObjectKind, ObjectPath,
        };

        let _guard = locale_guard();
        let temp = tempfile::tempdir().expect("isolated profile");
        let storage = FileStorage::new(temp.path().join("profile"));
        init_i18n(
            &app_assets_base_path().join("locales"),
            &storage.root_dir().join("locales"),
            "en",
        );
        let mut controller = AppController::new();
        let connection_id = ConnectionId(22);
        controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
            id: connection_id,
            name: "mongo tabs".into(),
            kind: DatabaseKind::MongoDb,
            endpoint: Endpoint::Tcp {
                host: "127.0.0.1".into(),
                port: 27017,
                database: None,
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
        view.update(cx, |app, cx| {
            app.dispatch(
                AppCommand::OpenMongoCollection {
                    object: ObjectPath {
                        connection_id,
                        database: Some("shop".into()),
                        schema: None,
                        name: "orders".into(),
                        kind: ObjectKind::Collection,
                    },
                    read_only: false,
                },
                cx,
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let tab_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .active_tab
                .expect("mongo collection tab is active")
        });
        let section_id = format!("mongo-section-tabs:{}:1/select", tab_id.0);
        let display_id = format!("mongo-display-tabs:{}:2/select", tab_id.0);

        let (page, revision, candidates) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            (
                page,
                publication.revision,
                publication
                    .candidates
                    .iter()
                    .map(|candidate| candidate.id.0.clone())
                    .collect::<Vec<_>>(),
            )
        });
        assert!(candidates.contains(&section_id));
        assert!(candidates.contains(&display_id));

        let action = PageAction {
            action_id: ActionId("mongo-select-section".into()),
            page,
            expected_revision: revision,
            candidate_id: CandidateId(section_id),
            args: serde_json::json!({}),
        };
        let action_id = action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(action, window, cx);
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
            let crate::TabKind::MongoCollection(mongo) = &tab.kind else {
                panic!("mongo collection tab expected");
            };
            assert_eq!(mongo.section, crate::MongoSection::Aggregation);
        });
    }
