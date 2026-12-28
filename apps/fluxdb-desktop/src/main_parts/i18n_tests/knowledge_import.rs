// 知识库大数据量渲染与后台导入界面：真实生产视图的无头渲染验证。

#[gpui::test]
fn knowledge_large_document_lists_render_only_visible_rows(cx: &mut TestAppContext) {
    use fluxdb_app::{AppCommand, TabKind};
    use fluxdb_core::{KnowledgeDocument, KnowledgeDocumentKind, KnowledgeFolder};

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    let settings = fluxdb_core::Settings {
        locale: "en".into(),
        show_sidebar: true,
        ..Default::default()
    };
    storage.save_settings(&settings).expect("settings");
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let mut folders = Vec::new();
    let mut items: Vec<(Vec<String>, KnowledgeDocument)> = (0..600)
        .map(|ix| {
            (
                Vec::new(),
                KnowledgeDocument {
                    id: format!("doc-{ix:03}"),
                    title: format!("Doc {ix:03}"),
                    kind: KnowledgeDocumentKind::Markdown,
                    content: format!("# Doc {ix}"),
                    updated_at: 1,
                    folder_id: None,
                    favorite: false,
                    connection_id: None,
                },
            )
        })
        .collect();
    storage
        .with_ai_connection(|conn| {
            fluxdb_storage::knowledge_store::save_folder(
                conn,
                &KnowledgeFolder {
                    id: "folder-1".into(),
                    name: "Folder One".into(),
                    parent_id: None,
                    sort_order: 0,
                },
            )?;
            fluxdb_storage::knowledge_store::save_import_batch(
                conn,
                None,
                &mut folders,
                &mut items,
            )
        })
        .expect("seed knowledge documents");
    let mut controller = AppController::new();
    controller.set_ai_storage(storage.clone());
    controller.dispatch(AppCommand::SaveSettings(settings));
    cx.update(|cx| {
        extend_component_i18n();
        gpui_component::init(cx);
    });
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| {
            navicat_main_new(
                window,
                cx,
                controller,
                storage,
                gpui_component::ThemeMode::Light,
            )
        });
        Root::new(view, window, cx)
    });
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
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
    cx.update(|window, cx| {
        view.update(cx, |this, cx| {
            this.dispatch(AppCommand::OpenKnowledge, cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    let has_knowledge_tab = cx.update(|_, cx| {
        view.read(cx)
            .controller
            .state()
            .tabs
            .iter()
            .any(|tab| matches!(tab.kind, TabKind::Knowledge(_)))
    });
    assert!(has_knowledge_tab, "knowledge tab opens");
    assert!(
        cx.debug_bounds("knowledge-sidebar-tree-viewport").is_some(),
        "sidebar virtual list viewport must render"
    );
    let sidebar = cx
        .debug_bounds("knowledge-sidebar")
        .expect("knowledge sidebar");
    let sidebar_right = sidebar.origin.x + sidebar.size.width;
    let doc_row = cx
        .debug_bounds("knowledge-sidebar-doc-doc-000")
        .expect("first sidebar document row must render");
    assert!(
        doc_row.size.width >= sidebar.size.width - gpui::px(16.),
        "virtual document row must span sidebar width"
    );
    let folder_row = cx
        .debug_bounds("knowledge-sidebar-folder-folder-1")
        .expect("folder row must render");
    assert!(
        folder_row.size.width >= sidebar.size.width - gpui::px(16.),
        "virtual folder row must span sidebar width"
    );
    let folder_menu = cx
        .debug_bounds("knowledge-sidebar-folder-menu-folder-1")
        .expect("folder menu action must render");
    assert!(
        folder_menu.origin.x + folder_menu.size.width <= sidebar_right + gpui::px(1.),
        "folder hover actions must stay inside sidebar"
    );
    let handle = cx
        .debug_bounds("connection-browser-resize-handle")
        .expect("knowledge sidebar resize handle");
    assert!(
        (handle.origin.x + handle.size.width - sidebar_right).abs() <= gpui::px(1.),
        "resize handle must sit on sidebar right edge"
    );
    assert!(
        cx.debug_bounds("knowledge-sidebar-doc-doc-599").is_none(),
        "off-screen sidebar rows must not be constructed"
    );
    assert!(
        cx.debug_bounds("knowledge-list-doc-doc-000").is_some(),
        "first document list row must render"
    );
    assert!(
        cx.debug_bounds("knowledge-list-doc-doc-599").is_none(),
        "off-screen document list rows must not be constructed"
    );

    // 切到 SAG 搜索页：右侧文档列表同样只渲染可见行。
    let nav = cx
        .debug_bounds("knowledge-nav-search")
        .expect("search nav entry");
    cx.simulate_click(nav.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
    assert!(
        cx.debug_bounds("knowledge-search-docs-viewport").is_some(),
        "search aside virtual list must render"
    );
    assert!(
        cx.debug_bounds("knowledge-search-aside-doc-doc-000").is_some(),
        "first search aside document row must render"
    );
    assert!(
        cx.debug_bounds("knowledge-search-aside-doc-doc-599").is_none(),
        "off-screen search aside rows must not be constructed"
    );
}

#[gpui::test]
fn knowledge_import_modal_and_task_center_progress_cancel(cx: &mut TestAppContext) {
    use crate::{KnowledgeImportRunState, TaskCenterKind, TaskCenterRowKey};
    use std::sync::atomic::Ordering;

    let _guard = locale_guard();
    let temp = tempfile::tempdir().expect("isolated profile");
    let storage = FileStorage::new(temp.path().join("profile"));
    init_i18n(
        &app_assets_base_path().join("locales"),
        &storage.root_dir().join("locales"),
        "en",
    );
    let controller = AppController::new();
    cx.update(|cx| {
        extend_component_i18n();
        gpui_component::init(cx);
    });
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| {
            navicat_main_new(
                window,
                cx,
                controller,
                storage,
                gpui_component::ThemeMode::Light,
            )
        });
        Root::new(view, window, cx)
    });
    cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(680.)));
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
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancel_probe = cancel.clone();
    cx.update(|window, cx| {
        view.update(cx, |this, cx| {
            let id = this.task_center.begin(
                TaskCenterKind::KnowledgeImport,
                crate::tr("app.knowledge.import.title").to_string(),
                "/tmp/docs".into(),
                Some(cancel),
            );
            this.task_center
                .update_progress(id, Some(0.5), Some("Importing documents".into()), None);
            this.knowledge_ui.import_run = Some(KnowledgeImportRunState {
                task_center_id: id,
                cancel: cancel_probe.clone(),
                stage: fluxdb_core::KnowledgeImportStage::Importing,
                processed: 20,
                total: 40,
                failed: 1,
                cancel_requested: false,
                outcome: None,
            });
            this.knowledge_ui.import_dialog_open = false;
            this.task_center.open = true;
            this.task_center.selected = Some(TaskCenterRowKey::history(
                TaskCenterKind::KnowledgeImport,
                id,
            ));
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    assert!(
        cx.debug_bounds("task-center-row:10:1:1").is_some(),
        "knowledge import row must render in task center"
    );
    let open = cx
        .debug_bounds("task-center-open-window")
        .expect("running knowledge import exposes reopen button");
    cx.simulate_click(open.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let app = view.read(cx);
        assert!(app.knowledge_ui.import_dialog_open);
        assert!(!app.task_center.open, "reopen closes task center");
        window.draw(cx).clear(cx);
    });
    assert!(cx.debug_bounds("knowledge-import-modal").is_some());
    assert!(cx.debug_bounds("knowledge-import-progress").is_some());
    let cancel_button = cx
        .debug_bounds("knowledge-import-cancel")
        .expect("running import exposes cancel");
    cx.simulate_click(cancel_button.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let app = view.read(cx);
        assert!(app.knowledge_ui.import_run.as_ref().is_some_and(|run| run.cancel_requested));
        assert!(
            app.task_center
                .records
                .iter()
                .any(|record| record.kind == TaskCenterKind::KnowledgeImport
                    && record.cancel_requested)
        );
        window.draw(cx).clear(cx);
    });
    assert!(
        cancel_probe.load(Ordering::Relaxed),
        "cancel button must set the background cancel flag"
    );
    assert!(
        cx.debug_bounds("knowledge-import-close").is_some(),
        "modal stays visible until task ends"
    );
    let close = cx
        .debug_bounds("knowledge-import-close")
        .expect("modal close button");
    cx.simulate_click(close.center(), Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let app = view.read(cx);
        assert!(!app.knowledge_ui.import_dialog_open);
        assert!(
            app.knowledge_ui.import_run.is_some(),
            "closing the modal keeps the running import"
        );
        window.draw(cx).clear(cx);
    });
    assert!(cx.debug_bounds("knowledge-import-modal").is_none());
}
