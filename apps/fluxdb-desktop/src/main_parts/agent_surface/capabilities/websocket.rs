// WebSocket 工作台能力：有界投影连接草稿、状态与消息流，连接/发送/断开走既有会话入口。

use crate::TabKind;
use fluxdb_app::{AppCommand, AppEvent, CandidateEffect, PageId, PageKind, WebSocketStatus};
use fluxdb_core::ToolRisk;

use super::super::frame::{StateRedaction, SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct WebSocketCapability;

const MAX_MESSAGE_CHARS: usize = 4_000;
const MAX_VISIBLE_MESSAGES: usize = 100;

fn status_name(status: WebSocketStatus) -> &'static str {
    match status {
        WebSocketStatus::Disconnected => "disconnected",
        WebSocketStatus::Connecting => "connecting",
        WebSocketStatus::Connected => "connected",
        WebSocketStatus::Closed => "closed",
    }
}

fn active(status: WebSocketStatus) -> bool {
    matches!(
        status,
        WebSocketStatus::Connecting | WebSocketStatus::Connected
    )
}

impl Capability for WebSocketCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::WebSocket(state) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("websocket:{}", surface.tab.id.0)),
            kind: PageKind::HttpPanel,
            title: surface.tab.title.clone(),
            busy: state.status == WebSocketStatus::Connecting,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::WebSocket(state) = &surface.tab.kind else {
            return;
        };
        let connected = state.status == WebSocketStatus::Connected;
        let connecting = state.status == WebSocketStatus::Connecting;
        let message_total = state.messages.len();
        let start = message_total.saturating_sub(MAX_VISIBLE_MESSAGES);
        let visible = &state.messages[start..];

        out.state.insert(
            "name".into(),
            serde_json::json!(state.name.as_deref().map(|name| truncate_chars(name, 200))),
        );
        out.state.insert("url".into(), serde_json::json!(state.url));
        out.redact_state("url", StateRedaction::Url { max_chars: 1000 });
        out.state
            .insert("headers".into(), serde_json::json!(state.headers));
        out.redact_state("headers", StateRedaction::HeadersText { max_chars: 2000 });
        out.state.insert(
            "status".into(),
            serde_json::json!(status_name(state.status)),
        );
        out.state
            .insert("connected".into(), serde_json::json!(connected));
        out.state
            .insert("connecting".into(), serde_json::json!(connecting));
        out.state.insert(
            "error".into(),
            serde_json::json!(state.error.as_ref().map(|error| serde_json::json!({
                "title": error.title,
                "message": error.message,
            }))),
        );
        out.redact_state("error.title", StateRedaction::UrlText { max_chars: 120 });
        out.redact_state("error.message", StateRedaction::UrlText { max_chars: 512 });
        out.state
            .insert("message_total".into(), serde_json::json!(message_total));
        let messages = visible
            .iter()
            .rev()
            .map(|message| {
                serde_json::json!({
                    "direction": match message.direction {
                        fluxdb_app::WebSocketDirection::Sent => "sent",
                        fluxdb_app::WebSocketDirection::Received => "received",
                    },
                    "binary": message.binary,
                    "text": truncate_chars(&message.text, 1000),
                    "at_ms": message.at_ms,
                })
            })
            .collect::<Vec<_>>();
        out.state
            .insert("messages".into(), serde_json::json!(messages));

        let can_connect = !active(state.status) && !state.url.trim().is_empty();
        if can_connect {
            let mut connect_node =
                SemanticNode::new("websocket-connect", SemanticRole::Button, "连接 WebSocket");
            connect_node.actions.push(ActionDescriptor {
                op: "connect_websocket".into(),
                title: "连接 WebSocket".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::ExternalSideEffect,
                risk: ToolRisk::Write,
                object: None,
                confirm: None,
            });
            out.nodes.push(connect_node);
        }
        let mut messages_node = SemanticNode::new(
            "websocket-messages",
            SemanticRole::Table,
            "WebSocket 消息流",
        );
        messages_node.state.enabled = !scope.busy;
        messages_node.value = Some(format!("共 {message_total} 条消息"));
        if !scope.busy && connected {
            messages_node.actions.push(ActionDescriptor {
                op: "send_websocket_message".into(),
                title: "发送 WebSocket 消息".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["text"],
                    "properties": {
                        "text": { "type": "string", "maxLength": MAX_MESSAGE_CHARS }
                    }
                }),
                effect: CandidateEffect::ExternalSideEffect,
                risk: ToolRisk::Write,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(messages_node);

        if scope.busy {
            return;
        }
        for (offset, message) in visible.iter().rev().enumerate() {
            let prefix = match message.direction {
                fluxdb_app::WebSocketDirection::Sent => "发送",
                fluxdb_app::WebSocketDirection::Received => "接收",
            };
            let mut node = SemanticNode::new(
                format!("websocket-message:{offset}"),
                SemanticRole::ListItem,
                format!(
                    "{prefix}{}消息",
                    if message.binary {
                        "二进制"
                    } else {
                        "文本"
                    }
                ),
            );
            node.section = Some("WebSocket 消息流".into());
            node.value = Some(truncate_chars(&message.text, 300));
            out.nodes.push(node);
        }
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::HttpPanel
            && matches!(op, "connect_websocket" | "send_websocket_message")
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some((url, status)) = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::WebSocket(state) => Some((state.url.clone(), state.status)),
                _ => None,
            })
        else {
            return CapabilityResult::rejected("WebSocket 标签页不在当前页");
        };
        match action.op.as_str() {
            "connect_websocket" => {
                if active(status) {
                    return CapabilityResult::rejected("WebSocket 已连接或正在连接");
                }
                if url.trim().is_empty() {
                    return CapabilityResult::rejected("WebSocket 地址为空");
                }
                let Some(state) = ctx
                    .app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::WebSocket(state) => Some(state.clone()),
                        _ => None,
                    })
                else {
                    return CapabilityResult::rejected("WebSocket 标签页不在当前页");
                };
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                let (url_input, headers_input, _) =
                    app.websocket_inputs(tab_id, &state, window, cx);
                if url_input.read(cx).value() != state.url {
                    url_input.update(&mut **cx, |input, cx| {
                        input.set_value(state.url.as_str(), window, cx);
                    });
                }
                if headers_input.read(cx).value() != state.headers {
                    headers_input.update(&mut **cx, |input, cx| {
                        input.set_value(state.headers.as_str(), window, cx);
                    });
                }
                app.websocket_connect(tab_id, &url_input, &headers_input, cx);
                CapabilityResult::ok("已开始连接 WebSocket")
            }
            "send_websocket_message" => {
                if status != WebSocketStatus::Connected {
                    return CapabilityResult::rejected("WebSocket 尚未连接");
                }
                let Some(text) = action.args["text"].as_str() else {
                    return CapabilityResult::rejected("消息文本无效");
                };
                if text.is_empty() || text.chars().count() > MAX_MESSAGE_CHARS {
                    return CapabilityResult::rejected("消息文本为空或过长");
                }
                let ActionContext { app, .. } = ctx;
                let Some(session) = app.websocket_sessions.get(&tab_id) else {
                    return CapabilityResult::rejected("WebSocket 会话不存在");
                };
                if session
                    .commands
                    .send(fluxdb_app::WebSocketCommand::Text(text.to_string()))
                    .is_err()
                {
                    return CapabilityResult::rejected("WebSocket 会话已关闭");
                }
                let event = ctx.dispatch(AppCommand::AppendWebSocketMessage {
                    tab_id,
                    message: fluxdb_app::WebSocketMessage {
                        direction: fluxdb_app::WebSocketDirection::Sent,
                        binary: false,
                        text: text.to_string(),
                        at_ms: crate::http_now_ms(),
                    },
                });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法记录已发送的 WebSocket 消息");
                }
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                if let Some(input) = app.websocket_message_inputs.get(&tab_id).cloned() {
                    input.update(&mut **cx, |state, cx| {
                        state.set_value("", window, cx);
                    });
                }
                CapabilityResult::ok("已发送 WebSocket 消息")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
