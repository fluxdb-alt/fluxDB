// 内部 Agent 操作桌面 HTTP 面板的结构化动作。
//
// 工具线程只提交动作并等待有界回执；真正的打开请求、切换环境、填表、点击发送
// 与刷新响应都由桌面端经既有 UI/AppCommand 完成。这里不接受任意 URL，不执行
// 脚本、WebSocket 或本地文件上传，返回值只含脱敏摘要。
const AI_HTTP_PAGE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
const AI_HTTP_PAGE_MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiHttpNameValue {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiHttpBodyFieldInput {
    pub name: String,
    pub value: String,
    #[serde(default = "ai_http_page_true")]
    pub enabled: bool,
}

fn ai_http_page_true() -> bool {
    true
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AiHttpPageArguments {
    request_id: String,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    path_params: Vec<AiHttpNameValue>,
    #[serde(default)]
    query_params: Vec<AiHttpNameValue>,
    #[serde(default)]
    headers: Vec<AiHttpNameValue>,
    #[serde(default)]
    body_kind: Option<String>,
    #[serde(default)]
    body_language: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    body_fields: Option<Vec<AiHttpBodyFieldInput>>,
    #[serde(default)]
    auth_kind: Option<String>,
    #[serde(default)]
    auth_fields: BTreeMap<String, String>,
    #[serde(default)]
    overwrite: bool,
    #[serde(default = "ai_http_page_true")]
    execute: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiHttpPageBodyKind {
    None,
    Raw,
    Urlencoded,
    FormData,
}

impl AiHttpPageBodyKind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "raw" => Some(Self::Raw),
            "urlencoded" => Some(Self::Urlencoded),
            "form_data" => Some(Self::FormData),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Raw => "raw",
            Self::Urlencoded => "urlencoded",
            Self::FormData => "form_data",
        }
    }
}

fn ai_http_page_body_language(value: &str) -> Option<&'static str> {
    match value {
        "json" => Some("json"),
        "text" => Some("text"),
        "xml" => Some("xml"),
        "html" => Some("html"),
        "javascript" => Some("javascript"),
        _ => None,
    }
}

/// 桌面端待执行的一次 HTTP 面板动作；含参数/鉴权字段，不派生 `Debug`/`Serialize`。
pub struct AiHttpPageRequest {
    pub turn_id: String,
    pub saved_id: String,
    pub environment_id: Option<String>,
    pub path_params: Vec<(String, String)>,
    pub query_params: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body_kind: Option<&'static str>,
    pub body_language: Option<&'static str>,
    pub body: Option<String>,
    pub body_fields: Option<Vec<fluxdb_core::HttpBodyField>>,
    pub auth_kind: Option<HttpAuthKind>,
    pub auth_fields: BTreeMap<String, String>,
    pub overwrite: bool,
    pub execute: bool,
    /// 内部会话要求所属 Turn 仍在运行；外部 MCP 调用没有内部 Turn，不按此取消。
    pub requires_active_turn: bool,
    cancel: fluxdb_core::CancelFlag,
    deadline: std::time::Instant,
    reply: Mutex<AiHttpPageReply>,
}

struct AiHttpPageReply {
    result: Option<Result<serde_json::Value, &'static str>>,
    waker: Option<std::task::Waker>,
}

impl std::fmt::Debug for AiHttpPageRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiHttpPageRequest")
            .field("turn_id", &self.turn_id)
            .field("saved_id", &self.saved_id)
            .finish_non_exhaustive()
    }
}

impl AiHttpPageRequest {
    pub fn active(&self) -> bool {
        !self.cancel.is_cancelled()
            && std::time::Instant::now() < self.deadline
            && self.reply.lock().is_ok_and(|reply| reply.result.is_none())
    }

    pub fn has_draft_overrides(&self) -> bool {
        !self.path_params.is_empty()
            || !self.query_params.is_empty()
            || !self.headers.is_empty()
            || self.body_kind.is_some()
            || self.body_language.is_some()
            || self.body.is_some()
            || self.body_fields.is_some()
            || self.auth_kind.is_some()
            || !self.auth_fields.is_empty()
    }

    pub fn complete(&self, result: Result<serde_json::Value, &'static str>) {
        if let Ok(mut reply) = self.reply.lock()
            && reply.result.is_none()
        {
            reply.result = Some(if self.cancel.is_cancelled() {
                Err("http_page_cancelled")
            } else if std::time::Instant::now() >= self.deadline {
                Err("http_page_timeout")
            } else {
                result
            });
            if let Some(waker) = reply.waker.take() {
                waker.wake();
            }
        }
    }

