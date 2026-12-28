// 用户与权限页能力：投影账号/角色列表、当前页签与加载状态，动作只做搜索、选择、切页与刷新。
// 不读取口令、待执行 SQL 或任何凭据字段；写操作仍由页面既有确认流程处理。

use crate::{
    DatabaseKind, OracleUserAdminTab, PgRoleSaveStatus, PgUserAdminTab,
    SqlServerSecuritySaveStatus, SqlServerUserAdminTab, TabKind, UserAdminDetailTab,
    UserAdminMySqlTab, UserAdminState,
};
use fluxdb_app::{PageId, PageKind};
use fluxdb_core::SqlServerPrincipalKind;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct UserAdminCapability;

const MAX_SEARCH_CHARS: usize = 256;
const MAX_NAME_CHARS: usize = 512;
const MAX_ITEMS: usize = 200;

const MYSQL_TABS: [&str; 5] = [
    "general",
    "advanced",
    "member_of",
    "privileges",
    "sql_preview",
];
const POSTGRES_TABS: [&str; 5] = [
    "general",
    "advanced",
    "member_of",
    "privileges",
    "sql_preview",
];
const SQLSERVER_TABS: [&str; 4] = ["general", "roles", "permissions", "sql_preview"];
const ORACLE_TABS: [&str; 5] = [
    "general",
    "roles",
    "system_privileges",
    "object_privileges",
    "sql_preview",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum UserAdminEngine {
    MySql,
    Postgres,
    SqlServer,
    Oracle,
}

impl UserAdminEngine {
    fn code(self) -> &'static str {
        match self {
            Self::MySql => "mysql",
            Self::Postgres => "postgres",
            Self::SqlServer => "sqlserver",
            Self::Oracle => "oracle",
        }
    }

    fn tabs(self) -> &'static [&'static str] {
        match self {
            Self::MySql => &MYSQL_TABS,
            Self::Postgres => &POSTGRES_TABS,
            Self::SqlServer => &SQLSERVER_TABS,
            Self::Oracle => &ORACLE_TABS,
        }
    }
}

fn engine_of(kind: DatabaseKind) -> Option<UserAdminEngine> {
    match kind {
        DatabaseKind::MySql | DatabaseKind::MariaDb | DatabaseKind::TiDb => {
            Some(UserAdminEngine::MySql)
        }
        DatabaseKind::Postgres | DatabaseKind::Kingbase => Some(UserAdminEngine::Postgres),
        DatabaseKind::SqlServer => Some(UserAdminEngine::SqlServer),
        DatabaseKind::Oracle | DatabaseKind::Dameng => Some(UserAdminEngine::Oracle),
        _ => None,
    }
}

fn engine_for_admin(app: &crate::NavicatMain, admin: &UserAdminState) -> Option<UserAdminEngine> {
    let state = app.controller.state();
    let kind = state
        .connections
        .iter()
        .find(|connection| connection.config.id == admin.connection_id)
        .map(|connection| connection.config.kind)?;
    engine_of(kind)
}

fn active_tab_code(tab: UserAdminDetailTab) -> &'static str {
    match tab {
        UserAdminDetailTab::MySql(UserAdminMySqlTab::General) => "general",
        UserAdminDetailTab::MySql(UserAdminMySqlTab::Advanced) => "advanced",
        UserAdminDetailTab::MySql(UserAdminMySqlTab::MemberOf) => "member_of",
        UserAdminDetailTab::MySql(UserAdminMySqlTab::Members) => "members",
        UserAdminDetailTab::MySql(UserAdminMySqlTab::Privileges) => "privileges",
        UserAdminDetailTab::MySql(UserAdminMySqlTab::SqlPreview) => "sql_preview",
        UserAdminDetailTab::Postgres(PgUserAdminTab::General) => "general",
        UserAdminDetailTab::Postgres(PgUserAdminTab::Advanced) => "advanced",
        UserAdminDetailTab::Postgres(PgUserAdminTab::MemberOf) => "member_of",
        UserAdminDetailTab::Postgres(PgUserAdminTab::Privileges) => "privileges",
        UserAdminDetailTab::Postgres(PgUserAdminTab::SqlPreview) => "sql_preview",
        UserAdminDetailTab::SqlServer(SqlServerUserAdminTab::General) => "general",
        UserAdminDetailTab::SqlServer(SqlServerUserAdminTab::Roles) => "roles",
        UserAdminDetailTab::SqlServer(SqlServerUserAdminTab::Permissions) => "permissions",
        UserAdminDetailTab::SqlServer(SqlServerUserAdminTab::SqlPreview) => "sql_preview",
        UserAdminDetailTab::Oracle(OracleUserAdminTab::General) => "general",
        UserAdminDetailTab::Oracle(OracleUserAdminTab::Roles) => "roles",
        UserAdminDetailTab::Oracle(OracleUserAdminTab::SystemPrivileges) => "system_privileges",
        UserAdminDetailTab::Oracle(OracleUserAdminTab::ObjectPrivileges) => "object_privileges",
        UserAdminDetailTab::Oracle(OracleUserAdminTab::SqlPreview) => "sql_preview",
    }
}

