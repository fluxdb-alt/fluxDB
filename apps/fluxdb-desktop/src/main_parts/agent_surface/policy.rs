// 语义投影策略：hidden 节点不进入快照，secret 值永不出现在状态 JSON 或候选中。

use fluxdb_app::CandidateEffect;

use super::frame::StateRedaction;
use super::model::{ActionDescriptor, SemanticNode};

pub const MAX_SURFACE_NODES: usize = 200;
pub const MAX_LABEL_CHARS: usize = 256;
pub const MAX_VALUE_CHARS: usize = 512;
pub const MAX_SECTION_CHARS: usize = 128;

/// secret 节点统一替换文本；动作保留 op/schema/effect 以支持受限操作。
const SECRET_REDACTED: &str = "[REDACTED]";

/// 返回可公开节点；hidden 直接丢弃，secret 清值与所有可能泄漏名称的文本（label/section/动作标题/固定参数）。
pub fn sanitize_node(node: &SemanticNode) -> Option<SemanticNode> {
    if node.marks.hidden {
        return None;
    }
    let mut sanitized = node.clone();
    if sanitized.marks.secret {
        sanitized.value = None;
        sanitized.label = SECRET_REDACTED.into();
        sanitized.section = sanitized.section.map(|_| SECRET_REDACTED.to_string());
        for action in &mut sanitized.actions {
            action.title = SECRET_REDACTED.into();
            action.args = serde_json::json!({});
        }
    }
    sanitized.label = truncate_chars(&sanitized.label, MAX_LABEL_CHARS);
    sanitized.section = sanitized
        .section
        .map(|value| truncate_chars(&value, MAX_SECTION_CHARS));
    sanitized.value = sanitized
        .value
        .map(|value| truncate_chars(&value, MAX_VALUE_CHARS));
    sanitized
        .actions
        .retain(|action| action_is_available(node, action));
    Some(sanitized)
}

fn action_is_available(node: &SemanticNode, action: &ActionDescriptor) -> bool {
    if !node.state.enabled || node.state.readonly || action.op.trim().is_empty() {
        return false;
    }
    !action.title.trim().is_empty()
}

/// 变更类动作无论组件是否显式标记都必须进入人工审批。
pub fn action_requires_approval(node: &SemanticNode, action: &ActionDescriptor) -> bool {
    action.confirm.is_some()
        || node.marks.confirm.is_some()
        || matches!(
            action.effect,
            CandidateEffect::Mutating | CandidateEffect::ExternalSideEffect
        )
}

pub fn approval_text(node: &SemanticNode, action: &ActionDescriptor) -> Option<String> {
    let explicit = action
        .confirm
        .as_deref()
        .or(node.marks.confirm.as_deref())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| truncate_chars(text, 200));
    if explicit.is_some() {
        return explicit;
    }
    action_requires_approval(node, action)
        .then(|| truncate_chars(action.title.trim(), 200))
        .filter(|text| !text.is_empty())
}