    async fn wait(&self) -> Result<serde_json::Value, &'static str> {
        std::future::poll_fn(|cx| {
            if self.cancel.is_cancelled() {
                self.complete(Err("http_page_cancelled"));
            } else if std::time::Instant::now() >= self.deadline {
                self.complete(Err("http_page_timeout"));
            }
            let Ok(mut reply) = self.reply.lock() else {
                return std::task::Poll::Ready(Err("http_page_unavailable"));
            };
            if let Some(result) = reply.result.take() {
                // 保留终态标志，迟到动作不能继续执行。
                reply.result = Some(Err("http_page_unavailable"));
                std::task::Poll::Ready(result)
            } else {
                reply.waker = Some(cx.waker().clone());
                std::task::Poll::Pending
            }
        })
        .await
    }
}

struct AiHttpPageWaitGuard(Arc<AiHttpPageRequest>);

impl Drop for AiHttpPageWaitGuard {
    fn drop(&mut self) {
        self.0.complete(Err("http_page_cancelled"));
    }
}

fn ai_http_page_auth_kind(value: &str) -> Result<HttpAuthKind, &'static str> {
    let value = if value.trim().is_empty() {
        "inherit"
    } else {
        value
    };
    http_auth_kinds()
        .iter()
        .find(|(kind, _)| kind.as_str() == value)
        .map(|(kind, _)| *kind)
        .ok_or("http_page_invalid")
}

fn ai_http_page_parse_args(
    value: &serde_json::Value,
    saved: &fluxdb_core::SavedHttpRequest,
) -> Result<AiHttpPageRequest, &'static str> {
    let args: AiHttpPageArguments =
        serde_json::from_value(value.clone()).map_err(|_| "http_page_invalid")?;
    if args.request_id.trim().is_empty() || args.request_id.len() > 128 {
        return Err("http_page_invalid");
    }
    if args
        .environment
        .as_deref()
        .is_some_and(|env| env.trim().is_empty() || env.len() > 128)
    {
        return Err("http_page_invalid");
    }
    if args.path_params.len() > 50
        || args.query_params.len() > 100
        || args.headers.len() > 100
        || args
            .body_fields
            .as_ref()
            .is_some_and(|fields| fields.len() > 200)
        || args.auth_fields.len() > 50
    {
        return Err("http_page_invalid");
    }
    for item in args
        .path_params
        .iter()
        .chain(args.query_params.iter())
        .chain(args.headers.iter())
    {
        if item.name.trim().is_empty() || item.name.len() > 256 || item.value.len() > 8192 {
            return Err("http_page_invalid");
        }
    }
    if let Some(body) = &args.body
        && body.len() > AI_HTTP_PAGE_MAX_BODY_BYTES
    {
        return Err("http_page_invalid");
    }
    if let Some(fields) = &args.body_fields {
        for field in fields {
            if field.name.trim().is_empty()
                || field.name.len() > 256
                || field.value.len() > 8192
            {
                return Err("http_page_invalid");
            }
        }
    }
    let explicit_body_kind = match args.body_kind.as_deref() {
        Some(value) => Some(AiHttpPageBodyKind::parse(value).ok_or("http_page_invalid")?),
        None => None,
    };
    let saved_body_kind = AiHttpPageBodyKind::parse(saved.body_kind.trim())
        .unwrap_or(AiHttpPageBodyKind::Raw);
    let body_kind = if explicit_body_kind.is_some() {
        explicit_body_kind
    } else if args.body_fields.is_some() {
        Some(match saved_body_kind {
            AiHttpPageBodyKind::Urlencoded | AiHttpPageBodyKind::FormData => saved_body_kind,
            _ => AiHttpPageBodyKind::FormData,
        })
    } else if args.body.is_some() {
        Some(AiHttpPageBodyKind::Raw)
    } else {
        None
    };
    let body_language = if let Some(language) = args.body_language.as_deref() {
        Some(ai_http_page_body_language(language).ok_or("http_page_invalid")?)
    } else {
        None
    };
    let auth_kind = args
        .auth_kind
        .as_deref()
        .map(ai_http_page_auth_kind)
        .transpose()?;
    let auth_kind_for_fields = auth_kind.unwrap_or_else(|| {
        ai_http_page_auth_kind(saved.auth_kind.trim()).unwrap_or(HttpAuthKind::None)
    });
    let specs = http_auth_field_specs(auth_kind_for_fields);
    let mut auth_bytes = 0usize;
    for (key, field_value) in &args.auth_fields {
        if !specs.iter().any(|spec| spec.key == key)
            || field_value.len() > AI_HTTP_PAGE_MAX_BODY_BYTES
        {
            return Err("http_page_invalid");
        }
        auth_bytes = auth_bytes.saturating_add(field_value.len());
    }
    if auth_bytes > AI_HTTP_PAGE_MAX_BODY_BYTES * 4 {
        return Err("http_page_invalid");
    }
    let body_fields = args.body_fields.as_ref().map(|fields| {
        fields
            .iter()
            .map(|field| fluxdb_core::HttpBodyField {
                name: field.name.clone(),
                value: field.value.clone(),
                enabled: field.enabled,
                is_file: false,
                description: String::new(),
            })
            .collect::<Vec<_>>()
    });
    Ok(AiHttpPageRequest {
        turn_id: String::new(),
        saved_id: saved.id.clone(),
        environment_id: None,
        path_params: args
            .path_params
            .iter()
            .map(|item| (item.name.clone(), item.value.clone()))
            .collect(),
        query_params: args
            .query_params
            .iter()
            .map(|item| (item.name.clone(), item.value.clone()))
            .collect(),
        headers: args
            .headers
            .iter()
            .map(|item| (item.name.clone(), item.value.clone()))
            .collect(),
        body_kind: body_kind.map(AiHttpPageBodyKind::as_str),
        body_language,
        body: args.body,
        body_fields,
        auth_kind,
        auth_fields: args.auth_fields,
        overwrite: args.overwrite,
        execute: args.execute,
        requires_active_turn: true,
        cancel: fluxdb_core::CancelFlag::new(),
        deadline: std::time::Instant::now(),
        reply: Mutex::new(AiHttpPageReply {
            result: None,
            waker: None,
        }),
    })
}

