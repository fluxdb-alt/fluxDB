    /// 设置页访问级别 CRUD 必须走真实视图事件，保存后立即刷新连接运行时只读状态。
    #[gpui::test]
    fn settings_access_level_crud_updates_connection_policy(cx: &mut TestAppContext) {
        let _guard = locale_guard();
        let (cx, view, _temp) = redis_e2e_view(cx);

        // 生产连接默认只读。
        redis_e2e_click(cx, "home-new-connection");
        redis_e2e_click(cx, "new-connection-kind-redis");
        redis_e2e_click(cx, "new-connection-access-level:production");
        redis_e2e_click(cx, "new-connection-save-only");
        cx.update(|_, cx| {
            let config = &view.read(cx).controller.state().connections[0].config;
            assert!(fluxdb_app::connection_is_read_only(config));
        });
        assert!(
            cx.debug_bounds("connection-level:1").is_some(),
            "侧边栏连接行应显示绑定级别"
        );

        redis_e2e_click(cx, "home-settings");
        cx.update(|_, cx| {
            view.update(cx, |this, _| {
                this.settings_panel_section = SettingsPanelSection::ConnectionSecurity;
            });
        });
        redis_e2e_redraw(cx);

        // 新增只读级别。
        redis_e2e_click(cx, "settings-access-level-add-button");
        redis_e2e_fill(cx, "settings-access-level-name-input", "staging");
        redis_e2e_fill(cx, "settings-access-level-color-input", "#123456");
        redis_e2e_click(cx, "settings-access-level-read-only");
        redis_e2e_click(cx, "settings-access-level-confirm");
        let staging = cx.update(|_, cx| {
            view.read(cx)
                .settings_editor_draft
                .access_levels
                .iter()
                .find(|level| level.name == "staging")
                .cloned()
                .expect("new access level must be added to draft")
        });
        assert_eq!(staging.color, "#123456");
        assert_eq!(staging.write_access, fluxdb_core::AccessWriteAccess::ReadOnly);

        // 把生产级别先改为读写，再改为完全访问：两个档位都可选中，保存后连接只读状态立即解除。
        redis_e2e_click(cx, "settings-access-level-edit:production");
        redis_e2e_click(cx, "settings-access-level-read-write");
        redis_e2e_click(cx, "settings-access-level-confirm");
        cx.update(|_, cx| {
            let production = view
                .read(cx)
                .settings_editor_draft
                .access_levels
                .iter()
                .find(|level| level.id == fluxdb_core::DEFAULT_PROD_ACCESS_LEVEL_ID)
                .expect("production level");
            assert_eq!(
                production.write_access,
                fluxdb_core::AccessWriteAccess::ReadWrite
            );
        });
        redis_e2e_click(cx, "settings-access-level-edit:production");
        redis_e2e_click(cx, "settings-access-level-full");
        redis_e2e_click(cx, "settings-access-level-confirm");
        redis_e2e_click(cx, "settings-ConnectionSecurity-save");
        cx.update(|_, cx| {
            let state = view.read(cx).controller.state();
            assert!(state.settings.access_levels.iter().any(|level| {
                level.name == "staging"
                    && level.write_access == fluxdb_core::AccessWriteAccess::ReadOnly
            }));
            let production = state
                .settings
                .access_levels
                .iter()
                .find(|level| level.id == fluxdb_core::DEFAULT_PROD_ACCESS_LEVEL_ID)
                .expect("production level");
            assert_eq!(
                production.write_access,
                fluxdb_core::AccessWriteAccess::Full
            );
            assert!(
                !fluxdb_app::connection_is_read_only(&state.connections[0].config),
                "生产级别改为完全访问后连接应立即解除只读"
            );
            assert_eq!(
                state.connections[0].config.write_access(),
                fluxdb_core::AccessWriteAccess::Full
            );
        });
        assert!(
            cx.debug_bounds("connection-level:1").is_some(),
            "保存策略后侧边栏级别标识保持可见"
        );

        // 使用中的级别禁止删除；未使用的级别可从草稿移除。
        redis_e2e_click(cx, "settings-access-level-delete:production");
        cx.update(|_, cx| {
            assert!(
                view.read(cx)
                    .settings_editor_draft
                    .access_levels
                    .iter()
                    .any(|level| level.id == fluxdb_core::DEFAULT_PROD_ACCESS_LEVEL_ID),
                "使用中的访问级别不能删除"
            );
        });
        redis_e2e_click(cx, "settings-access-level-delete:level-1");
        cx.update(|_, cx| {
            assert!(
                !view
                    .read(cx)
                    .settings_editor_draft
                    .access_levels
                    .iter()
                    .any(|level| level.name == "staging"),
                "未使用的访问级别应可从草稿删除"
            );
        });
    }
