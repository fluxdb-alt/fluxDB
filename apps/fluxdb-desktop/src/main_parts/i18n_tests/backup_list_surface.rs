    /// 备份列表：有界缓存投影、行动作复用现有弹框、删除需审批并刷新缓存。
    #[gpui::test]
    fn backup_list_surface_projects_bounded_cache_and_requires_delete_approval(
        cx: &mut TestAppContext,
    ) {
        use fluxdb_app::{AppCommand, ActionId, CandidateId, PageAction, ReceiptOutcome};
        use fluxdb_core::{
            ConnectionConfig, ConnectionId, DatabaseKind, Endpoint, ObjectKind, ObjectPath,
            Settings,
        };
        use fluxdb_storage::BackupRecord;

        let _guard = locale_guard();
        let temp = tempfile::tempdir().expect("isolated profile");
        let storage = FileStorage::new(temp.path().join("profile"));
        let backup_dir = temp.path().join("backups");
        fs::create_dir_all(&backup_dir).expect("backup dir");
        let settings = Settings {
            locale: "en".into(),
            backup_dir: backup_dir.to_string_lossy().into_owned(),
            show_sidebar: false,
            ..Default::default()
        };
        storage.save_settings(&settings).expect("settings");
        init_i18n(
            &app_assets_base_path().join("locales"),
            &storage.root_dir().join("locales"),
            "en",
        );
        let records: Vec<BackupRecord> = (1..=201)
            .map(|index| BackupRecord {
                id: format!("backup-{index}"),
                connection_id: ConnectionId(1),
                database: "app".into(),
                output_path: backup_dir.join(format!("app-{index}.sql")).to_string_lossy().into_owned(),
                created_unix: index,
                size: 1024,
                tables: Some(vec!["users".into()]),
                include_views: false,
                note: format!("note {index}"),
                manifest: None,
            })
            .collect();
        storage.save_backup_records(&records).expect("backup records");

        let mut controller = AppController::new();
        controller.dispatch(AppCommand::SaveSettings(settings));
        controller.dispatch(AppCommand::ReplaceConnections(vec![ConnectionConfig {
            id: ConnectionId(1),
            name: "Backup scope".into(),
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

        view.update(cx, |app, cx| {
            app.dispatch(
                AppCommand::OpenBackupList(ObjectPath {
                    connection_id: ConnectionId(1),
                    database: Some("app".into()),
                    schema: None,
                    name: "app".into(),
                    kind: ObjectKind::Database,
                }),
                cx,
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        let (page, revision, state, candidates) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            let candidates = publication
                .candidates
                .iter()
                .map(|candidate| {
                    (
                        candidate.id.0.clone(),
                        candidate.op.clone(),
                        candidate.requires_approval,
                    )
                })
                .collect::<Vec<_>>();
            (
                page,
                publication.revision,
                publication.snapshot.state.clone(),
                candidates,
            )
        });
        assert_eq!(state["row_count"], 200, "缓存应截断到 200 条");
        assert_eq!(state["cache_truncated"], serde_json::json!(true));
        assert_eq!(state["projection_truncated"], serde_json::json!(true));
        assert_eq!(
            state["rows"].as_array().expect("rows").len(),
            20,
            "语义投影只暴露有界前 20 条"
        );
        assert_eq!(state["rows"][0]["file_name"], "app-201.sql");
        assert!(
            serde_json::to_vec(&state).expect("state bytes").len() < 48 * 1024,
            "快照状态必须低于协议上限"
        );
        for id in ["backup-new/press", "backup-restore-from-file/press", "backup-refresh/press"] {
            assert!(candidates.iter().any(|(candidate, op, approval)| {
                candidate == id && op == "press" && !approval
            }), "备份工具栏共享按钮应暴露 {id}");
        }
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "backup-row:1/view_backup_tables" && op == "view_backup_tables" && !approval
        }));
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "backup-row:1/delete_backup" && op == "delete_backup" && *approval
        }));

        let view_tables = PageAction {
            action_id: ActionId("backup-view-tables".into()),
            page: page.clone(),
            expected_revision: revision,
            candidate_id: CandidateId("backup-row:1/view_backup_tables".into()),
            args: serde_json::json!({ "row": 1 }),
        };
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(view_tables, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).backup_tables_modal.is_some()));
        let receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&ActionId("backup-view-tables".into()))
            })
            .expect("view tables receipt");
        assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (close_tables_action, close_tables_id) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(publication.candidates.iter().any(|candidate| {
                candidate.id.0 == "backup-tables-modal/close" && candidate.op == "close"
            }));
            let action_id = ActionId("backup-close-tables".into());
            let action = PageAction {
                action_id: action_id.clone(),
                page,
                expected_revision: publication.revision,
                candidate_id: CandidateId("backup-tables-modal/close".into()),
                args: serde_json::json!({}),
            };
            (action, action_id)
        });
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(close_tables_action, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).backup_tables_modal.is_none()));
        let receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&close_tables_id)
            })
            .expect("close tables receipt");
        assert_eq!(receipt.outcome, ReceiptOutcome::Ok);

        let (new_backup_action, new_backup_id) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let revision = broker.latest(&page).expect("publication").revision;
            let action_id = ActionId("backup-new".into());
            let action = PageAction {
                action_id: action_id.clone(),
                page,
                expected_revision: revision,
                candidate_id: CandidateId("backup-new/press".into()),
                args: serde_json::json!({}),
            };
            (action, action_id)
        });
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(new_backup_action, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.update(|_, cx| view.read(cx).pending_backup_modal.is_some()));
        let receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&new_backup_id)
            })
            .expect("new backup receipt");
        assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
        view.update(cx, |app, cx| {
            app.pending_backup_modal = None;
            cx.notify();
        });

        let (delete_action, delete_id) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let revision = broker.latest(&page).expect("publication").revision;
            let action_id = ActionId("backup-delete".into());
            let action = PageAction {
                action_id: action_id.clone(),
                page,
                expected_revision: revision,
                candidate_id: CandidateId("backup-row:1/delete_backup".into()),
                args: serde_json::json!({ "row": 1 }),
            };
            (action, action_id)
        });
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(delete_action, window, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.update(|_, cx| view.read(cx).pending_surface_approval.is_some()),
            "删除备份必须先进入审批"
        );
        assert_eq!(
            cx.update(|_, cx| view
                .read(cx)
                .storage
                .load_backup_records()
                .expect("records")
                .len()),
            201,
            "未批准前不能删除备份记录"
        );
        view.update_in(cx, |app, window, cx| {
            app.approve_pending_surface_approval(window, cx);
        });
        cx.run_until_parked();
        let receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&delete_id)
            })
            .expect("delete receipt");
        assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
        assert_eq!(
            cx.update(|_, cx| view
                .read(cx)
                .storage
                .load_backup_records()
                .expect("records")
                .len()),
            200
        );
        let (row_count, cache_truncated) = cx.update(|_, cx| {
            let app = view.read(cx);
            let cache = app
                .backup_list_cache
                .get(&(ConnectionId(1), "app".to_string()))
                .expect("cache");
            (cache.rows.len(), cache.truncated)
        });
        assert_eq!(row_count, 200);
        assert!(!cache_truncated, "删除后刷新缓存应解除截断");
    }