struct AiHttpPageTool {
    descriptor: fluxdb_core::ToolDescriptor,
    storage: fluxdb_storage::FileStorage,
    actions: Arc<dyn UiActionSink>,
    requires_active_turn: bool,
}

impl AiHttpPageTool {
    fn effective_risk(&self, arguments_json: &str) -> fluxdb_core::ToolRisk {
        let Ok(request_id) = http_tool_request_id(arguments_json) else {
            return fluxdb_core::ToolRisk::Write;
        };
        let Ok(data) = HttpStoreData::load(&self.storage) else {
            return fluxdb_core::ToolRisk::Write;
        };
        let Some(saved) = data.requests.iter().find(|saved| saved.id == request_id) else {
            return fluxdb_core::ToolRisk::Write;
        };
        match HttpMethod::parse(&saved.method) {
            Some(HttpMethod::Get | HttpMethod::Head | HttpMethod::Options) => {
                fluxdb_core::ToolRisk::Read
            }
            _ => fluxdb_core::ToolRisk::Write,
        }
    }
}

impl fluxdb_core::AiTool for AiHttpPageTool {
    fn descriptor(&self) -> &fluxdb_core::ToolDescriptor {
        &self.descriptor
    }

    fn effective_risk(&self, arguments_json: &str) -> fluxdb_core::ToolRisk {
        AiHttpPageTool::effective_risk(self, arguments_json)
    }

