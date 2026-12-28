// 设置页能力：投影当前分区与非敏感分区值，动作只切换设置分区；修改走配置提案审批。

use crate::{SettingsPanelSection, TabKind};
use fluxdb_app::{PageId, PageKind, SettingsSection};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct SettingsCapability;

pub(crate) fn section_key(section: SettingsPanelSection) -> &'static str {
    match section {
        SettingsPanelSection::Editor => "editor",
        SettingsPanelSection::Shortcuts => "shortcuts",
        SettingsPanelSection::Appearance => "appearance",
        SettingsPanelSection::Personalization => "personalization",
        SettingsPanelSection::System => "system",
        SettingsPanelSection::Modules => "modules",
        SettingsPanelSection::HttpEnvironments => "http_env",
        SettingsPanelSection::Data => "data",
        SettingsPanelSection::ConnectionSecurity => "connection_security",
        SettingsPanelSection::DatabaseSupport => "database_support",
        SettingsPanelSection::AiModels => "ai_models",
        SettingsPanelSection::AiToolsMcp => "ai_tools_mcp",
        SettingsPanelSection::AiAgents => "ai_agents",
        SettingsPanelSection::AiSessions => "ai_sessions",
        SettingsPanelSection::About => "about",
    }
}

fn ai_settings_section(section: SettingsPanelSection) -> Option<SettingsSection> {
    match section {
        SettingsPanelSection::Editor => Some(SettingsSection::Editor),
        SettingsPanelSection::Appearance => Some(SettingsSection::Appearance),
        SettingsPanelSection::Data => Some(SettingsSection::Data),
        SettingsPanelSection::System => Some(SettingsSection::System),
        _ => None,
    }
}

fn available_sections(app: &crate::NavicatMain) -> Vec<&'static str> {
    let settings = &app.controller.state().settings;
    let mut sections = vec!["modules", "appearance", "shortcuts", "personalization"];
    if settings.database_enabled {
        sections.extend(["editor", "data", "connection_security"]);
    }
    sections.extend(["ai_models", "ai_tools_mcp", "ai_agents", "ai_sessions"]);
    sections.extend(["system", "about"]);
    sections
}

impl Capability for SettingsCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        if !matches!(surface.tab.kind, TabKind::Settings(_)) {
            return None;
        }
        Some(SurfaceScope {
            page: PageId::new(format!("settings:{}", surface.tab.id.0)),
            kind: PageKind::Settings,
            title: surface.tab.title.clone(),
            busy: false,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        _scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        if !matches!(surface.tab.kind, TabKind::Settings(_)) {
            return;
        }
        let app = surface.app;
        let settings = &app.controller.state().settings;
        let active = app.settings_panel_section;
        let public_values = ai_settings_section(active)
            .map(|section| fluxdb_app::settings_section_public_json(settings, section));
        let available = available_sections(app);

        out.state.insert(
            "active_section".into(),
            serde_json::json!(section_key(active)),
        );
        out.state.insert(
            "draft_dirty".into(),
            serde_json::json!(app.settings_editor_draft != *settings),
        );
        out.state.insert(
            "revision".into(),
            serde_json::json!(fluxdb_app::settings_fingerprint(settings)),
        );
        out.state
            .insert("available_sections".into(), serde_json::json!(available));
        out.state.insert(
            "editable_sections".into(),
            serde_json::json!(["editor", "appearance", "data", "system"]),
        );
        out.state
            .insert("values".into(), serde_json::json!(public_values));
        out.state.insert(
            "note".into(),
            serde_json::json!("仅含当前分区的非敏感设置值；设置修改需经配置提案确认"),
        );
    }

    fn handles(&self, _op: &str, _page_kind: PageKind) -> bool {
        false
    }

    fn invoke(
        &self,
        _action: &CapabilityAction,
        _ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        CapabilityResult::rejected("该动作当前页不支持")
    }
}
