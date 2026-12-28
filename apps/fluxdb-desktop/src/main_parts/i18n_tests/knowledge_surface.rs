    /// 知识库检索输入：共享输入框自动进入快照，Agent set_text 走与人工输入相同的更新入口。
    #[gpui::test]
    fn knowledge_search_input_shared_surface_sets_query(cx: &mut TestAppContext) {
        use fluxdb_app::{ActionId, AppCommand, CandidateId, PageAction, ReceiptOutcome};
        use fluxdb_core::Settings;

        let _guard = locale_guard();
        let temp = tempfile::tempdir().expect("isolated profile");
        let storage = FileStorage::new(temp.path().join("profile"));
        storage
            .save_settings(&Settings {
                locale: "en".into(),
                show_sidebar: true,
                ..Default::default()
            })
            .expect("settings");
        init_i18n(
            &app_assets_base_path().join("locales"),
            &storage.root_dir().join("locales"),
            "en",
        );
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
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
        view.update(cx, |app, cx| {
            app.dispatch(AppCommand::OpenKnowledge, cx);
            app.dispatch(
                AppCommand::SetKnowledgeMode {
                    mode: crate::KnowledgeMode::Search,
                },
                cx,
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        let (page, revision, candidates, state) = view.update(cx, |app, cx| {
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
                candidates,
                publication.snapshot.state.clone(),
            )
        });
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "knowledge-search-input/set_text" && op == "set_text" && !approval
        }));
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "knowledge-nav-search/select" && op == "select" && !approval
        }));
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "knowledge-nav-documents/select" && op == "select" && !approval
        }));
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "knowledge-sidebar-new-folder/press" && op == "press" && !approval
        }));
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "knowledge-sidebar-new-note/press" && op == "press" && !approval
        }));
        assert!(candidates.iter().any(|(id, op, approval)| {
            id == "knowledge-sidebar-title-new-note/press" && op == "press" && !approval
        }));
        let input_node = state["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|node| node["ref"] == "knowledge-search-input")
            .expect("shared input node");
        assert_eq!(input_node["role"], "input");
        assert_eq!(input_node["value"], "");

        let action = PageAction {
            action_id: ActionId("knowledge-search-text".into()),
            page,
            expected_revision: revision,
            candidate_id: CandidateId("knowledge-search-input/set_text".into()),
            args: serde_json::json!({ "text": "orders" }),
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
            let app = view.read(cx);
            assert_eq!(app.controller.state().knowledge.search_query, "orders");
            assert_eq!(app.knowledge_ui.search_input.read(cx).value().as_ref(), "orders");
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (clear_page, clear_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId("knowledge-search-clear/press".into()))
                    .is_some(),
                "search clear button must be exposed"
            );
            (page, publication.revision)
        });
        let clear_action = PageAction {
            action_id: ActionId("knowledge-search-clear".into()),
            page: clear_page,
            expected_revision: clear_revision,
            candidate_id: CandidateId("knowledge-search-clear/press".into()),
            args: serde_json::json!({}),
        };
        let clear_action_id = clear_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(clear_action, window, cx);
        });
        let clear_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&clear_action_id)
            })
            .expect("clear receipt");
        assert_eq!(clear_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert_eq!(app.controller.state().knowledge.search_query, "");
            assert!(app.knowledge_ui.search_input.read(cx).value().is_empty());
        });

        let (nav_page, nav_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let revision = broker.latest(&page).expect("publication").revision;
            (page, revision)
        });
        let nav_action = PageAction {
            action_id: ActionId("knowledge-nav-documents".into()),
            page: nav_page,
            expected_revision: nav_revision,
            candidate_id: CandidateId("knowledge-nav-documents/select".into()),
            args: serde_json::json!({}),
        };
        let nav_action_id = nav_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(nav_action, window, cx);
        });
        let nav_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&nav_action_id)
            })
            .expect("nav receipt");
        assert_eq!(nav_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).controller.state().knowledge.mode,
                crate::KnowledgeMode::Document
            );
        });

        view.update(cx, |app, cx| {
            app.dispatch(
                AppCommand::CreateKnowledgeDocument {
                    kind: fluxdb_core::KnowledgeDocumentKind::Markdown,
                    folder_id: None,
                    title: Some("Draft".into()),
                },
                cx,
            );
        });
        view.update_in(cx, |app, window, cx| {
            app.knowledge_ui.show_list = false;
            app.sync_knowledge_inputs(window, cx);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (title_page, title_revision, title_state) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId("knowledge-title-input/set_text".into()))
                    .is_some(),
                "title input must be exposed"
            );
            (
                page,
                publication.revision,
                publication.snapshot.state.clone(),
            )
        });
        let title_node = title_state["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .find(|node| node["ref"] == "knowledge-title-input")
            .expect("shared title input node");
        assert_eq!(title_node["value"], "Draft");
        let title_action = PageAction {
            action_id: ActionId("knowledge-title-text".into()),
            page: title_page,
            expected_revision: title_revision,
            candidate_id: CandidateId("knowledge-title-input/set_text".into()),
            args: serde_json::json!({ "text": "Orders" }),
        };
        let title_action_id = title_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(title_action, window, cx);
        });
        let title_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&title_action_id)
            })
            .expect("title receipt");
        assert_eq!(title_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert_eq!(app.controller.state().knowledge.draft_title, "Orders");
            assert_eq!(
                app.knowledge_ui.title_input.read(cx).value().as_ref(),
                "Orders"
            );
        });

        let (view_mode_page, view_mode_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            for id in [
                "knowledge-tab-add/press",
                "knowledge-toggle-aside/press",
                "knowledge-view-mode:0/select",
                "knowledge-view-mode:1/select",
                "knowledge-view-mode:2/select",
            ] {
                assert!(
                    publication.candidate(&CandidateId(id.into())).is_some(),
                    "shared document control {id} must be exposed"
                );
            }
            (page, publication.revision)
        });
        let view_mode_action = PageAction {
            action_id: ActionId("knowledge-view-mode-preview".into()),
            page: view_mode_page,
            expected_revision: view_mode_revision,
            candidate_id: CandidateId("knowledge-view-mode:1/select".into()),
            args: serde_json::json!({}),
        };
        let view_mode_action_id = view_mode_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(view_mode_action, window, cx);
        });
        let view_mode_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&view_mode_action_id)
            })
            .expect("view mode receipt");
        assert_eq!(view_mode_receipt.outcome, ReceiptOutcome::Ok);
        let aside_before = cx.update(|_, cx| {
            let app = view.read(cx);
            assert_eq!(
                app.knowledge_ui.doc_view_mode,
                crate::KnowledgeDocViewMode::Preview
            );
            app.knowledge_ui.show_document_aside
        });
        let (aside_page, aside_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let revision = broker.latest(&page).expect("publication").revision;
            (page, revision)
        });
        let aside_action = PageAction {
            action_id: ActionId("knowledge-toggle-aside".into()),
            page: aside_page,
            expected_revision: aside_revision,
            candidate_id: CandidateId("knowledge-toggle-aside/press".into()),
            args: serde_json::json!({}),
        };
        let aside_action_id = aside_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(aside_action, window, cx);
        });
        let aside_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&aside_action_id)
            })
            .expect("aside receipt");
        assert_eq!(aside_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            assert_ne!(
                view.read(cx).knowledge_ui.show_document_aside,
                aside_before
            );
        });
        let (delete_page, delete_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId("knowledge-delete/press".into()))
                    .is_some(),
                "delete trigger must be exposed"
            );
            (page, publication.revision)
        });
        let delete_action = PageAction {
            action_id: ActionId("knowledge-delete".into()),
            page: delete_page,
            expected_revision: delete_revision,
            candidate_id: CandidateId("knowledge-delete/press".into()),
            args: serde_json::json!({}),
        };
        let delete_action_id = delete_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(delete_action, window, cx);
        });
        let delete_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&delete_action_id)
            })
            .expect("delete trigger receipt");
        assert_eq!(delete_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            assert!(view.read(cx).knowledge_ui.pending_delete.is_some());
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (delete_cancel_page, delete_cancel_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId("knowledge-delete-cancel/press".into()))
                    .is_some(),
                "delete modal cancel must be exposed"
            );
            (page, publication.revision)
        });
        let delete_cancel_action = PageAction {
            action_id: ActionId("knowledge-delete-cancel".into()),
            page: delete_cancel_page,
            expected_revision: delete_cancel_revision,
            candidate_id: CandidateId("knowledge-delete-cancel/press".into()),
            args: serde_json::json!({}),
        };
        let delete_cancel_action_id = delete_cancel_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(delete_cancel_action, window, cx);
        });
        let delete_cancel_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&delete_cancel_action_id)
            })
            .expect("delete cancel receipt");
        assert_eq!(delete_cancel_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            assert!(view.read(cx).knowledge_ui.pending_delete.is_none());
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        let (filter_page, filter_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId(
                        "knowledge-sidebar-filter-input/set_text".into()
                    ))
                    .is_some(),
                "sidebar filter input must be exposed"
            );
            (page, publication.revision)
        });
        let filter_action = PageAction {
            action_id: ActionId("knowledge-sidebar-filter-text".into()),
            page: filter_page,
            expected_revision: filter_revision,
            candidate_id: CandidateId("knowledge-sidebar-filter-input/set_text".into()),
            args: serde_json::json!({ "text": "orders" }),
        };
        let filter_action_id = filter_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(filter_action, window, cx);
        });
        let filter_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&filter_action_id)
            })
            .expect("filter receipt");
        assert_eq!(filter_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert_eq!(app.knowledge_ui.sidebar_filter, "orders");
            assert_eq!(
                app.knowledge_ui
                    .sidebar_filter_input
                    .read(cx)
                    .value()
                    .as_ref(),
                "orders"
            );
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (filter_clear_page, filter_clear_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId(
                        "knowledge-sidebar-filter-clear/press".into()
                    ))
                    .is_some(),
                "sidebar filter clear button must be exposed"
            );
            (page, publication.revision)
        });
        let filter_clear_action = PageAction {
            action_id: ActionId("knowledge-sidebar-filter-clear".into()),
            page: filter_clear_page,
            expected_revision: filter_clear_revision,
            candidate_id: CandidateId("knowledge-sidebar-filter-clear/press".into()),
            args: serde_json::json!({}),
        };
        let filter_clear_action_id = filter_clear_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(filter_clear_action, window, cx);
        });
        let filter_clear_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&filter_clear_action_id)
            })
            .expect("filter clear receipt");
        assert_eq!(filter_clear_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert!(app.knowledge_ui.sidebar_filter.is_empty());
            assert!(
                app.knowledge_ui
                    .sidebar_filter_input
                    .read(cx)
                    .value()
                    .is_empty()
            );
        });

        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (new_doc_page, new_doc_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            (page, publication.revision)
        });
        let new_doc_action = PageAction {
            action_id: ActionId("knowledge-sidebar-new-note".into()),
            page: new_doc_page,
            expected_revision: new_doc_revision,
            candidate_id: CandidateId("knowledge-sidebar-new-note/press".into()),
            args: serde_json::json!({}),
        };
        let new_doc_action_id = new_doc_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(new_doc_action, window, cx);
        });
        let new_doc_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&new_doc_action_id)
            })
            .expect("new document receipt");
        assert_eq!(new_doc_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (modal_page, modal_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId(
                        "knowledge-new-document-title-input/set_text".into()
                    ))
                    .is_some(),
                "new document title input must be exposed"
            );
            assert!(
                publication
                    .candidate(&CandidateId("knowledge-new-document-close/press".into()))
                    .is_some(),
                "new document close button must be exposed"
            );
            assert!(
                publication
                    .candidate(&CandidateId("knowledge-new-document-cancel/press".into()))
                    .is_some(),
                "new document cancel button must be exposed"
            );
            (page, publication.revision)
        });
        let modal_action = PageAction {
            action_id: ActionId("knowledge-new-document-title-text".into()),
            page: modal_page,
            expected_revision: modal_revision,
            candidate_id: CandidateId(
                "knowledge-new-document-title-input/set_text".into(),
            ),
            args: serde_json::json!({ "text": "Release Notes" }),
        };
        let modal_action_id = modal_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(modal_action, window, cx);
        });
        let modal_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&modal_action_id)
            })
            .expect("modal receipt");
        assert_eq!(modal_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            let app = view.read(cx);
            let draft = app
                .knowledge_ui
                .new_document_modal
                .as_ref()
                .expect("new document modal");
            assert_eq!(draft.title_input.read(cx).value().as_ref(), "Release Notes");
        });
        let (cancel_page, cancel_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let revision = broker.latest(&page).expect("publication").revision;
            (page, revision)
        });
        let cancel_action = PageAction {
            action_id: ActionId("knowledge-new-document-cancel".into()),
            page: cancel_page,
            expected_revision: cancel_revision,
            candidate_id: CandidateId("knowledge-new-document-cancel/press".into()),
            args: serde_json::json!({}),
        };
        let cancel_action_id = cancel_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(cancel_action, window, cx);
        });
        let cancel_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&cancel_action_id)
            })
            .expect("cancel receipt");
        assert_eq!(cancel_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            assert!(
                view.read(cx).knowledge_ui.new_document_modal.is_none(),
                "cancel action must close new document modal"
            );
        });

        let (new_folder_page, new_folder_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let revision = broker.latest(&page).expect("publication").revision;
            (page, revision)
        });
        let new_folder_action = PageAction {
            action_id: ActionId("knowledge-sidebar-new-folder".into()),
            page: new_folder_page,
            expected_revision: new_folder_revision,
            candidate_id: CandidateId("knowledge-sidebar-new-folder/press".into()),
            args: serde_json::json!({}),
        };
        let new_folder_action_id = new_folder_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(new_folder_action, window, cx);
        });
        let new_folder_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&new_folder_action_id)
            })
            .expect("new folder receipt");
        assert_eq!(new_folder_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (folder_page, folder_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId("knowledge-folder-name-input/set_text".into()))
                    .is_some(),
                "folder name input must be exposed"
            );
            (page, publication.revision)
        });
        let folder_action = PageAction {
            action_id: ActionId("knowledge-folder-name-text".into()),
            page: folder_page,
            expected_revision: folder_revision,
            candidate_id: CandidateId("knowledge-folder-name-input/set_text".into()),
            args: serde_json::json!({ "text": "Reports" }),
        };
        let folder_action_id = folder_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(folder_action, window, cx);
        });
        let folder_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&folder_action_id)
            })
            .expect("folder receipt");
        assert_eq!(folder_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert_eq!(app.knowledge_ui.folder_name, "Reports");
            assert_eq!(
                app.knowledge_ui
                    .folder_name_input
                    .read(cx)
                    .value()
                    .as_ref(),
                "Reports"
            );
        });

        view.update_in(cx, |app, window, cx| {
            app.submit_knowledge_folder(window, cx);
        });
        cx.run_until_parked();
        let folder_id = cx.update(|_, cx| {
            view.read(cx)
                .controller
                .state()
                .knowledge
                .folders
                .iter()
                .find(|folder| folder.name == "Reports")
                .map(|folder| folder.id.clone())
                .expect("created folder")
        });
        view.update_in(cx, |app, window, cx| {
            app.begin_knowledge_folder_rename(folder_id, window, cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        let (rename_page, rename_revision) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            assert!(
                publication
                    .candidate(&CandidateId(
                        "knowledge-folder-rename-input/set_text".into()
                    ))
                    .is_some(),
                "folder rename input must be exposed"
            );
            (page, publication.revision)
        });
        let rename_action = PageAction {
            action_id: ActionId("knowledge-folder-rename-text".into()),
            page: rename_page,
            expected_revision: rename_revision,
            candidate_id: CandidateId("knowledge-folder-rename-input/set_text".into()),
            args: serde_json::json!({ "text": "Reports 2026" }),
        };
        let rename_action_id = rename_action.action_id.clone();
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(rename_action, window, cx);
        });
        let rename_receipt = cx
            .update(|_, cx| {
                view.read(cx)
                    .controller
                    .ui_page_broker()
                    .take_receipt(&rename_action_id)
            })
            .expect("rename receipt");
        assert_eq!(rename_receipt.outcome, ReceiptOutcome::Ok);
        cx.update(|_, cx| {
            let app = view.read(cx);
            assert_eq!(
                app.knowledge_ui
                    .rename_folder_input
                    .read(cx)
                    .value()
                    .as_ref(),
                "Reports 2026"
            );
        });
    }

    /// 动态列表项在根布局阶段才构建：Notebook SQL 卡片共享按钮必须进入同一捕获帧，
    /// 并由组件 confirm 标记进入审批，而不是靠页面 Capability 私有审批。
    #[gpui::test]
    fn notebook_dynamic_list_captures_shared_confirm_button(cx: &mut TestAppContext) {
        use fluxdb_app::{ActionId, AppCommand, CandidateId, PageAction};
        use fluxdb_core::Settings;

        let _guard = locale_guard();
        let temp = tempfile::tempdir().expect("isolated profile");
        let storage = FileStorage::new(temp.path().join("profile"));
        storage
            .save_settings(&Settings {
                locale: "en".into(),
                show_sidebar: true,
                ..Default::default()
            })
            .expect("settings");
        init_i18n(
            &app_assets_base_path().join("locales"),
            &storage.root_dir().join("locales"),
            "en",
        );
        let mut controller = AppController::new();
        controller.set_ai_storage(storage.clone());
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
        view.update(cx, |app, cx| {
            app.dispatch(AppCommand::OpenKnowledge, cx);
            app.dispatch(
                AppCommand::CreateKnowledgeDocument {
                    kind: fluxdb_core::KnowledgeDocumentKind::Notebook,
                    folder_id: None,
                    title: Some("Runbook".into()),
                },
                cx,
            );
            app.dispatch(
                AppCommand::SetKnowledgeContent {
                    content: "```sql\nSELECT 1;\n```".into(),
                },
                cx,
            );
        });
        view.update_in(cx, |app, window, cx| {
            app.knowledge_ui.show_list = false;
            app.sync_knowledge_inputs(window, cx);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();

        let (page, revision, approval, node) = view.update(cx, |app, cx| {
            app.pilot_publish_active_page(cx);
            let broker = app.controller.ui_page_broker();
            let page = broker.active_page().expect("active page");
            let publication = broker.latest(&page).expect("publication");
            let candidate = publication
                .candidate(&CandidateId("knowledge-cell-run-0/press".into()))
                .expect("dynamic list SQL cell button must be captured");
            assert!(candidate.requires_approval);
            let node = publication.snapshot.state["nodes"]
                .as_array()
                .expect("nodes")
                .iter()
                .find(|node| node["ref"] == "knowledge-cell-run-0")
                .cloned()
                .expect("SQL cell node");
            let approval = app
                .ai_chat
                .surface_bindings
                .get(&CandidateId("knowledge-cell-run-0/press".into()))
                .and_then(|binding| binding.approval.clone());
            (page, publication.revision, approval, node)
        });
        assert_eq!(approval.as_deref(), Some("Confirm running this SQL cell"));
        assert_eq!(node["role"], "button");
        assert_eq!(node["confirm"], true);

        let action = PageAction {
            action_id: ActionId("run-notebook-cell".into()),
            page,
            expected_revision: revision,
            candidate_id: CandidateId("knowledge-cell-run-0/press".into()),
            args: serde_json::json!({}),
        };
        view.update_in(cx, |app, window, cx| {
            app.apply_ai_page_action(action, window, cx);
        });
        cx.update(|_, cx| {
            assert!(
                view.read(cx).pending_surface_approval.is_some(),
                "component confirm mark must require human approval"
            );
            assert!(
                view.read(cx)
                    .controller
                    .state()
                    .knowledge
                    .cells
                    .first()
                    .is_none_or(|cell| !cell.running),
                "approval must block execution before confirmation"
            );
        });
    }
