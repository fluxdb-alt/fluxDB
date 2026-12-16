    /// 数据库支持开关：关闭并保存后，新建连接列表隐藏该类型并默认选中下一个可用类型。
    #[gpui::test]
    fn database_support_toggle_hides_database_from_new_connection(cx: &mut TestAppContext) {
        let _guard = locale_guard();
        let (cx, view, _temp) = redis_e2e_view(cx);

        redis_e2e_click(cx, "home-settings");
        cx.update(|_, cx| {
            view.update(cx, |this, _| {
                this.settings_panel_section = SettingsPanelSection::DatabaseSupport;
            });
        });
        redis_e2e_redraw(cx);

        cx.update(|_, cx| {
            let draft = &view.read(cx).settings_editor_draft;
            assert!(draft.database_kind_enabled(fluxdb_core::DatabaseKind::MySql));
            assert!(draft.disabled_database_kinds.is_empty());
        });
        assert!(
            cx.debug_bounds("settings-database-support-switch:mysql")
                .is_some(),
            "数据库支持行应显示启用开关"
        );

        redis_e2e_click(cx, "settings-database-support-switch:mysql");
        cx.update(|_, cx| {
            let draft = &view.read(cx).settings_editor_draft;
            assert!(!draft.database_kind_enabled(fluxdb_core::DatabaseKind::MySql));
            assert_eq!(
                draft.disabled_database_kinds,
                vec![fluxdb_core::DatabaseKind::MySql]
            );
        });

        redis_e2e_click(cx, "settings-DatabaseSupport-save");
        cx.update(|_, cx| {
            let state = view.read(cx).controller.state();
            assert_eq!(
                state.settings.disabled_database_kinds,
                vec![fluxdb_core::DatabaseKind::MySql]
            );
            let saved = view
                .read(cx)
                .storage
                .load_settings()
                .expect("reload saved settings");
            assert_eq!(
                saved.disabled_database_kinds,
                vec![fluxdb_core::DatabaseKind::MySql]
            );
        });

        redis_e2e_click(cx, "sidebar-add-connection");
        assert!(
            cx.debug_bounds("new-connection-kind-mysql").is_none(),
            "已关闭的数据库不应出现在新建连接列表"
        );
        assert!(
            cx.debug_bounds("new-connection-kind-tidb").is_some(),
            "其余数据库仍应显示"
        );
        cx.update(|_, cx| {
            assert_eq!(
                view.read(cx).new_connection_kind,
                Some(fluxdb_core::DatabaseKind::TiDb),
                "默认选中第一个未关闭的数据库类型"
            );
        });
    }