/// 按能力声明的路径统一脱敏 state；能力层只插入原始值并标注字段类型。
pub fn sanitize_state(
    state: &mut serde_json::Map<String, serde_json::Value>,
    redactions: &[(String, StateRedaction)],
) {
    for (path, redaction) in redactions {
        let Some(value) = state_value_mut(state, path) else {
            continue;
        };
        match *redaction {
            StateRedaction::Url { max_chars } => {
                if let Some(raw) = value.as_str() {
                    *value = serde_json::json!(truncate_chars(
                        &fluxdb_app::http_tool_redact_url(raw),
                        max_chars
                    ));
                }
            }
            StateRedaction::UrlText { max_chars } => {
                if let Some(raw) = value.as_str() {
                    *value =
                        serde_json::json!(truncate_chars(&redact_urls_in_text(raw), max_chars));
                }
            }
            StateRedaction::HeadersText { max_chars } => {
                if let Some(raw) = value.as_str() {
                    *value = serde_json::json!(truncate_chars(
                        &fluxdb_app::http_tool_redact_headers_text(raw),
                        max_chars
                    ));
                }
            }
            StateRedaction::HeadersList {
                max_items,
                max_name_chars,
                max_value_chars,
            } => {
                let Some(items) = value.as_array_mut() else {
                    continue;
                };
                items.truncate(max_items);
                for item in items {
                    let Some(object) = item.as_object_mut() else {
                        continue;
                    };
                    let name = object
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let raw_value = object
                        .get("value")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let redacted = fluxdb_app::http_tool_redact_header_value(&name, raw_value);
                    object.insert(
                        "name".into(),
                        serde_json::json!(truncate_chars(&name, max_name_chars)),
                    );
                    object.insert(
                        "value".into(),
                        serde_json::json!(truncate_chars(&redacted, max_value_chars)),
                    );
                }
            }
            StateRedaction::Secret => {
                if let Some(raw) = value.as_str() {
                    *value = serde_json::json!(if raw.trim().is_empty() {
                        ""
                    } else {
                        "[REDACTED]"
                    });
                }
            }
        }
    }
}

fn state_value_mut<'a>(
    state: &'a mut serde_json::Map<String, serde_json::Value>,
    path: &str,
) -> Option<&'a mut serde_json::Value> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut value = state.get_mut(first)?;
    for part in parts {
        value = value.as_object_mut()?.get_mut(part)?;
    }
    Some(value)
}

/// 文案中回显的 http(s)/ws(s) 片段按 URL 规则脱敏（scheme 不区分大小写）。
fn redact_urls_in_text(text: &str) -> String {
    fn find_scheme(text: &str) -> Option<usize> {
        [
            &b"http://"[..],
            &b"https://"[..],
            &b"ws://"[..],
            &b"wss://"[..],
        ]
        .into_iter()
        .filter_map(|scheme| {
            text.as_bytes()
                .windows(scheme.len())
                .position(|window| window.eq_ignore_ascii_case(scheme))
        })
        .min()
    }

    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_scheme(rest) {
        result.push_str(&rest[..start]);
        let after = &rest[start..];
        let end = after
            .char_indices()
            .find(|(_, ch)| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '（' | '）' | '：' | '，' | '。' | '"' | '\'' | '<' | '>' | '`'
                    )
            })
            .map(|(index, _)| index)
            .unwrap_or(after.len());
        result.push_str(&fluxdb_app::http_tool_redact_url(&after[..end]));
        rest = &after[end..];
    }
    result.push_str(rest);
    result
}