fn activity(engine: UserAdminEngine, admin: &UserAdminState) -> (bool, bool) {
    match engine {
        UserAdminEngine::MySql => (
            admin.loading_users || admin.loading_grants || admin.loading_member_grants,
            admin.applying,
        ),
        UserAdminEngine::Postgres => (
            admin.loading_users
                || admin.loading_grants
                || admin.loading_member_grants
                || admin.pg_preview_loading
                || admin.pg_loading_targets,
            admin.pg_save_status == PgRoleSaveStatus::Saving,
        ),
        UserAdminEngine::SqlServer => admin.sqlserver.as_ref().map_or((false, false), |state| {
            (
                state.loading || state.loading_permissions || state.preview_loading,
                state.applying || state.save_status == SqlServerSecuritySaveStatus::Saving,
            )
        }),
        UserAdminEngine::Oracle => admin
            .oracle
            .as_ref()
            .map_or((false, false), |state| (state.loading, state.applying)),
    }
}

fn mysql_user_label(user: &fluxdb_core::DatabaseUserIdentity) -> String {
    if user.user.is_empty() {
        "匿名".to_string()
    } else {
        format!("{}@{}", user.user, user.host)
    }
}

fn selected_label(engine: UserAdminEngine, admin: &UserAdminState) -> Option<String> {
    match engine {
        UserAdminEngine::MySql => admin.selected_user.as_ref().map(mysql_user_label),
        UserAdminEngine::Postgres => admin.pg_selected_role.clone(),
        UserAdminEngine::SqlServer => admin
            .sqlserver
            .as_ref()
            .and_then(|state| state.selected.as_ref())
            .map(|principal| {
                format!(
                    "{}:{}",
                    sqlserver_principal_kind_code(principal.kind),
                    principal.name
                )
            }),
        UserAdminEngine::Oracle => admin
            .oracle
            .as_ref()
            .and_then(|state| state.selected.clone()),
    }
}

fn sqlserver_principal_kind_code(kind: SqlServerPrincipalKind) -> &'static str {
    match kind {
        SqlServerPrincipalKind::Login => "login",
        SqlServerPrincipalKind::User => "user",
        SqlServerPrincipalKind::Role => "role",
    }
}

