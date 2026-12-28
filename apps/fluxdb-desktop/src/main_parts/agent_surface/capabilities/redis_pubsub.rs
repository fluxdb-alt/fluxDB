// Redis Pub/Sub 能力：有界投影订阅通道与消息流，订阅/取消/发布/清空走既有会话入口。

use crate::TabKind;
use fluxdb_app::{CandidateEffect, PageId, PageKind};
use fluxdb_core::ToolRisk;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct RedisPubSubCapability;

const MAX_VISIBLE_MESSAGES: usize = 50;

fn sync_input_entity(
    entity: Option<gpui::Entity<gpui_component::input::InputState>>,
    text: &str,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<'_, crate::NavicatMain>,
) {
    if let Some(entity) = entity {
        entity.update(cx, |state, cx| state.set_value(text, window, cx));
    }
}

impl Capability for RedisPubSubCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::RedisPubSub(_) = &surface.tab.kind else {
            return None;
        };
        let busy = surface
            .app
            .pubsub_sessions
            .get(&surface.tab.id)
            .is_some_and(|model| model.connecting);
        Some(SurfaceScope {
            page: PageId::new(format!("redis-pubsub:{}", surface.tab.id.0)),
            kind: PageKind::Redis,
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
        let TabKind::RedisPubSub(pubsub) = &surface.tab.kind else {
            return;
        };
        let tab_id = surface.tab.id;
        let model = surface.app.pubsub_sessions.get(&tab_id);
        let read_only =
            model.is_some_and(|model| fluxdb_app::connection_is_read_only(&model.config));
        let connected = model.is_some_and(|model| model.connected);
        let connecting = model.is_some_and(|model| model.connecting);
        let message_total = model.map(|model| model.messages.len()).unwrap_or(0);
        let page_size = model
            .map(|model| model.message_page_size.max(1))
            .unwrap_or(50);
        let page = model.map(|model| model.message_page).unwrap_or(0);
        let page_count = message_total.div_ceil(page_size);

        out.state.insert(
            "connection_id".into(),
            serde_json::json!(pubsub.connection_id.0),
        );
        out.state
            .insert("database".into(), serde_json::json!(pubsub.database));
        out.state
            .insert("available".into(), serde_json::json!(model.is_some()));
        out.state
            .insert("connected".into(), serde_json::json!(connected));
        out.state
            .insert("connecting".into(), serde_json::json!(connecting));
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));
        out.state.insert(
            "error".into(),
            serde_json::json!(model.and_then(|model| model.error.clone())),
        );
        out.state.insert(
            "subscribed".into(),
            serde_json::json!(
                model
                    .map(|model| model.subscribed.clone())
                    .unwrap_or_default()
            ),
        );
        out.state.insert(
            "last_publish_count".into(),
            serde_json::json!(model.map(|model| model.last_publish_count)),
        );
        out.state
            .insert("message_total".into(), serde_json::json!(message_total));
        out.state
            .insert("message_page".into(), serde_json::json!(page));
        out.state
            .insert("message_page_size".into(), serde_json::json!(page_size));
        out.state
            .insert("message_page_count".into(), serde_json::json!(page_count));
        out.state.insert(
            "subscribe_input".into(),
            serde_json::json!(model.map(|model| truncate_chars(&model.subscribe_input, 500))),
        );
        out.state.insert(
            "publish_channel".into(),
            serde_json::json!(model.map(|model| truncate_chars(&model.publish_channel, 500))),
        );
        out.state.insert(
            "publish_message".into(),
            serde_json::json!(model.map(|model| truncate_chars(&model.publish_message, 1000))),
        );
        let messages = model
            .map(|model| {
                let mut newest_first: Vec<&crate::PubSubMessageView> =
                    model.messages.iter().collect();
                newest_first.reverse();
                newest_first
                    .into_iter()
                    .skip(page.saturating_mul(page_size))
                    .take(page_size.min(MAX_VISIBLE_MESSAGES))
                    .map(|message| {
                        serde_json::json!({
                            "pattern": message.pattern,
                            "channel": truncate_chars(&message.channel, 200),
                            "payload": truncate_chars(&message.payload, 300),
                            "received_at": message.received_at,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        out.state
            .insert("messages".into(), serde_json::json!(messages));

        let publish_channel = model
            .map(|model| model.publish_channel.trim().to_string())
            .unwrap_or_default();
        let publish_message = model
            .map(|model| model.publish_message.clone())
            .unwrap_or_default();
        let mut publish = SemanticNode::new("pubsub-publish", SemanticRole::Button, "发布消息");
        let can_publish = model.is_some() && connected && !read_only && !publish_channel.is_empty();
        publish.state.enabled = can_publish;
        if can_publish {
            publish.actions.push(ActionDescriptor {
                op: "publish_pubsub_message".into(),
                title: format!("向通道 {publish_channel} 发布消息"),
                args: serde_json::json!({
                    "channel": publish_channel,
                    "message": publish_message,
                }),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::Mutating,
                risk: ToolRisk::Write,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(publish);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Redis && op == "publish_pubsub_message"
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some((connected, read_only)) = ctx.app.pubsub_sessions.get(&tab_id).map(|model| {
            (
                model.connected,
                fluxdb_app::connection_is_read_only(&model.config),
            )
        }) else {
            return CapabilityResult::rejected("Pub/Sub 会话尚未建立");
        };
        match action.op.as_str() {
            "publish_pubsub_message" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许发布消息");
                }
                if !connected {
                    return CapabilityResult::rejected("Pub/Sub 尚未连接");
                }
                let Some(channel) = action.args["channel"].as_str() else {
                    return CapabilityResult::rejected("通道参数无效");
                };
                let Some(message) = action.args["message"].as_str() else {
                    return CapabilityResult::rejected("消息参数无效");
                };
                let channel = channel.trim();
                if channel.is_empty() {
                    return CapabilityResult::rejected("通道不能为空");
                }
                let ActionContext { app, .. } = ctx;
                app.pubsub_publish(tab_id, channel, message);
                let entity = if let Some(model) = app.pubsub_sessions.get_mut(&tab_id) {
                    model.publish_message.clear();
                    model.publish_message_input_entity.clone()
                } else {
                    None
                };
                let ActionContext { window, cx, .. } = ctx;
                sync_input_entity(entity, "", window, cx);
                CapabilityResult::ok("已发布消息")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