pub fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_surface::model::{ElementId, SemanticMarks, SemanticRole, SemanticState};

    #[test]
    fn sanitize_state_redacts_declared_paths() {
        let mut state = serde_json::json!({
            "url": "https://user:pass@example.com/api?token=secret",
            "headers": "Authorization: Bearer secret\nX-Trace: trace-1",
            "body": "{\"password\":\"secret\"}",
            "empty_body": "  ",
            "error": {
                "title": "连接 https://user:pass@example.com/api?token=secret 失败",
                "message": "WSS://user:pass@example.com/socket?token=secret 关闭"
            },
            "response": {
                "headers": [
                    { "name": "Set-Cookie", "value": "sid=secret" },
                    { "name": "X-Trace", "value": "trace-1" }
                ]
            }
        })
        .as_object()
        .expect("object")
        .clone();
        sanitize_state(
            &mut state,
            &[
                ("url".into(), StateRedaction::Url { max_chars: 1000 }),
                (
                    "headers".into(),
                    StateRedaction::HeadersText { max_chars: 2000 },
                ),
                ("body".into(), StateRedaction::Secret),
                ("empty_body".into(), StateRedaction::Secret),
                (
                    "error.title".into(),
                    StateRedaction::UrlText { max_chars: 120 },
                ),
                (
                    "error.message".into(),
                    StateRedaction::UrlText { max_chars: 512 },
                ),
                (
                    "response.headers".into(),
                    StateRedaction::HeadersList {
                        max_items: 10,
                        max_name_chars: 120,
                        max_value_chars: 300,
                    },
                ),
            ],
        );
        let url = state["url"].as_str().expect("url");
        assert!(!url.contains("pass") && !url.contains("secret"));
        assert_eq!(
            state["headers"],
            "Authorization: [REDACTED]\nX-Trace: trace-1"
        );
        assert_eq!(state["body"], "[REDACTED]");
        assert_eq!(state["empty_body"], "");
        let title = state["error"]["title"].as_str().expect("title");
        let message = state["error"]["message"].as_str().expect("message");
        assert!(!title.contains("pass") && !title.contains("secret"));
        assert!(!message.contains("pass") && !message.contains("secret"));
        let headers = state["response"]["headers"].as_array().expect("headers");
        assert_eq!(headers[0]["name"], "Set-Cookie");
        assert_eq!(headers[0]["value"], "[REDACTED]");
        assert_eq!(headers[1]["name"], "X-Trace");
        assert_eq!(headers[1]["value"], "trace-1");
    }

    #[test]
    fn mutating_action_without_mark_uses_title_as_approval_text() {
        let node = SemanticNode {
            id: ElementId("run".into()),
            role: SemanticRole::Button,
            label: "运行".into(),
            section: None,
            value: None,
            state: SemanticState::enabled(),
            actions: Vec::new(),
            marks: Default::default(),
        };
        let action = ActionDescriptor {
            op: "press".into(),
            title: "运行查询".into(),
            args: serde_json::Value::Null,
            args_schema: serde_json::Value::Null,
            effect: CandidateEffect::Mutating,
            risk: fluxdb_core::ToolRisk::Write,
            object: None,
            confirm: None,
        };
        assert!(action_requires_approval(&node, &action));
        assert_eq!(approval_text(&node, &action).as_deref(), Some("运行查询"));

        let mut marked = node.clone();
        marked.marks = SemanticMarks::confirm("确认运行");
        assert_eq!(approval_text(&marked, &action).as_deref(), Some("确认运行"));
    }

    #[test]
    fn secret_node_redacts_label_section_action_title_and_fixed_args() {
        let mut node = SemanticNode::new("api-key", SemanticRole::Input, "API Key");
        node.section = Some("设置 > 模型".into());
        node.value = Some("sk-secret-value".into());
        node.marks = SemanticMarks::secret();
        node.actions.push(ActionDescriptor {
            op: "set_text".into(),
            title: "输入 API Key".into(),
            args: serde_json::json!({ "current": "sk-secret-value" }),
            args_schema: serde_json::json!({ "type": "object" }),
            effect: CandidateEffect::LocalUiMutation,
            risk: fluxdb_core::ToolRisk::Read,
            object: None,
            confirm: None,
        });

        let sanitized = sanitize_node(&node).expect("secret node keeps restricted action");
        assert_eq!(sanitized.label, "[REDACTED]");
        assert_eq!(sanitized.section.as_deref(), Some("[REDACTED]"));
        assert!(sanitized.value.is_none());
        assert_eq!(sanitized.actions.len(), 1);
        let action = &sanitized.actions[0];
        assert_eq!(action.op, "set_text");
        assert_eq!(action.title, "[REDACTED]");
        assert_eq!(action.args, serde_json::json!({}));
        assert_eq!(action.args_schema, serde_json::json!({ "type": "object" }));
        assert_eq!(action.effect, CandidateEffect::LocalUiMutation);
        let rendered = format!("{sanitized:?}");
        for sensitive in ["sk-secret-value", "API Key", "设置 > 模型", "输入 API Key"] {
            assert!(
                !rendered.contains(sensitive),
                "secret node leaked {sensitive}"
            );
        }

        let mut hidden = node.clone();
        hidden.marks = SemanticMarks::hidden();
        assert!(sanitize_node(&hidden).is_none());
    }
}
