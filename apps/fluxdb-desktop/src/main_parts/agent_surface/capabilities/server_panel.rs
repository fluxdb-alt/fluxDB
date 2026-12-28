// 连接级服务器面板能力：有界投影会话/锁/指标，切换视图与终止/维护动作走既有入口。

use crate::TabKind;
use fluxdb_app::{AppCommand, CandidateEffect, PageId, PageKind, ServerPanelTab};
use fluxdb_core::{DatabaseKind, ServerMaintenanceAction, ToolRisk};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct ServerPanelCapability;

const MAX_VISIBLE_SESSIONS: usize = 100;
const MAX_VISIBLE_LOCKS: usize = 50;
const MAX_VISIBLE_METRICS: usize = 50;

fn tab_code(tab: ServerPanelTab) -> &'static str {
    match tab {
        ServerPanelTab::Sessions => "sessions",
        ServerPanelTab::Locks => "locks",
        ServerPanelTab::Status => "status",
    }
}

fn maintenance_label(action: ServerMaintenanceAction) -> &'static str {
    match action {
        ServerMaintenanceAction::Vacuum => "VACUUM",
        ServerMaintenanceAction::Analyze => "ANALYZE",
        ServerMaintenanceAction::Optimize => "OPTIMIZE",
        ServerMaintenanceAction::Reindex => "REINDEX",
    }
}

fn maintenance_actions(kind: Option<DatabaseKind>) -> Vec<ServerMaintenanceAction> {
    match kind {
        Some(kind) if kind.is_postgres_family() => vec![
            ServerMaintenanceAction::Vacuum,
            ServerMaintenanceAction::Analyze,
            ServerMaintenanceAction::Reindex,
        ],
        Some(kind) if kind.is_mysql_family() => vec![
            ServerMaintenanceAction::Analyze,
            ServerMaintenanceAction::Optimize,
        ],
        Some(DatabaseKind::SqlServer) | Some(DatabaseKind::Oracle) => vec![
            ServerMaintenanceAction::Analyze,
            ServerMaintenanceAction::Reindex,
        ],
        _ => Vec::new(),
    }
}

fn maintenance_from_code(code: &str) -> Option<ServerMaintenanceAction> {
    match code {
        "vacuum" => Some(ServerMaintenanceAction::Vacuum),
        "analyze" => Some(ServerMaintenanceAction::Analyze),
        "optimize" => Some(ServerMaintenanceAction::Optimize),
        "reindex" => Some(ServerMaintenanceAction::Reindex),
        _ => None,
    }
}

fn panel_kind(
    app: &crate::NavicatMain,
    connection_id: fluxdb_core::ConnectionId,
) -> Option<DatabaseKind> {
    app.controller
        .state()
        .connections
        .iter()
        .find(|connection| connection.config.id == connection_id)
        .map(|connection| connection.config.kind)
}

