// HTTP 请求工作台能力：有界投影草稿与响应，发送/取消复用既有请求管线。

use crate::TabKind;
use fluxdb_app::{
    AppCommand, AppEvent, CandidateEffect, HttpMethod, HttpResponseState, PageId, PageKind,
};
use fluxdb_core::ToolRisk;

use super::super::frame::{StateRedaction, SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct HttpRequestCapability;

const MAX_BODY_CHARS: usize = 32_000;
const MAX_VISIBLE_RESPONSE_HEADERS: usize = 50;

fn response_summary(response: &HttpResponseState) -> serde_json::Value {
    let headers = response
        .headers
        .iter()
        .map(|(name, value)| {
            serde_json::json!({
                "name": name,
                "value": value,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "status": response.status,
        "reason": truncate_chars(&response.reason, 200),
        "headers": headers,
        "header_total": response.headers.len(),
        "body": truncate_chars(&response.body, 2_000),
        "body_bytes": response.body_bytes,
        "truncated": response.truncated,
        "elapsed_ms": response.elapsed_ms,
    })
}

impl Capability for HttpRequestCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::HttpRequest(request) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("http-request:{}", surface.tab.id.0)),
            kind: PageKind::HttpPanel,
            title: surface.tab.title.clone(),
            busy: request.sending,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::HttpRequest(request) = &surface.tab.kind else {
            return;
        };
        out.state.insert(
            "name".into(),
            serde_json::json!(
                request
                    .name
                    .as_deref()
                    .map(|name| truncate_chars(name, 200))
            ),
        );
        out.state
            .insert("method".into(), serde_json::json!(request.method.as_str()));
        out.state
            .insert("url".into(), serde_json::json!(request.url));
        out.redact_state("url", StateRedaction::Url { max_chars: 1000 });
        out.state
            .insert("headers".into(), serde_json::json!(request.headers));
        out.redact_state("headers", StateRedaction::HeadersText { max_chars: 2000 });
        out.state
            .insert("body".into(), serde_json::json!(request.body));
        out.redact_state("body", StateRedaction::Secret);
        out.state
            .insert("sending".into(), serde_json::json!(request.sending));
        out.state.insert(
            "response".into(),
            request
                .response
                .as_ref()
                .map(response_summary)
                .unwrap_or(serde_json::Value::Null),
        );
        out.redact_state(
            "response.headers",
            StateRedaction::HeadersList {
                max_items: MAX_VISIBLE_RESPONSE_HEADERS,
                max_name_chars: 120,
                max_value_chars: 300,
            },
        );
        out.state.insert(
            "error".into(),
            serde_json::json!(request.error.as_ref().map(|error| serde_json::json!({
                "title": error.title,
                "message": error.message,
            }))),
        );
        out.redact_state("error.title", StateRedaction::UrlText { max_chars: 120 });
        out.redact_state("error.message", StateRedaction::UrlText { max_chars: 512 });

        let body_editable = request.body.chars().count() <= MAX_BODY_CHARS;
        let mut request_node =
            SemanticNode::new("http-request", SemanticRole::Section, "HTTP 请求草稿");
        request_node.value = Some(format!("{} {}", request.method.as_str(), request.url));
        request_node.marks.secret = true;
        request_node.state.enabled = !scope.busy && body_editable;
        if request_node.state.enabled {
            request_node.actions.push(ActionDescriptor {
                op: "set_http_request_draft".into(),
                title: "更新 HTTP 请求草稿".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "method": {
                            "type": "string",
                            "enum": ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]
                        },
                        "body": { "type": "string", "maxLength": MAX_BODY_CHARS }
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(request_node);

        let mut actions_node =
            SemanticNode::new("http-actions", SemanticRole::Button, "HTTP 请求操作");
        if !request.sending && !request.url.trim().is_empty() {
            actions_node.actions.push(ActionDescriptor {
                op: "send_http_request".into(),
                title: "发送 HTTP 请求".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::ExternalSideEffect,
                risk: ToolRisk::Write,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(actions_node);

        let mut response_node =
            SemanticNode::new("http-response", SemanticRole::Section, "HTTP 响应");
        response_node.value = request.response.as_ref().map(|response| {
            truncate_chars(
                &format!(
                    "{} {} · {} ms",
                    response.status, response.reason, response.elapsed_ms
                ),
                200,
            )
        });
        out.nodes.push(response_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::HttpPanel
            && matches!(op, "set_http_request_draft" | "send_http_request")
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some((method, url, headers, body, sending)) = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some((
                    request.method,
                    request.url.clone(),
                    request.headers.clone(),
                    request.body.clone(),
                    request.sending,
                )),
                _ => None,
            })
        else {
            return CapabilityResult::rejected("HTTP 请求标签页不在当前页");
        };
        match action.op.as_str() {
            "set_http_request_draft" => {
                if sending {
                    return CapabilityResult::rejected("HTTP 请求发送中，无法修改草稿");
                }
                if action.args.get("method").is_none() && action.args.get("body").is_none() {
                    return CapabilityResult::rejected("未提供 HTTP 草稿字段");
                }
                let next_method = match action.args.get("method") {
                    Some(value) => match value.as_str().and_then(HttpMethod::parse) {
                        Some(method) => method,
                        None => return CapabilityResult::rejected("HTTP 方法无效"),
                    },
                    None => method,
                };
                let next_body = match action.args.get("body") {
                    Some(value) => match value.as_str() {
                        Some(body) if body.chars().count() <= MAX_BODY_CHARS => body.to_string(),
                        _ => return CapabilityResult::rejected("HTTP 请求体无效或过长"),
                    },
                    None => body.clone(),
                };
                let body_changed = next_body != body;
                let event = ctx.dispatch(AppCommand::UpdateHttpRequest {
                    tab_id,
                    method: next_method,
                    url,
                    headers,
                    body: next_body.clone(),
                });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法更新 HTTP 请求草稿");
                }
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                if body_changed && let Some(editor) = app.http_body_inputs.get(&tab_id).cloned() {
                    editor.update(&mut **cx, |state, cx| {
                        state.set_value(next_body.as_str(), window, cx);
                    });
                }
                CapabilityResult::ok("已更新 HTTP 请求草稿")
            }
            "send_http_request" => {
                if sending {
                    return CapabilityResult::rejected("HTTP 请求已在发送中");
                }
                if url.trim().is_empty() {
                    return CapabilityResult::rejected("HTTP 请求地址为空");
                }
                let Some(request) = ctx
                    .app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => Some(request.clone()),
                        _ => None,
                    })
                else {
                    return CapabilityResult::rejected("HTTP 请求标签页不在当前页");
                };
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                let (url_input, headers_input, body_input) =
                    app.http_request_inputs(tab_id, &request, window, cx);
                if url_input.read(cx).value() != request.url {
                    url_input.update(&mut **cx, |input, cx| {
                        input.set_value(request.url.as_str(), window, cx);
                    });
                }
                if headers_input.read(cx).value() != request.headers {
                    headers_input.update(&mut **cx, |input, cx| {
                        input.set_value(request.headers.as_str(), window, cx);
                    });
                }
                if body_input.read(cx).value() != request.body {
                    body_input.update(&mut **cx, |input, cx| {
                        input.set_value(request.body.as_str(), window, cx);
                    });
                }
                app.http_reload_param_rows(tab_id, &url_input, window, cx);
                app.http_reload_header_rows(tab_id, &headers_input, window, cx);
                match app.send_http_request(
                    tab_id,
                    &url_input,
                    &headers_input,
                    &body_input,
                    window,
                    cx,
                ) {
                    Ok(()) => CapabilityResult::ok("已提交 HTTP 请求"),
                    Err(_) => CapabilityResult::rejected("HTTP 请求发送失败"),
                }
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