    fn execute(
        &self,
        ctx: fluxdb_core::ToolExecutionContext,
        arguments_json: String,
    ) -> fluxdb_core::AiFuture<'_, fluxdb_core::ToolReceipt> {
        Box::pin(async move {
            let started_at_ms = ai_chat_now();
            let result = async {
                if ctx.cancel.is_cancelled() {
                    return Err("http_page_cancelled");
                }
                let value: serde_json::Value =
                    serde_json::from_str(&arguments_json).map_err(|_| "http_page_invalid")?;
                let schema: serde_json::Value =
                    serde_json::from_str(&self.descriptor.input_schema_json)
                        .map_err(|_| "http_page_invalid")?;
                validate_schema(&schema, &value).map_err(|_| "http_page_invalid")?;
                let request_id = value
                    .get("request_id")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or("http_page_invalid")?;
                let data = HttpStoreData::load(&self.storage)
                    .map_err(|_| "http_page_unavailable")?;
                let saved = data
                    .requests
                    .iter()
                    .find(|saved| saved.id == request_id)
                    .cloned()
                    .ok_or("request_not_found")?;
                if saved.is_websocket() || saved.kind.trim() == "websocket" {
                    return Err("unsupported_request_kind");
                }
                HttpMethod::parse(&saved.method).ok_or("invalid_request_method")?;
                let chain =
                    http_tool_folder_inheritance_chain(&data.folders, saved.folder_id.as_deref());
                if http_tool_request_has_scripts(&saved, &chain, &data.folder_settings) {
                    return Err("scripts_unsupported");
                }
                if http_tool_request_has_file_body(&saved) {
                    return Err("file_body_unsupported");
                }
                let mut request = ai_http_page_parse_args(&value, &saved)?;
                if let Some(selector) =
                    request_environment_selector(&value).map_err(|_| "http_page_invalid")?
                {
                    let environment_id =
                        http_tool_resolve_environment_selector(&data.settings, &selector)
                            .map_err(|error| error.code)?;
                    request.environment_id = Some(environment_id);
                }
                request.turn_id = ctx.turn_id.clone();
                request.requires_active_turn = self.requires_active_turn;
                request.cancel = ctx.cancel.clone();
                request.deadline = std::time::Instant::now() + AI_HTTP_PAGE_WAIT;
                let request = Arc::new(request);
                let _guard = AiHttpPageWaitGuard(request.clone());
                if !request.active() {
                    return Err("http_page_cancelled");
                }
                self.actions
                    .submit(UiAction::HttpPage(request.clone()))
                    .map_err(|_| "http_page_unavailable")?;
                request.wait().await
            }
            .await;
            let (status, value, code) = match result {
                Ok(value) => (fluxdb_core::ToolReceiptStatus::Succeeded, value, None),
                Err(code) => (
                    if ctx.cancel.is_cancelled() || code == "http_page_cancelled" {
                        fluxdb_core::ToolReceiptStatus::Cancelled
                    } else {
                        fluxdb_core::ToolReceiptStatus::Failed
                    },
                    serde_json::json!({"error": code, "retryable": false}),
                    Some(code.to_string()),
                ),
            };
            Ok(fluxdb_core::ToolReceipt {
                call_id: ctx.call_id,
                tool_id: self.descriptor.id.clone(),
                status,
                result_json: value.to_string(),
                error_code: code,
                affected_rows: None,
                started_at_ms,
                finished_at_ms: ai_chat_now(),
            })
        })
    }
}

fn request_environment_selector(value: &serde_json::Value) -> Result<Option<String>, ()> {
    match value.get("environment") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => {
            Ok(Some(text.trim().to_string()))
        }
        _ => Err(()),
    }
}

/// HTTP 面板动作工具描述；内部 Agent 与 MCP 可见性投影共用。
pub fn ai_http_page_tool_descriptor() -> fluxdb_core::ToolDescriptor {
    let schema = serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["request_id"],
        "properties": {
            "request_id": {"type": "string", "minLength": 1, "maxLength": 128},
            "environment": {"type": "string", "minLength": 1, "maxLength": 128, "description": "Environment id or unique name; switches the visible desktop selection"},
            "path_params": {
                "type": "array", "maxItems": 50,
                "items": {"type": "object", "additionalProperties": false,
                    "required": ["name", "value"],
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": 128},
                        "value": {"type": "string", "maxLength": 8192}
                    }}
            },
            "query_params": {
                "type": "array", "maxItems": 100,
                "items": {"type": "object", "additionalProperties": false,
                    "required": ["name", "value"],
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": 256},
                        "value": {"type": "string", "maxLength": 8192}
                    }}
            },
            "headers": {
                "type": "array", "maxItems": 100,
                "items": {"type": "object", "additionalProperties": false,
                    "required": ["name", "value"],
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": 256},
                        "value": {"type": "string", "maxLength": 8192}
                    }}
            },
            "body_kind": {"type": "string", "enum": ["none", "raw", "urlencoded", "form_data"]},
            "body_language": {"type": "string", "enum": ["json", "text", "xml", "html", "javascript"]},
            "body": {"type": "string", "maxLength": 65536},
            "body_fields": {
                "type": "array", "maxItems": 200,
                "items": {"type": "object", "additionalProperties": false,
                    "required": ["name", "value"],
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": 256},
                        "value": {"type": "string", "maxLength": 8192},
                        "enabled": {"type": "boolean"}
                    }}
            },
            "auth_kind": {"type": "string", "enum": ["inherit", "none", "basic", "bearer", "jwt_bearer", "digest", "oauth1", "oauth2", "hawk", "aws_signature", "ntlm", "api_key", "akamai_edgegrid", "asap"]},
            "auth_fields": {"type": "object", "additionalProperties": {"type": "string"}},
            "overwrite": {"type": "boolean"},
            "execute": {"type": "boolean"}
        }
    });
    fluxdb_core::ToolDescriptor {
        id: "http.page_request".into(),
        version: 1,
        description: "操作桌面 HTTP 面板：打开或选中已保存请求、切换可见环境、填写路径/查询参数、请求头、正文与鉴权，并点击发送；execute=false 只预填不发送。环境会切换界面当前选择并持久化。提供的参数按名称合并，正文与表单字段为指定替换，保留已保存的其他配置。目标标签有未保存修改时默认拒绝，只有用户明确要求覆盖才传 overwrite=true。支持脚本、WebSocket 或本地文件上传的请求不支持。结果只返回状态/耗时/大小摘要，响应正文留在面板，不返回凭据。".into(),
        risk: fluxdb_core::ToolRisk::Write,
        input_schema_json: schema.to_string(),
    }
}

