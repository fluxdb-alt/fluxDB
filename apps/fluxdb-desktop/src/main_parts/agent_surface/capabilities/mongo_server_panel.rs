// MongoDB 服务器面板能力：有界投影实例概览与当前操作，终止操作走既有入口。

use crate::TabKind;
use fluxdb_app::{AppCommand, CandidateEffect, MongoServerTab, PageId, PageKind};
use fluxdb_core::{MongoTopology, ToolRisk};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct MongoServerPanelCapability;

const MAX_VISIBLE_OPERATIONS: usize = 100;
const MAX_VISIBLE_METRICS: usize = 50;
const MAX_VISIBLE_SAMPLES: usize = 60;

fn tab_code(tab: MongoServerTab) -> &'static str {
    match tab {
        MongoServerTab::Overview => "overview",
        MongoServerTab::Operations => "operations",
        MongoServerTab::Performance => "performance",
    }
}

fn topology_code(topology: MongoTopology) -> &'static str {
    match topology {
        MongoTopology::Unknown => "unknown",
        MongoTopology::Standalone => "standalone",
        MongoTopology::ReplicaSet => "replica_set",
        MongoTopology::Sharded => "sharded",
    }
}

impl Capability for MongoServerPanelCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::MongoServerPanel(panel) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("mongo-server-panel:{}", surface.tab.id.0)),
            kind: PageKind::Mongo,
            title: surface.tab.title.clone(),
            busy: panel.loading || surface.app.mongo_server_panel_action_busy(surface.tab.id),
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::MongoServerPanel(panel) = &surface.tab.kind else {
            return;
        };
        let tab_id = surface.tab.id;
        let read_only = surface.app.mongo_server_panel_is_read_only(tab_id);
        let activity = panel.activity.as_ref();
        let visible_operations = panel.visible_operations();
        let operations = visible_operations
            .iter()
            .take(MAX_VISIBLE_OPERATIONS)
            .map(|operation| {
                serde_json::json!({
                    "opid": operation.opid,
                    "client": operation.client,
                    "op": operation.op,
                    "namespace": operation.namespace,
                    "description": truncate_chars(&operation.description, 200),
                    "secs_running": operation.secs_running,
                    "waiting_for_lock": operation.waiting_for_lock,
                    "plan_summary": truncate_chars(&operation.plan_summary, 300),
                    "slow": operation.is_slow(),
                })
            })
            .collect::<Vec<_>>();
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
        let samples = panel
            .samples
            .iter()
            .rev()
            .take(MAX_VISIBLE_SAMPLES)
            .map(|sample| {
                serde_json::json!({
                    "at_unix_secs": sample.at_unix_secs,
                    "ops_total": sample.ops_total,
                    "connections": sample.connections,
                    "slow_operations": sample.slow_operations,
                })
            })
            .collect::<Vec<_>>();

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
            .insert("only_slow".into(), serde_json::json!(panel.only_slow));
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
            "edition".into(),
            serde_json::json!(activity.map(|activity| truncate_chars(&activity.edition, 80))),
        );
        out.state.insert(
            "topology".into(),
            serde_json::json!(activity.map(|activity| topology_code(activity.topology))),
        );
        out.state.insert(
            "replica_set_name".into(),
            serde_json::json!(
                activity.map(|activity| truncate_chars(&activity.replica_set_name, 120))
            ),
        );
        out.state.insert(
            "member_state".into(),
            serde_json::json!(activity.map(|activity| truncate_chars(&activity.member_state, 40))),
        );
        out.state.insert(
            "uptime_secs".into(),
            serde_json::json!(activity.and_then(|activity| activity.uptime_secs)),
        );
        out.state.insert(
            "connections_current".into(),
            serde_json::json!(activity.map(|activity| activity.connections_current)),
        );
        out.state.insert(
            "connections_available".into(),
            serde_json::json!(activity.and_then(|activity| activity.connections_available)),
        );
        out.state
            .insert("metrics".into(), serde_json::json!(metrics));
        out.state.insert(
            "operation_count".into(),
            serde_json::json!(visible_operations.len()),
        );
        out.state
            .insert("operations".into(), serde_json::json!(operations));
        out.state.insert(
            "operations_error".into(),
            serde_json::json!(activity.and_then(|activity| activity.operations_error.clone())),
        );
        out.state
            .insert("samples".into(), serde_json::json!(samples));
        out.state.insert(
            "error".into(),
            serde_json::json!(panel.error.as_ref().map(|error| serde_json::json!({
                "title": truncate_chars(&error.title, 120),
                "message": truncate_chars(&error.message, 512),
            }))),
        );

        if panel.active_tab == MongoServerTab::Operations {
            for operation in visible_operations.iter().take(MAX_VISIBLE_OPERATIONS) {
                let mut node = SemanticNode::new(
                    format!("mongo-server-panel-operation:{}", operation.opid),
                    SemanticRole::ListItem,
                    format!("操作 {}", operation.opid),
                );
                node.section = Some("当前操作".into());
                node.value = Some(format!(
                    "{} · {} · {} · {}s",
                    operation.op,
                    operation.namespace,
                    operation.description,
                    operation.secs_running
                ));
                if !read_only && !scope.busy && operation.opid.parse::<i64>().is_ok() {
                    node.actions.push(ActionDescriptor {
                        op: "kill_mongo_operation".into(),
                        title: format!("终止操作 {}", operation.opid),
                        args: serde_json::json!({ "opid": operation.opid }),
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
        page_kind == PageKind::Mongo && op == "kill_mongo_operation"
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
                TabKind::MongoServerPanel(_) => Some((
                    ctx.app.mongo_server_panel_is_read_only(tab_id),
                    ctx.app.mongo_server_panel_action_busy(tab_id),
                )),
                _ => None,
            })
        else {
            return CapabilityResult::rejected("MongoDB 服务器面板不在当前页");
        };
        match action.op.as_str() {
            "kill_mongo_operation" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许终止操作");
                }
                if busy {
                    return CapabilityResult::rejected("MongoDB 服务器面板正在执行操作");
                }
                let Some(opid) = action.args["opid"].as_str() else {
                    return CapabilityResult::rejected("操作标识无效");
                };
                if opid.parse::<i64>().is_err() {
                    return CapabilityResult::rejected("目标操作不可终止");
                }
                let exists = ctx
                    .app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::MongoServerPanel(panel) => Some(
                            panel
                                .visible_operations()
                                .iter()
                                .any(|operation| operation.opid == opid),
                        ),
                        _ => None,
                    })
                    .unwrap_or(false);
                if !exists {
                    return CapabilityResult::rejected("目标操作不存在");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.start_mongo_server_panel_action(
                    tab_id,
                    "kill_operation",
                    AppCommand::MongoKillOperation {
                        tab_id,
                        opid: opid.to_string(),
                    },
                    cx,
                );
                CapabilityResult::ok("已提交终止操作")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
