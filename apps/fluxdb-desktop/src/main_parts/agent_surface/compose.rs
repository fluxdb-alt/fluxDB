// 从语义节点生成 UI Pilot 发布物；只做有界、脱敏的协议转换，不执行页面业务。

use std::collections::BTreeMap;

use fluxdb_app::{
    CandidateEffect, CandidateId, MAX_CANDIDATES, PageCandidate, PagePublication, PageRevision,
    PageSnapshot, PageTarget, PageTargetId,
};

use super::frame::SurfaceScope;
use super::model::{ActionDescriptor, ElementId, SemanticNode};
use super::policy::{
    MAX_SURFACE_NODES, action_requires_approval, approval_text, sanitize_node, truncate_chars,
};

/// 发布末尾固定追加的控制候选；名额上限要预留它们的位置。
const CONTROL_CANDIDATES: [(&str, &str, &str); 5] = [
    ("reobserve", "reobserve", "重新观察当前页面"),
    ("ask_user", "ask_user", "需要用户确认"),
    ("blocked", "blocked", "无法继续"),
    ("query", "query", "按文本筛选当前页面候选"),
    ("done", "done", "目标已完成"),
];

fn query_args_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["text"],
        "properties": {
            "text": {"type": "string", "minLength": 1, "maxLength": 200},
            "limit": {"type": "integer", "minimum": 1, "maximum": 50}
        }
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActionBinding {
    pub element: ElementId,
    pub action: ActionDescriptor,
    pub requires_approval: bool,
    pub approval: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ComposedSurface {
    pub publication: PagePublication,
    /// 候选到语义目标的绑定；ActionRouter 据此做审批与重放保护。
    pub bindings: BTreeMap<CandidateId, ActionBinding>,
}

pub fn compose_with_state(
    scope: &SurfaceScope,
    nodes: &[SemanticNode],
    extra_state: serde_json::Map<String, serde_json::Value>,
    revision: PageRevision,
) -> ComposedSurface {
    let max_actions = MAX_CANDIDATES.saturating_sub(CONTROL_CANDIDATES.len());
    let mut targets = BTreeMap::new();
    let mut candidates = Vec::new();
    let mut bindings = BTreeMap::new();
    let mut state_nodes = Vec::new();
    let mut truncated = false;
    let mut used_ids: BTreeMap<String, usize> = BTreeMap::new();

    for (index, node) in nodes.iter().filter_map(sanitize_node).enumerate() {
        if index >= MAX_SURFACE_NODES {
            truncated = true;
            break;
        }
        let target_id = PageTargetId(node.id.0.clone());
        let object = node.actions.iter().find_map(|action| action.object.clone());
        targets.insert(
            target_id.clone(),
            PageTarget {
                id: target_id.clone(),
                label: node.label.clone(),
                object,
            },
        );
        state_nodes.push(node_state(&node));

        for action in &node.actions {
            if candidates.len() >= max_actions {
                truncated = true;
                break;
            }
            let base_id = format!("{}/{}", node.id.0, action.op);
            let occurrence = used_ids.entry(base_id.clone()).or_insert(0);
            *occurrence += 1;
            let action_id = if *occurrence == 1 {
                base_id
            } else {
                format!("{base_id}#{occurrence}")
            };
            let candidate_id = CandidateId(action_id);
            let requires_approval = action_requires_approval(&node, action);
            candidates.push(PageCandidate {
                id: candidate_id.clone(),
                op: action.op.clone(),
                title: action.title.clone(),
                target: Some(target_id.clone()),
                args: public_action_args(&node, action),
                args_schema: action.args_schema.clone(),
                effect: action.effect,
                risk: action.risk,
                requires_approval,
                object: action.object.clone(),
            });
            bindings.insert(
                candidate_id,
                ActionBinding {
                    element: node.id.clone(),
                    action: action.clone(),
                    requires_approval,
                    approval: approval_text(&node, action),
                },
            );
        }
        if truncated {
            break;
        }
    }

    for (id, op, title) in CONTROL_CANDIDATES {
        candidates.push(PageCandidate {
            id: CandidateId(id.into()),
            op: op.into(),
            title: title.into(),
            target: None,
            args: serde_json::json!({}),
            args_schema: if op == "query" {
                query_args_schema()
            } else {
                serde_json::Value::Null
            },
            effect: CandidateEffect::Control,
            risk: fluxdb_core::ToolRisk::Read,
            requires_approval: false,
            object: None,
        });
    }

    let page = scope.page.clone();
    let mut state = extra_state;
    state.insert(
        "surface_title".into(),
        serde_json::json!(truncate_chars(&scope.title, 200)),
    );
    state.insert("nodes".into(), serde_json::json!(state_nodes));
    state.insert("truncated".into(), serde_json::json!(truncated));
    let snapshot = PageSnapshot {
        page: page.clone(),
        kind: scope.kind,
        title: scope.title.clone(),
        revision,
        busy: scope.busy,
        state: serde_json::Value::Object(state),
    };
    let publication = PagePublication {
        page,
        kind: scope.kind,
        revision,
        snapshot,
        targets,
        candidates,
        truncated,
    };
    ComposedSurface {
        publication,
        bindings,
    }
}

/// secret 节点的动作固定参数一律不进入协议，避免把当前值带入候选上下文。
fn public_action_args(node: &SemanticNode, action: &ActionDescriptor) -> serde_json::Value {
    if node.marks.secret {
        serde_json::json!({})
    } else {
        action.args.clone()
    }
}

fn node_state(node: &SemanticNode) -> serde_json::Value {
    serde_json::json!({
        "ref": node.id.0,
        "role": node.role.code(),
        "label": node.label,
        "section": node.section,
        "value": node.value,
        "state": {
            "enabled": node.state.enabled,
            "selected": node.state.selected,
            "checked": node.state.checked,
            "expanded": node.state.expanded,
            "readonly": node.state.readonly,
            "loading": node.state.loading,
        },
        "secret": node.marks.secret,
        "confirm": node.marks.confirm.is_some(),
    })
}