/// 装配 HTTP 面板动作工具；`requires_active_turn` 区分内部会话与外部 MCP 调用。
pub fn add_ai_http_page_tool(
    catalog: &mut ToolCatalog,
    storage: &fluxdb_storage::FileStorage,
    actions: Arc<dyn UiActionSink>,
    requires_active_turn: bool,
) -> fluxdb_core::Result<()> {
    catalog.add_tool_with_shape_and_effect(
        Box::new(AiHttpPageTool {
            descriptor: ai_http_page_tool_descriptor(),
            storage: storage.clone(),
            actions,
            requires_active_turn,
        }),
        ToolOutputShape::Opaque,
        Some(EffectClass::LocalUiMutation),
    )?;
    Ok(())
}

#[cfg(test)]
mod ai_http_page_tests {
    use super::*;

    #[derive(Default)]
    struct TestSink {
        actions: Mutex<Vec<UiAction>>,
    }

    impl UiActionSink for TestSink {
        fn submit(&self, action: UiAction) -> Result<(), UiActionError> {
            self.actions.lock().expect("actions").push(action);
            Ok(())
        }
    }

    fn temp_storage(label: &str) -> (std::path::PathBuf, fluxdb_storage::FileStorage) {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-ai-http-page-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let storage = fluxdb_storage::FileStorage::new(&dir);
        (dir, storage)
    }

