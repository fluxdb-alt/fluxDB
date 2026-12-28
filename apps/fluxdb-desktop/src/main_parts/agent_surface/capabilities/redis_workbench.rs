// Redis 命令工作台能力：有界投影草稿、运行态与执行记录，动作走既有执行/清理入口。

use crate::TabKind;
use fluxdb_app::{AppCommand, AppEvent, CandidateEffect, PageId, PageKind};
use fluxdb_core::ToolRisk;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct RedisWorkbenchCapability;

const MAX_COMMAND_TEXT_CHARS: usize = 4_000;
const MAX_VISIBLE_EXECUTIONS: usize = 20;

fn connection_read_only(
    app: &crate::NavicatMain,
    connection_id: fluxdb_core::ConnectionId,
) -> bool {
    app.controller
        .state()
        .connections
        .iter()
        .find(|connection| connection.config.id == connection_id)
        .is_some_and(|connection| fluxdb_app::connection_is_read_only(&connection.config))
}

impl Capability for RedisWorkbenchCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::RedisWorkbench(workbench) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("redis-workbench:{}", surface.tab.id.0)),
            kind: PageKind::Redis,
            title: surface.tab.title.clone(),
            busy: workbench.running,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::RedisWorkbench(workbench) = &surface.tab.kind else {
            return;
        };
        let text_truncated = workbench.text.chars().count() > MAX_COMMAND_TEXT_CHARS;
        let text = truncate_chars(&workbench.text, MAX_COMMAND_TEXT_CHARS);
        let read_only = connection_read_only(surface.app, workbench.connection_id);
        let start = workbench
            .executions
            .len()
            .saturating_sub(MAX_VISIBLE_EXECUTIONS);
        let executions = workbench.executions[start..]
            .iter()
            .map(|execution| {
                serde_json::json!({
                    "id": execution.id,
                    "text": truncate_chars(&execution.text, 300),
                    "command_count": execution.commands.len(),
                    "success": execution.summary.success,
                    "failed": execution.summary.failed,
                    "skipped": execution.summary.skipped,
                    "elapsed_ms": execution.elapsed_ms,
                    "started_at_unix_secs": execution.started_at_unix_secs,
                })
            })
            .collect::<Vec<_>>();

        out.state.insert(
            "connection_id".into(),
            serde_json::json!(workbench.connection_id.0),
        );
        out.state
            .insert("database".into(), serde_json::json!(workbench.database));
        out.state.insert("text".into(), serde_json::json!(text));
        out.state
            .insert("text_truncated".into(), serde_json::json!(text_truncated));
        out.state
            .insert("running".into(), serde_json::json!(workbench.running));
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));
        out.state.insert(
            "execution_count".into(),
            serde_json::json!(workbench.executions.len()),
        );
        out.state
            .insert("executions".into(), serde_json::json!(executions));
        out.state.insert(
            "error".into(),
            serde_json::json!(workbench.error.as_ref().map(|error| serde_json::json!({
                "title": truncate_chars(&error.title, 120),
                "message": truncate_chars(&error.message, 512),
            }))),
        );

        let mut command_node =
            SemanticNode::new("redis-command", SemanticRole::Section, "Redis 命令");
        command_node.state.enabled = !scope.busy;
        command_node.value = text_truncated.then(|| "命令文本过长，未完整展示".into());
        if !scope.busy && !text_truncated {
            command_node.actions.push(ActionDescriptor {
                op: "set_redis_command_text".into(),
                title: "设置 Redis 命令草稿".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["text"],
                    "properties": {
                        "text": {
                            "type": "string",
                            "maxLength": MAX_COMMAND_TEXT_CHARS
                        }
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
            if !workbench.text.trim().is_empty() && !read_only {
                command_node.actions.push(ActionDescriptor {
                    op: "run_redis_command".into(),
                    title: "执行当前 Redis 命令".into(),
                    args: serde_json::json!({}),
                    args_schema: serde_json::Value::Null,
                    effect: CandidateEffect::ExternalSideEffect,
                    risk: ToolRisk::Write,
                    object: None,
                    confirm: None,
                });
            }
        }
        out.nodes.push(command_node);

        let mut results_node =
            SemanticNode::new("redis-results", SemanticRole::Table, "Redis 执行记录");
        results_node.state.enabled = !scope.busy;
        out.nodes.push(results_node);
        if scope.busy {
            return;
        }
        for execution in &workbench.executions[start..] {
            let mut node = SemanticNode::new(
                format!("redis-record:{}", execution.id),
                SemanticRole::ListItem,
                truncate_chars(&execution.text, 120),
            );
            node.section = Some("Redis 执行记录".into());
            node.value = Some(format!(
                "成功 {} / 失败 {} / 跳过 {}",
                execution.summary.success, execution.summary.failed, execution.summary.skipped
            ));
            out.nodes.push(node);
        }
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Redis && matches!(op, "set_redis_command_text" | "run_redis_command")
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some((text, running, connection_id)) = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::RedisWorkbench(workbench) => Some((
                    workbench.text.clone(),
                    workbench.running,
                    workbench.connection_id,
                )),
                _ => None,
            })
        else {
            return CapabilityResult::rejected("Redis 命令工作台不在当前页");
        };
        let read_only = connection_read_only(ctx.app, connection_id);
        match action.op.as_str() {
            "set_redis_command_text" => {
                if running {
                    return CapabilityResult::rejected("命令执行中，无法修改草稿");
                }
                if text.chars().count() > MAX_COMMAND_TEXT_CHARS {
                    return CapabilityResult::rejected("当前命令文本过长，无法安全替换");
                }
                let Some(next_text) = action.args["text"].as_str() else {
                    return CapabilityResult::rejected("命令文本无效");
                };
                if next_text.chars().count() > MAX_COMMAND_TEXT_CHARS {
                    return CapabilityResult::rejected("命令文本过长");
                }
                let event = ctx.dispatch(AppCommand::UpdateRedisWorkbenchText {
                    tab_id,
                    text: next_text.to_string(),
                });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法更新 Redis 命令文本");
                }
                let ActionContext { app, cx, .. } = ctx;
                if let Some(editor) = app.redis_workbench_inputs.get(&tab_id).cloned() {
                    editor.update(&mut **cx, |editor, cx| {
                        editor.sync_text_silent(next_text, cx);
                    });
                }
                CapabilityResult::ok("已更新 Redis 命令文本")
            }
            "run_redis_command" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许执行 Redis 命令");
                }
                if running {
                    return CapabilityResult::rejected("Redis 命令已在执行中");
                }
                if text.trim().is_empty() {
                    return CapabilityResult::rejected("命令文本为空");
                }
                let ActionContext { app, cx, .. } = ctx;
                if app.request_redis_dangerous_confirmation(tab_id, &text, cx) {
                    return CapabilityResult::ok("已打开危险命令确认框");
                }
                app.run_redis_workbench(tab_id, None, cx);
                CapabilityResult::ok("已提交 Redis 命令")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
