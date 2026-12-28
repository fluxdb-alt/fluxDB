// SQL 查询编辑器能力：有界投影当前屏文本与执行状态，动作走既有工具栏执行/停止入口。

use crate::{QueryPaneKey, TabKind};
use fluxdb_app::{AppCommand, AppEvent, CandidateEffect, PageId, PageKind};
use fluxdb_core::ToolRisk;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct SqlEditorCapability;

/// 快照文本上限；超过后不提供替换动作，避免模型凭截断文本覆盖未见内容。
const MAX_QUERY_TEXT_CHARS: usize = 6_000;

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

impl Capability for SqlEditorCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::QueryEditor(editor) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("sql:{}", surface.tab.id.0)),
            kind: PageKind::SqlEditor,
            title: surface.tab.title.clone(),
            busy: editor.panes.iter().any(|pane| pane.running),
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::QueryEditor(editor) = &surface.tab.kind else {
            return;
        };
        let pane = editor.active();
        let read_only = connection_read_only(surface.app, editor.connection_id);
        let text_truncated = pane.text.chars().count() > MAX_QUERY_TEXT_CHARS;
        let text = truncate_chars(&pane.text, MAX_QUERY_TEXT_CHARS);
        let summaries = pane
            .summaries
            .iter()
            .take(16)
            .map(|summary| {
                serde_json::json!({
                    "success": summary.success,
                    "message": truncate_chars(&summary.message, 200),
                    "returned_rows": summary.returned_rows,
                    "affected_rows": summary.affected_rows,
                    "elapsed_ms": summary.elapsed_ms,
                })
            })
            .collect::<Vec<_>>();
        out.state.insert(
            "connection_id".into(),
            serde_json::json!(editor.connection_id.0),
        );
        out.state
            .insert("database".into(), serde_json::json!(editor.database));
        out.state
            .insert("schema".into(), serde_json::json!(editor.schema));
        out.state
            .insert("pane_count".into(), serde_json::json!(editor.pane_count()));
        out.state
            .insert("active_pane".into(), serde_json::json!(pane.id.0));
        out.state
            .insert("running".into(), serde_json::json!(pane.running));
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));
        out.state.insert(
            "any_running".into(),
            serde_json::json!(editor.panes.iter().any(|pane| pane.running)),
        );
        out.state.insert("text".into(), serde_json::json!(text));
        out.state
            .insert("text_truncated".into(), serde_json::json!(text_truncated));
        out.state
            .insert("result_count".into(), serde_json::json!(pane.results.len()));
        out.state
            .insert("summaries".into(), serde_json::json!(summaries));
        out.state.insert(
            "error".into(),
            serde_json::json!(pane.error.as_ref().map(|error| serde_json::json!({
                "title": truncate_chars(&error.title, 120),
                "message": truncate_chars(&error.message, 512),
            }))),
        );

        let mut editor_node = SemanticNode::new("sql-editor", SemanticRole::Section, "SQL 编辑器");
        editor_node.state.enabled = !scope.busy;
        editor_node.value = text_truncated.then(|| "查询文本过长，未完整展示".into());
        if !scope.busy && !text_truncated {
            editor_node.actions.push(ActionDescriptor {
                op: "set_query_text".into(),
                title: "设置当前查询屏的 SQL 文本".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["text"],
                    "properties": {
                        "text": {
                            "type": "string",
                            "maxLength": MAX_QUERY_TEXT_CHARS
                        }
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(editor_node);

        let mut actions_node = SemanticNode::new("sql-actions", SemanticRole::Section, "查询操作");
        if !pane.running && !pane.text.trim().is_empty() && !scope.busy && !read_only {
            actions_node.actions.push(ActionDescriptor {
                op: "run_query".into(),
                title: "执行当前查询".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::ExternalSideEffect,
                risk: ToolRisk::Write,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(actions_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::SqlEditor && matches!(op, "set_query_text" | "run_query")
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some((pane_id, pane_text_len, running, connection_id)) = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::QueryEditor(editor) => {
                    let pane = editor.active();
                    Some((
                        pane.id,
                        pane.text.chars().count(),
                        pane.running,
                        editor.connection_id,
                    ))
                }
                _ => None,
            })
        else {
            return CapabilityResult::rejected("查询编辑器不在当前页");
        };
        let read_only = connection_read_only(ctx.app, connection_id);
        match action.op.as_str() {
            "set_query_text" => {
                if running {
                    return CapabilityResult::rejected("查询执行中，无法修改文本");
                }
                if pane_text_len > MAX_QUERY_TEXT_CHARS {
                    return CapabilityResult::rejected("当前查询文本过长，无法安全替换");
                }
                let Some(text) = action.args["text"].as_str() else {
                    return CapabilityResult::rejected("查询文本无效");
                };
                if text.chars().count() > MAX_QUERY_TEXT_CHARS {
                    return CapabilityResult::rejected("查询文本过长");
                }
                let event = ctx.dispatch(AppCommand::UpdateQueryText {
                    tab_id,
                    pane_id,
                    text: text.to_string(),
                });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法更新查询文本");
                }
                CapabilityResult::ok("已更新查询文本")
            }
            "run_query" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许执行查询");
                }
                if running {
                    return CapabilityResult::rejected("查询已在执行中");
                }
                if pane_text_len == 0 {
                    return CapabilityResult::rejected("查询文本为空");
                }
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                app.start_query_execution(QueryPaneKey::new(tab_id, pane_id), window, cx);
                CapabilityResult::ok("已提交查询执行")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