fn visible_items(
    engine: UserAdminEngine,
    admin: &UserAdminState,
) -> (Vec<serde_json::Value>, usize) {
    let mut items = Vec::new();
    let mut total = 0usize;
    match engine {
        UserAdminEngine::MySql => {
            total = admin.users.len();
            for user in admin.users.iter().take(MAX_ITEMS) {
                items.push(serde_json::json!({
                    "name": truncate_chars(&user.user, MAX_NAME_CHARS),
                    "host": truncate_chars(&user.host, MAX_NAME_CHARS),
                    "label": truncate_chars(&mysql_user_label(user), MAX_NAME_CHARS),
                }));
            }
        }
        UserAdminEngine::Postgres => {
            total = admin.pg_roles.len();
            for role in admin.pg_roles.iter().take(MAX_ITEMS) {
                items.push(serde_json::json!({
                    "name": truncate_chars(&role.name, MAX_NAME_CHARS),
                    "label": truncate_chars(&role.name, MAX_NAME_CHARS),
                }));
            }
        }
        UserAdminEngine::SqlServer => {
            if let Some(snapshot) = admin
                .sqlserver
                .as_ref()
                .and_then(|state| state.snapshot.as_ref())
            {
                total =
                    snapshot.logins.len() + snapshot.users.len() + snapshot.database_roles.len();
                for login in snapshot.logins.iter().take(MAX_ITEMS) {
                    items.push(serde_json::json!({
                        "name": truncate_chars(&login.name, MAX_NAME_CHARS),
                        "kind": "login",
                        "label": truncate_chars(&format!("login:{}", login.name), MAX_NAME_CHARS),
                    }));
                }
                for user in snapshot
                    .users
                    .iter()
                    .take(MAX_ITEMS.saturating_sub(items.len()))
                {
                    items.push(serde_json::json!({
                        "name": truncate_chars(&user.name, MAX_NAME_CHARS),
                        "kind": "user",
                        "label": truncate_chars(&format!("user:{}", user.name), MAX_NAME_CHARS),
                    }));
                }
                for role in snapshot
                    .database_roles
                    .iter()
                    .take(MAX_ITEMS.saturating_sub(items.len()))
                {
                    items.push(serde_json::json!({
                        "name": truncate_chars(&role.name, MAX_NAME_CHARS),
                        "kind": "role",
                        "label": truncate_chars(&format!("role:{}", role.name), MAX_NAME_CHARS),
                    }));
                }
            }
        }
        UserAdminEngine::Oracle => {
            if let Some(snapshot) = admin
                .oracle
                .as_ref()
                .and_then(|state| state.snapshot.as_ref())
            {
                total = snapshot.users.len();
                for user in snapshot.users.iter().take(MAX_ITEMS) {
                    items.push(serde_json::json!({
                        "name": truncate_chars(&user.name, MAX_NAME_CHARS),
                        "label": truncate_chars(&user.name, MAX_NAME_CHARS),
                    }));
                }
            }
        }
    }
    (items, total)
}

impl Capability for UserAdminCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::UserAdmin(admin) = &surface.tab.kind else {
            return None;
        };
        let busy = engine_for_admin(surface.app, admin).is_some_and(|engine| {
            let (loading, applying) = activity(engine, admin);
            loading || applying
        });
        Some(SurfaceScope {
            page: PageId::new(format!("user-admin:{}", surface.tab.id.0)),
            kind: PageKind::Other,
            title: surface.tab.title.clone(),
            busy,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        _scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::UserAdmin(admin) = &surface.tab.kind else {
            return;
        };
        let engine = engine_for_admin(surface.app, admin);
        let (loading, applying) = engine.map_or((false, false), |engine| activity(engine, admin));
        let (items, items_total) =
            engine.map_or((Vec::new(), 0), |engine| visible_items(engine, admin));
        let available_tabs = engine.map_or(Vec::new(), |engine| engine.tabs().to_vec());
        let supported = engine.is_some();

        out.state.insert(
            "engine".into(),
            serde_json::json!(engine.map_or("unsupported", UserAdminEngine::code)),
        );
        out.state.insert(
            "active_tab".into(),
            serde_json::json!(active_tab_code(admin.active_detail_tab)),
        );
        out.state.insert(
            "search".into(),
            serde_json::json!(truncate_chars(&admin.search, MAX_SEARCH_CHARS)),
        );
        out.state.insert(
            "selected".into(),
            serde_json::json!(engine.and_then(|engine| selected_label(engine, admin))),
        );
        out.state
            .insert("loading".into(), serde_json::json!(loading));
        out.state
            .insert("applying".into(), serde_json::json!(applying));
        out.state.insert("items".into(), serde_json::json!(items));
        out.state
            .insert("items_total".into(), serde_json::json!(items_total));
        out.state
            .insert("available_tabs".into(), serde_json::json!(available_tabs));
        out.state.insert(
            "note".into(),
            serde_json::json!("仅含账号名与页签状态，不包含口令或待执行 SQL"),
        );

        let mut node = SemanticNode::new("user-admin-surface", SemanticRole::Section, "用户与权限");
        node.state.enabled = supported && !applying;
        out.nodes.push(node);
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