    fn saved_request(id: &str, method: &str, url: &str) -> fluxdb_core::SavedHttpRequest {
        fluxdb_core::SavedHttpRequest {
            id: id.into(),
            name: id.into(),
            kind: String::new(),
            method: method.into(),
            url: url.into(),
            host_override: None,
            headers: String::new(),
            body: String::new(),
            body_kind: "raw".into(),
            body_language: "json".into(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: None,
            collection: String::new(),
            folder_id: None,
            sort_order: 0,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: String::new(),
            post_response_source: String::new(),
            auth_kind: "none".into(),
            auth_fields: Default::default(),
            transport: Default::default(),
        }
    }

    fn context(cancel: fluxdb_core::CancelFlag) -> fluxdb_core::ToolExecutionContext {
        fluxdb_core::ToolExecutionContext {
            automatic_approval: false,
            bounded_write: false,
            session_id: "session".into(),
            turn_id: "turn".into(),
            iteration: 1,
            call_id: "call".into(),
            cancel,
            progress: None,
        }
    }

    #[test]
    fn page_tool_validates_and_forwards_structured_args() {
        let (dir, storage) = temp_storage("schema");
        let mut settings = fluxdb_core::Settings::default();
        settings.http_environments.push(fluxdb_core::HttpEnvironment {
            id: "qa".into(),
            name: "测试".into(),
            base_url: "https://qa.example.com".into(),
            variables: Vec::new(),
        });
        storage.save_settings(&settings).expect("save settings");
        storage
            .save_http_saved_request(&saved_request("r1", "GET", "/users/:id"))
            .expect("save request");
        let sink = Arc::new(TestSink::default());
        let mut catalog = ToolCatalog::new(Vec::new());
        add_ai_http_page_tool(&mut catalog, &storage, sink.clone(), true).expect("add");
        let args = r#"{
            "request_id":"r1",
            "environment":"qa",
            "path_params":[{"name":"id","value":"42"}],
            "query_params":[{"name":"q","value":"x"}],
            "headers":[{"name":"X-Test","value":"1"}],
            "body_kind":"raw",
            "body_language":"json",
            "body":"{\"a\":1}",
            "auth_kind":"bearer",
            "auth_fields":{"token":"secret"},
            "overwrite":true,
            "execute":false
        }"#;
        catalog.prepare("http.page_request", args).expect("schema");
        let tool = catalog.executable("http.page_request").expect("tool");
        assert_eq!(
            tool.effective_risk(r#"{"request_id":"r1"}"#),
            fluxdb_core::ToolRisk::Read
        );
        let args_clone = args.to_string();
        let cancel = fluxdb_core::CancelFlag::new();
        let task = std::thread::spawn(move || {
            let tool = catalog.executable("http.page_request").expect("tool");
            let _ = crate::ai_executor::block_on(tool.execute(context(cancel), args_clone));
        });
        let action = loop {
            let mut actions = sink.actions.lock().expect("actions");
            if !actions.is_empty() {
                break actions.remove(0);
            }
            drop(actions);
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let UiAction::HttpPage(request) = action else {
            panic!("expected http page action");
        };
        assert_eq!(request.environment_id.as_deref(), Some("qa"));
        assert_eq!(request.path_params, vec![("id".into(), "42".into())]);
        assert_eq!(request.auth_kind, Some(HttpAuthKind::Bearer));
        assert_eq!(
            request.auth_fields.get("token").map(String::as_str),
            Some("secret")
        );
        request.complete(Ok(serde_json::json!({"status":"prefilled"})));
        task.join().expect("join");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn page_tool_rejects_unsupported_requests_and_unknown_auth_fields() {
        let (dir, storage) = temp_storage("validate");
        let mut scripted = saved_request("scripted", "GET", "/x");
        scripted.pre_request_source = "console.log(1)".into();
        storage
            .save_http_saved_request(&scripted)
            .expect("save scripted");
        let mut websocket = saved_request("ws", "GET", "/ws");
        websocket.kind = "websocket".into();
        storage.save_http_saved_request(&websocket).expect("save ws");
        storage
            .save_http_saved_request(&saved_request("plain", "GET", "/x"))
            .expect("save plain");
        let sink = Arc::new(TestSink::default());
        let mut catalog = ToolCatalog::new(Vec::new());
        add_ai_http_page_tool(&mut catalog, &storage, sink, true).expect("add");
        let tool = catalog.executable("http.page_request").expect("tool");
        let run = |args: &str| {
            let cancel = fluxdb_core::CancelFlag::new();
            crate::ai_executor::block_on(tool.execute(context(cancel), args.into()))
                .expect("receipt")
                .expect("tool ok")
        };
        let result = run(r#"{"request_id":"scripted"}"#);
        assert_eq!(result.error_code.as_deref(), Some("scripts_unsupported"));
        let result = run(r#"{"request_id":"ws"}"#);
        assert_eq!(
            result.error_code.as_deref(),
            Some("unsupported_request_kind")
        );
        let result = run(
            r#"{"request_id":"plain","auth_kind":"bearer","auth_fields":{"password":"x"}}"#,
        );
        assert_eq!(result.error_code.as_deref(), Some("http_page_invalid"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn page_tool_cancel_while_waiting_returns_cancelled() {
        let (dir, storage) = temp_storage("cancel");
        storage
            .save_http_saved_request(&saved_request("r1", "GET", "/x"))
            .expect("save request");
        let sink = Arc::new(TestSink::default());
        let mut catalog = ToolCatalog::new(Vec::new());
        add_ai_http_page_tool(&mut catalog, &storage, sink.clone(), true).expect("add");
        let tool = catalog.executable("http.page_request").expect("tool");
        let cancel = fluxdb_core::CancelFlag::new();
        cancel.request();
        let receipt = crate::ai_executor::block_on(
            tool.execute(context(cancel), r#"{"request_id":"r1"}"#.into()),
        )
        .expect("receipt")
        .expect("tool ok");
        assert_eq!(receipt.status, fluxdb_core::ToolReceiptStatus::Cancelled);
        assert_eq!(receipt.error_code.as_deref(), Some("http_page_cancelled"));
        assert!(sink.actions.lock().expect("actions").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