impl Capability for ServerPanelCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::ServerPanel(panel) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("server-panel:{}", surface.tab.id.0)),
            kind: PageKind::Other,
            title: surface.tab.title.clone(),
            busy: panel.loading || surface.app.server_panel_action_busy(surface.tab.id),
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::ServerPanel(panel) = &surface.tab.kind else {
            return;
        };
        let tab_id = surface.tab.id;
        let read_only = surface.app.server_panel_is_read_only(tab_id);
        let kind = panel_kind(surface.app, panel.connection_id);
        let sessions = panel.visible_sessions();
        let session_rows = sessions
            .iter()
            .take(MAX_VISIBLE_SESSIONS)
            .map(|session| {
                serde_json::json!({
                    "id": session.id,
                    "user": session.user,
                    "host": session.host,
                    "database": session.database,
                    "command": session.command,
                    "elapsed_secs": session.elapsed_secs,
                    "wait_event": session.wait_event,
                    "sql": truncate_chars(&session.sql, 300),
                    "is_self": session.is_self,
                })
            })
            .collect::<Vec<_>>();
        let activity = panel.activity.as_ref();
        let locks = activity
            .map(|activity| {
                activity
                    .locks
                    .iter()
                    .take(MAX_VISIBLE_LOCKS)
                    .map(|lock| {
                        serde_json::json!({
                            "waiting_session": lock.waiting_session,
                            "blocking_session": lock.blocking_session,
                            "object": lock.object,
                            "lock_type": lock.lock_type,
                            "wait_secs": lock.wait_secs,
                            "state": lock.state,
                            "sql": truncate_chars(&lock.sql, 300),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let metrics = activity
            .map(|activity| {
                activity
                    .status
                    .metrics
                    .iter()
                    .take(MAX_VISIBLE_METRICS)
                    .map(|metric| {
                        serde_json::json!({
                            "key": metric.key,
                            "value": metric.value,
                            "warning": metric.warning,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        out.state.insert(
            "connection_id".into(),
            serde_json::json!(panel.connection_id.0),
        );
        out.state
            .insert("database".into(), serde_json::json!(panel.database));
        out.state.insert(
            "active_tab".into(),
            serde_json::json!(tab_code(panel.active_tab)),
        );
        out.state
            .insert("loading".into(), serde_json::json!(panel.loading));
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));
        out.state
            .insert("only_mine".into(), serde_json::json!(panel.only_mine));
        out.state
            .insert("auto_refresh".into(), serde_json::json!(panel.auto_refresh));
        out.state.insert(
            "selected_session".into(),
            serde_json::json!(panel.selected_session),
        );
        out.state.insert(
            "last_loaded_unix_secs".into(),
            serde_json::json!(panel.last_loaded_unix_secs),
        );
        out.state.insert(
            "version".into(),
            serde_json::json!(activity.map(|activity| truncate_chars(&activity.version, 80))),
        );
        out.state.insert(
            "current_user".into(),
            serde_json::json!(activity.map(|activity| truncate_chars(&activity.current_user, 120))),
        );
        out.state
            .insert("session_count".into(), serde_json::json!(sessions.len()));
        out.state
            .insert("sessions".into(), serde_json::json!(session_rows));
        out.state.insert("locks".into(), serde_json::json!(locks));
        out.state.insert(
            "locks_error".into(),
            serde_json::json!(activity.and_then(|a| a.locks_error.clone())),
        );
        out.state.insert(
            "status_uptime_secs".into(),
            serde_json::json!(activity.and_then(|a| a.status.uptime_secs)),
        );
        out.state
            .insert("metrics".into(), serde_json::json!(metrics));
        out.state.insert(
            "status_error".into(),
            serde_json::json!(activity.and_then(|a| a.status_error.clone())),
        );
        out.state.insert(
            "error".into(),
            serde_json::json!(panel.error.as_ref().map(|error| serde_json::json!({
                "title": truncate_chars(&error.title, 120),
                "message": truncate_chars(&error.message, 512),
            }))),
        );

        if panel.active_tab == ServerPanelTab::Sessions {
            for session in sessions.iter().take(MAX_VISIBLE_SESSIONS) {
                let selected = panel.selected_session.as_deref() == Some(session.id.as_str());
                if selected && !read_only && !scope.busy && !session.is_self {
                    let mut node = SemanticNode::new(
                        format!("server-panel-session-actions:{}", session.id),
                        SemanticRole::Section,
                        format!("会话 {} 操作", session.id),
                    );
                    if kind != Some(DatabaseKind::SqlServer) && kind != Some(DatabaseKind::Oracle) {
                        node.actions.push(ActionDescriptor {
                            op: "cancel_server_query".into(),
                            title: format!("终止会话 {} 的查询", session.id),
                            args: serde_json::json!({ "session_id": session.id }),
                            args_schema: serde_json::Value::Null,
                            effect: CandidateEffect::Mutating,
                            risk: ToolRisk::Write,
                            object: None,
                            confirm: None,
                        });
                    }
                    node.actions.push(ActionDescriptor {
                        op: "kill_server_session".into(),
                        title: format!("终止会话 {}", session.id),
                        args: serde_json::json!({ "session_id": session.id }),
                        args_schema: serde_json::Value::Null,
                        effect: CandidateEffect::Mutating,
                        risk: ToolRisk::Write,
                        object: None,
                        confirm: None,
                    });
                    out.nodes.push(node);
                }
            }
        }

        if panel.active_tab == ServerPanelTab::Locks
            && let Some(activity) = activity
        {
            for lock in activity.locks.iter().take(MAX_VISIBLE_LOCKS) {
                let mut node = SemanticNode::new(
                    format!(
                        "server-panel-lock:{}->{}",
                        lock.waiting_session, lock.blocking_session
                    ),
                    SemanticRole::ListItem,
                    format!("{} 等待 {}", lock.waiting_session, lock.blocking_session),
                );
                node.section = Some("锁等待".into());
                node.value = Some(format!(
                    "{} · {} · {}s",
                    lock.lock_type, lock.object, lock.wait_secs
                ));
                out.nodes.push(node);
            }
        }

        if panel.active_tab == ServerPanelTab::Status {
            for action in maintenance_actions(kind) {
                let mut node = SemanticNode::new(
                    format!("server-panel-maintenance-{}", action.as_str()),
                    SemanticRole::Button,
                    format!("维护：{}", maintenance_label(action)),
                );
                node.state.enabled = !read_only && !scope.busy;
                if !read_only && !scope.busy {
                    node.actions.push(ActionDescriptor {
                        op: "run_server_maintenance".into(),
                        title: format!("执行服务器维护 {}", maintenance_label(action)),
                        args: serde_json::json!({ "action": action.as_str() }),
                        args_schema: serde_json::Value::Null,
                        effect: CandidateEffect::Mutating,
                        risk: ToolRisk::Write,
                        object: None,
                        confirm: None,
                    });
                }
                out.nodes.push(node);
            }
        }
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Other
            && matches!(
                op,
                "cancel_server_query" | "kill_server_session" | "run_server_maintenance"
            )
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some((connection_id, selected, read_only, busy)) = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::ServerPanel(panel) => Some((
                    panel.connection_id,
                    panel.selected_session.clone(),
                    ctx.app.server_panel_is_read_only(tab_id),
                    ctx.app.server_panel_action_busy(tab_id),
                )),
                _ => None,
            })
        else {
            return CapabilityResult::rejected("服务器面板不在当前页");
        };
        let kind = panel_kind(ctx.app, connection_id);
        match action.op.as_str() {
            "cancel_server_query" | "kill_server_session" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许终止查询或会话");
                }
                if busy {
                    return CapabilityResult::rejected("服务器面板正在执行操作");
                }
                let Some(session_id) = action.args["session_id"].as_str() else {
                    return CapabilityResult::rejected("会话标识无效");
                };
                if selected.as_deref() != Some(session_id) {
                    return CapabilityResult::rejected("请先选中目标会话");
                }
                if !ctx.app.can_request_server_kill(tab_id, session_id) {
                    return CapabilityResult::rejected("目标会话不可终止");
                }
                if action.op == "cancel_server_query"
                    && matches!(
                        kind,
                        Some(DatabaseKind::SqlServer) | Some(DatabaseKind::Oracle)
                    )
                {
                    return CapabilityResult::rejected("当前数据库不支持单独终止查询");
                }
                let (label, command) = if action.op == "cancel_server_query" {
                    (
                        "cancel_query",
                        AppCommand::CancelServerQuery {
                            tab_id,
                            session_id: session_id.to_string(),
                        },
                    )
                } else {
                    (
                        "kill_session",
                        AppCommand::KillServerSession {
                            tab_id,
                            session_id: session_id.to_string(),
                        },
                    )
                };
                let ActionContext { app, cx, .. } = ctx;
                app.start_server_panel_action(tab_id, label, command, cx);
                CapabilityResult::ok("已提交服务器操作")
            }
            "run_server_maintenance" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许执行维护");
                }
                if busy {
                    return CapabilityResult::rejected("服务器面板正在执行操作");
                }
                let Some(action_code) = action.args["action"].as_str() else {
                    return CapabilityResult::rejected("维护动作无效");
                };
                let Some(maintenance) = maintenance_from_code(action_code) else {
                    return CapabilityResult::rejected("维护动作无效");
                };
                if !maintenance_actions(kind).contains(&maintenance) {
                    return CapabilityResult::rejected("当前数据库不支持该维护动作");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.start_server_panel_action(
                    tab_id,
                    maintenance.as_str(),
                    AppCommand::RunServerMaintenance {
                        tab_id,
                        action: maintenance,
                    },
                    cx,
                );
                CapabilityResult::ok("已提交服务器维护")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
