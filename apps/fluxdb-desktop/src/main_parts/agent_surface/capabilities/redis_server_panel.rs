// Redis 服务器面板能力：有界投影实例概览、客户端与慢日志，终止客户端/清空慢日志走既有入口。

use crate::TabKind;
use fluxdb_app::{AppCommand, CandidateEffect, PageId, PageKind, RedisServerTab};
use fluxdb_core::ToolRisk;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct RedisServerPanelCapability;

const MAX_VISIBLE_CLIENTS: usize = 100;
const MAX_VISIBLE_SLOWLOG: usize = 50;
const MAX_VISIBLE_METRICS: usize = 50;

fn tab_code(tab: RedisServerTab) -> &'static str {
    match tab {
        RedisServerTab::Overview => "overview",
        RedisServerTab::Clients => "clients",
        RedisServerTab::SlowLog => "slowlog",
    }
}

impl Capability for RedisServerPanelCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::RedisServerPanel(panel) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("redis-server-panel:{}", surface.tab.id.0)),
            kind: PageKind::Redis,
            title: surface.tab.title.clone(),
            busy: panel.loading || surface.app.redis_server_panel_action_busy(surface.tab.id),
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::RedisServerPanel(panel) = &surface.tab.kind else {
            return;
        };
        let tab_id = surface.tab.id;
        let read_only = surface.app.redis_server_panel_is_read_only(tab_id);
        let activity = panel.activity.as_ref();
        let clients = activity
            .map(|activity| {
                activity
                    .clients
                    .iter()
                    .take(MAX_VISIBLE_CLIENTS)
                    .map(|client| {
                        serde_json::json!({
                            "id": client.id,
                            "addr": client.addr,
                            "local_addr": client.local_addr,
                            "name": truncate_chars(&client.name, 120),
                            "user": client.user,
                            "database": client.database,
                            "command": truncate_chars(&client.command, 120),
                            "age_secs": client.age_secs,
                            "idle_secs": client.idle_secs,
                            "flags": client.flags,
                            "is_self": client.is_self,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let slowlog = activity
            .map(|activity| {
                activity
                    .slowlog
                    .iter()
                    .take(MAX_VISIBLE_SLOWLOG)
                    .map(|entry| {
                        serde_json::json!({
                            "id": entry.id,
                            "timestamp_unix_secs": entry.timestamp_unix_secs,
                            "duration_micros": entry.duration_micros,
                            "command": truncate_chars(&entry.command, 300),
                            "client_addr": entry.client_addr,
                            "client_name": entry.client_name,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let metrics = activity
            .map(|activity| {
                activity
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
            .insert("auto_refresh".into(), serde_json::json!(panel.auto_refresh));
        out.state.insert(
            "last_loaded_unix_secs".into(),
            serde_json::json!(panel.last_loaded_unix_secs),
        );
        out.state.insert(
            "version".into(),
            serde_json::json!(activity.map(|activity| truncate_chars(&activity.version, 80))),
        );
        out.state.insert(
            "mode".into(),
            serde_json::json!(activity.map(|activity| truncate_chars(&activity.mode, 80))),
        );
        out.state.insert(
            "role".into(),
            serde_json::json!(activity.map(|activity| truncate_chars(&activity.role, 80))),
        );
        out.state.insert(
            "uptime_secs".into(),
            serde_json::json!(activity.and_then(|activity| activity.uptime_secs)),
        );
        out.state.insert(
            "connected_clients".into(),
            serde_json::json!(activity.map(|activity| activity.connected_clients)),
        );
        out.state.insert(
            "used_memory_bytes".into(),
            serde_json::json!(activity.map(|activity| activity.used_memory_bytes)),
        );
        out.state.insert(
            "current_client_id".into(),
            serde_json::json!(activity.map(|activity| activity.current_client_id.clone())),
        );
        out.state
            .insert("metrics".into(), serde_json::json!(metrics));
        out.state.insert(
            "client_count".into(),
            serde_json::json!(activity.map(|activity| activity.clients.len())),
        );
        out.state
            .insert("clients".into(), serde_json::json!(clients));
        out.state.insert(
            "clients_error".into(),
            serde_json::json!(activity.and_then(|activity| activity.clients_error.clone())),
        );
        out.state.insert(
            "slowlog_count".into(),
            serde_json::json!(activity.map(|activity| activity.slowlog.len())),
        );
        out.state.insert(
            "slowlog_len".into(),
            serde_json::json!(activity.map(|activity| activity.slowlog_len)),
        );
        out.state.insert(
            "slowlog_threshold_micros".into(),
            serde_json::json!(
                activity.and_then(|activity| activity.slowlog_log_slower_than_micros)
            ),
        );
        out.state.insert(
            "slowlog_max_len".into(),
            serde_json::json!(activity.and_then(|activity| activity.slowlog_max_len)),
        );
        out.state
            .insert("slowlog".into(), serde_json::json!(slowlog));
        out.state.insert(
            "slowlog_error".into(),
            serde_json::json!(activity.and_then(|activity| activity.slowlog_error.clone())),
        );
        out.state.insert(
            "error".into(),
            serde_json::json!(panel.error.as_ref().map(|error| serde_json::json!({
                "title": truncate_chars(&error.title, 120),
                "message": truncate_chars(&error.message, 512),
            }))),
        );

        if panel.active_tab == RedisServerTab::Clients
            && let Some(activity) = activity
        {
            for client in activity.clients.iter().take(MAX_VISIBLE_CLIENTS) {
                let mut node = SemanticNode::new(
                    format!("redis-server-panel-client:{}", client.id),
                    SemanticRole::ListItem,
                    format!("客户端 {}", client.id),
                );
                node.section = Some("客户端列表".into());
                node.state.selected = client.is_self;
                node.value = Some(format!(
                    "{} · {} · {} · {}s",
                    client.addr, client.user, client.command, client.idle_secs
                ));
                if !client.is_self && !read_only && !scope.busy {
                    node.actions.push(ActionDescriptor {
                        op: "kill_redis_server_client".into(),
                        title: format!("终止客户端 {}", client.id),
                        args: serde_json::json!({ "client_id": client.id }),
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

        if panel.active_tab == RedisServerTab::SlowLog {
            let mut clear = SemanticNode::new(
                "redis-server-panel-clear-slowlog",
                SemanticRole::Button,
                "清空慢日志",
            );
            clear.state.enabled = !read_only && !scope.busy;
            if !read_only && !scope.busy {
                clear.actions.push(ActionDescriptor {
                    op: "clear_redis_slowlog".into(),
                    title: "清空 Redis 慢日志".into(),
                    args: serde_json::json!({}),
                    args_schema: serde_json::Value::Null,
                    effect: CandidateEffect::Mutating,
                    risk: ToolRisk::Write,
                    object: None,
                    confirm: None,
                });
            }
            out.nodes.push(clear);
            if let Some(activity) = activity {
                for entry in activity.slowlog.iter().take(MAX_VISIBLE_SLOWLOG) {
                    let mut node = SemanticNode::new(
                        format!("redis-server-panel-slowlog:{}", entry.id),
                        SemanticRole::ListItem,
                        format!("慢日志 {}", entry.id),
                    );
                    node.section = Some("慢日志".into());
                    node.value = Some(format!(
                        "{} μs · {}",
                        entry.duration_micros,
                        truncate_chars(&entry.command, 120)
                    ));
                    out.nodes.push(node);
                }
            }
        }
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Redis
            && matches!(op, "kill_redis_server_client" | "clear_redis_slowlog")
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some((read_only, busy)) = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::RedisServerPanel(_) => Some((
                    ctx.app.redis_server_panel_is_read_only(tab_id),
                    ctx.app.redis_server_panel_action_busy(tab_id),
                )),
                _ => None,
            })
        else {
            return CapabilityResult::rejected("Redis 服务器面板不在当前页");
        };
        match action.op.as_str() {
            "kill_redis_server_client" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许终止客户端");
                }
                if busy {
                    return CapabilityResult::rejected("Redis 服务器面板正在执行操作");
                }
                let Some(client_id) = action.args["client_id"].as_str() else {
                    return CapabilityResult::rejected("客户端标识无效");
                };
                let is_self = ctx
                    .app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::RedisServerPanel(panel) => panel.activity.as_ref(),
                        _ => None,
                    })
                    .and_then(|activity| {
                        activity
                            .clients
                            .iter()
                            .find(|client| client.id == client_id)
                    })
                    .is_none_or(|client| client.is_self);
                if is_self {
                    return CapabilityResult::rejected("目标客户端不存在或不可终止");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.start_redis_server_panel_action(
                    tab_id,
                    "kill_client",
                    AppCommand::RedisKillClient {
                        tab_id,
                        client_id: client_id.to_string(),
                    },
                    cx,
                );
                CapabilityResult::ok("已提交终止客户端操作")
            }
            "clear_redis_slowlog" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许清空慢日志");
                }
                if busy {
                    return CapabilityResult::rejected("Redis 服务器面板正在执行操作");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.start_redis_server_panel_action(
                    tab_id,
                    "clear_slowlog",
                    AppCommand::RedisClearSlowlog { tab_id },
                    cx,
                );
                CapabilityResult::ok("已提交清空慢日志操作")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
