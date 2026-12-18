// HTTP 工具：http.search_requests / http.describe_request / http.send_request /
// http.create_request。
//
// 内部 Agent 与 MCP 共用这组工具与 `http_runner` 的执行/脱敏逻辑；搜索/描述/发送
// 只操作已保存请求，不执行脚本、不接受任意 URL、不读取本地文件。创建工具可自动
// 按路径建文件夹并写入加密保存的鉴权字段，但返回值与调用历史不保留凭据明文。
// 发送的写方法由 `effective_risk` 动态判定为 Write，走审批/策略流程。

struct AiHttpTool {
    descriptor: fluxdb_core::ToolDescriptor,
    storage: fluxdb_storage::FileStorage,
    scope: HttpToolScope,
}

impl AiHttpTool {
    fn load_store(&self) -> std::result::Result<HttpStoreData, HttpRunError> {
        HttpStoreData::load(&self.storage)
            .map_err(|_| HttpRunError::internal("storage_unavailable", "读取 HTTP 请求配置失败"))
    }

    fn with_request(
        &self,
        arguments_json: &str,
    ) -> std::result::Result<(HttpStoreData, fluxdb_core::SavedHttpRequest), HttpRunError> {
        let request_id = http_tool_request_id(arguments_json)?;
        let data = self.load_store()?;
        let saved = data
            .requests
            .iter()
            .find(|saved| saved.id == request_id)
            .cloned()
            .ok_or_else(|| HttpRunError::internal("request_not_found", "找不到已保存的 HTTP 请求"))?;
        Ok((data, saved))
    }
}

impl HttpRunError {
    fn internal(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fluxdb_core::AiTool for AiHttpTool {
    fn descriptor(&self) -> &fluxdb_core::ToolDescriptor {
        &self.descriptor
    }

    fn effective_risk(&self, arguments_json: &str) -> fluxdb_core::ToolRisk {
        if self.descriptor.id != "http.send_request" {
            return self.descriptor.risk;
        }
        // 按目标请求的方法判定：只有明确只读方法降为 Read，其余（含解析失败、
        // 请求不存在）保持 Write，避免失败时被误判为只读。
        let Ok(request_id) = http_tool_request_id(arguments_json) else {
            return fluxdb_core::ToolRisk::Write;
        };
        let Ok(data) = self.load_store() else {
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

    fn execute(
        &self,
        ctx: fluxdb_core::ToolExecutionContext,
        arguments_json: String,
    ) -> fluxdb_core::AiFuture<'_, fluxdb_core::ToolReceipt> {
        Box::pin(async move {
            let started_at_ms = ai_chat_now();
            let result = (|| -> std::result::Result<serde_json::Value, HttpRunError> {
                if ctx.cancel.is_cancelled() {
                    return Err(HttpRunError::internal("cancelled", "HTTP 工具调用已取消"));
                }
                match self.descriptor.id.as_str() {
                    "http.search_requests" => {
                        let args: serde_json::Value =
                            serde_json::from_str(&arguments_json).map_err(|_| {
                                HttpRunError::internal("invalid_arguments", "请求参数不是合法 JSON")
                            })?;
                        let query = args.get("query").and_then(|value| value.as_str()).unwrap_or("");
                        let limit = args
                            .get("limit")
                            .and_then(|value| value.as_u64())
                            .unwrap_or(20) as usize;
                        let data = self.load_store()?;
                        Ok(http_tool_search_requests(&data, &self.scope, query, limit))
                    }
                    "http.describe_request" => {
                        let (data, saved) = self.with_request(&arguments_json)?;
                        let environment = http_tool_environment_arg(&arguments_json)?;
                        http_tool_describe_request(
                            &saved,
                            &data,
                            &self.scope,
                            environment.as_deref(),
                        )
                    }
                    "http.send_request" => {
                        let (data, saved) = self.with_request(&arguments_json)?;
                        let environment = http_tool_environment_arg(&arguments_json)?;
                        http_tool_send_request(
                            &saved,
                            &data,
                            &self.scope,
                            environment.as_deref(),
                            &ctx.cancel,
                        )
                    }
                    "http.create_request" => {
                        http_tool_create_request(&self.storage, &arguments_json)
                    }
                    _ => Err(HttpRunError::internal("unknown_tool", "未知 HTTP 工具")),
                }
            })();
            let (status, result_json, error_code) = match result {
                Ok(value) => (
                    fluxdb_core::ToolReceiptStatus::Succeeded,
                    value.to_string(),
                    None,
                ),
                Err(error) => {
                    let cancelled = error.code == "cancelled" || ctx.cancel.is_cancelled();
                    (
                        if cancelled {
                            fluxdb_core::ToolReceiptStatus::Cancelled
                        } else {
                            fluxdb_core::ToolReceiptStatus::Failed
                        },
                        serde_json::json!({"error": error.message, "code": error.code}).to_string(),
                        Some(if cancelled { "cancelled".to_string() } else { error.code.to_string() }),
                    )
                }
            };
            Ok(fluxdb_core::ToolReceipt {
                call_id: ctx.call_id,
                tool_id: self.descriptor.id.clone(),
                status,
                result_json,
                error_code,
                affected_rows: None,
                started_at_ms,
                finished_at_ms: ai_chat_now(),
            })
        })
    }
}

/// HTTP 工具描述集；内部 Agent、MCP 可见性投影与注册共用同一份。
pub fn ai_http_tool_specs() -> Vec<(
    &'static str,
    &'static str,
    serde_json::Value,
    fluxdb_core::ToolRisk,
)> {
    vec![
        (
            "http.search_requests",
            "Search saved FluxDB HTTP/API requests visible to this scope by name, method, redacted URL, folder or id; returns metadata only plus available environment metadata (id, name, active flag, redacted base URL), never header values, bodies, environment variable values or credentials.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "maxLength": 200, "description": "Optional keyword; empty lists available requests"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50}
                },
                "additionalProperties": false
            }),
            fluxdb_core::ToolRisk::Read,
        ),
        (
            "http.describe_request",
            "Describe one saved FluxDB HTTP request by request_id: method, redacted URL, folder, body/auth kinds, effective environment and whether it can be sent; does not return secret values, header values or bodies. Call http.search_requests first to find request_id. Optional environment (id or unique name) previews a per-call override without changing the desktop selection.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "environment": {"type": "string", "minLength": 1, "maxLength": 128, "description": "Optional environment id or unique name for this call only; does not change the desktop selection"}
                },
                "required": ["request_id"],
                "additionalProperties": false
            }),
            fluxdb_core::ToolRisk::Read,
        ),
        (
            "http.send_request",
            "Send one saved FluxDB HTTP request by request_id using its saved environment, folder settings, auth, cookies and transport settings. Optional environment (id or unique name) overrides the saved/active environment for this call only without changing the desktop selection; call http.search_requests to see available environments. Read methods (GET/HEAD/OPTIONS) are read-risk; other methods are write-risk and require approval where configured. Returns status, redacted headers and a bounded body preview. Scripts, WebSockets and file uploads are unsupported.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "request_id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "environment": {"type": "string", "minLength": 1, "maxLength": 128, "description": "Optional environment id or unique name for this call only; does not change the desktop selection"}
                },
                "required": ["request_id"],
                "additionalProperties": false
            }),
            fluxdb_core::ToolRisk::Write,
        ),
        (
            "http.create_request",
            "Create and save one HTTP request in FluxDB's HTTP workspace (write-risk). Accepts method, URL (absolute, environment-relative path, or {{variable}} template), headers, raw or form body, path params, environment, and auth fields (credentials are stored only in encrypted request storage and never returned). folder accepts an existing folder id or a slash-separated path; missing folders are created automatically; omit for the collection root. Supports auth_kind inherit/none/basic/bearer/jwt_bearer/digest/oauth1/oauth2/hawk/aws_signature/ntlm/api_key/akamai_edgegrid/asap with auth_fields keys from FluxDB auth settings (e.g. basic username/password; bearer token; api_key key_name/key_value/add_to; aws_signature access_key/secret_key/region/service/session_token). Scripts, WebSockets, binary bodies and local file uploads are unsupported. Returns only redacted metadata and request_id.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "minLength": 1, "maxLength": 200},
                    "method": {"type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]},
                    "url": {"type": "string", "minLength": 1, "maxLength": 8192, "description": "Absolute URL, environment-relative path, or template using {{variables}}"},
                    "folder": {"type": "string", "minLength": 1, "maxLength": 512, "description": "Existing folder id or slash-separated path such as Parent/Child; missing folders are auto-created; omit for collection root"},
                    "host_override": {"type": "string", "maxLength": 512},
                    "headers": {
                        "type": "array",
                        "maxItems": 100,
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "minLength": 1, "maxLength": 256},
                                "value": {"type": "string", "maxLength": 8192},
                                "description": {"type": "string", "maxLength": 500}
                            },
                            "required": ["name", "value"],
                            "additionalProperties": false
                        }
                    },
                    "body_kind": {"type": "string", "enum": ["none", "raw", "urlencoded", "form_data"], "description": "Defaults to raw when body is provided, otherwise none"},
                    "body_language": {"type": "string", "enum": ["json", "text", "xml", "html", "javascript"]},
                    "body": {"type": "string", "maxLength": 65536, "description": "Raw body when body_kind is raw"},
                    "body_fields": {
                        "type": "array",
                        "maxItems": 200,
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "minLength": 1, "maxLength": 256},
                                "value": {"type": "string", "maxLength": 8192},
                                "enabled": {"type": "boolean"},
                                "description": {"type": "string", "maxLength": 500}
                            },
                            "required": ["name", "value"],
                            "additionalProperties": false
                        }
                    },
                    "path_params": {
                        "type": "array",
                        "maxItems": 50,
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "minLength": 1, "maxLength": 128},
                                "value": {"type": "string", "maxLength": 4096},
                                "description": {"type": "string", "maxLength": 500}
                            },
                            "required": ["name", "value"],
                            "additionalProperties": false
                        }
                    },
                    "environment": {"type": "string", "minLength": 1, "maxLength": 128, "description": "Optional environment id or unique name to bind to the saved request; omit to follow the active environment"},
                    "auth_kind": {"type": "string", "enum": ["inherit", "none", "basic", "bearer", "jwt_bearer", "digest", "oauth1", "oauth2", "hawk", "aws_signature", "ntlm", "api_key", "akamai_edgegrid", "asap"]},
                    "auth_fields": {"type": "object", "additionalProperties": {"type": "string"}, "description": "String values keyed by the selected auth_kind's FluxDB auth field keys"}
                },
                "required": ["name", "method", "url"],
                "additionalProperties": false
            }),
            fluxdb_core::ToolRisk::Write,
        ),
    ]
}

/// 装配 HTTP 已保存请求工具；同一 `scope` 决定可见请求与可写文件夹策略。
pub fn add_ai_http_tools(
    catalog: &mut ToolCatalog,
    storage: &fluxdb_storage::FileStorage,
    scope: HttpToolScope,
) -> fluxdb_core::Result<()> {
    for (id, description, input_schema, risk) in ai_http_tool_specs() {
        catalog.add_tool_with_shape(
            Box::new(AiHttpTool {
                descriptor: fluxdb_core::ToolDescriptor {
                    id: id.into(),
                    description: description.into(),
                    version: 1,
                    risk,
                    input_schema_json: input_schema.to_string(),
                },
                storage: storage.clone(),
                scope: scope.clone(),
            }),
            ToolOutputShape::Opaque,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod ai_http_tools_tests {
    use super::*;

    fn temp_storage(label: &str) -> (std::path::PathBuf, fluxdb_storage::FileStorage) {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-ai-http-tools-{label}-{}-{}",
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
            body_kind: "none".into(),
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

    fn context() -> fluxdb_core::ToolExecutionContext {
        fluxdb_core::ToolExecutionContext {
            automatic_approval: false,
            bounded_write: false,
            session_id: "session".into(),
            turn_id: "turn".into(),
            iteration: 1,
            call_id: "call".into(),
            cancel: fluxdb_core::CancelFlag::new(),
            progress: None,
        }
    }

    #[test]
    fn send_tool_effective_risk_follows_saved_method_and_hides_missing() {
        let (dir, storage) = temp_storage("risk");
        let mut get = saved_request("get-1", "GET", "https://example.com");
        storage.save_http_saved_request(&get).expect("save");
        get.method = "POST".into();
        get.id = "post-1".into();
        storage
            .save_http_saved_request(&get)
            .expect("save post");
        let mut catalog = ToolCatalog::new(Vec::new());
        add_ai_http_tools(&mut catalog, &storage, HttpToolScope::unrestricted()).expect("add");
        let send = catalog.executable("http.send_request").expect("send tool");
        assert_eq!(
            send.effective_risk(r#"{"request_id":"get-1"}"#),
            fluxdb_core::ToolRisk::Read
        );
        assert_eq!(
            send.effective_risk(r#"{"request_id":"post-1"}"#),
            fluxdb_core::ToolRisk::Write
        );
        assert_eq!(
            send.effective_risk(r#"{"request_id":"missing"}"#),
            fluxdb_core::ToolRisk::Write
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn describe_tool_accepts_environment_override_without_persisting_selection() {
        let (dir, storage) = temp_storage("env");
        let mut settings = fluxdb_core::Settings {
            http_active_environment_id: Some("dev".into()),
            ..Default::default()
        };
        for (id, name, base_url, token) in [
            ("dev", "开发", "https://dev.example.com", "dev-secret"),
            ("qa", "测试", "https://qa.example.com", "qa-secret"),
        ] {
            settings.http_environments.push(fluxdb_core::HttpEnvironment {
                id: id.into(),
                name: name.into(),
                base_url: base_url.into(),
                variables: vec![fluxdb_core::HttpEnvironmentVariable {
                    name: "token".into(),
                    value: token.into(),
                }],
            });
        }
        storage.save_settings(&settings).expect("save settings");
        let mut saved = saved_request("r", "GET", "/ping?token={{token}}");
        saved.environment_id = Some("dev".into());
        storage.save_http_saved_request(&saved).expect("save request");

        let mut catalog = ToolCatalog::new(Vec::new());
        add_ai_http_tools(&mut catalog, &storage, HttpToolScope::unrestricted()).expect("add");
        let args = r#"{"request_id":"r","environment":"qa"}"#;
        catalog
            .prepare("http.describe_request", args)
            .expect("schema accepts environment");
        catalog
            .prepare(
                "http.send_request",
                r#"{"request_id":"r","environment":"测试"}"#,
            )
            .expect("send schema accepts environment");
        let describe = catalog
            .executable("http.describe_request")
            .expect("describe tool");
        let receipt = crate::ai_executor::block_on(describe.execute(context(), args.into()))
            .expect("execute")
            .expect("receipt");
        assert_eq!(receipt.status, fluxdb_core::ToolReceiptStatus::Succeeded);
        assert!(receipt.result_json.contains("\"effective_environment_id\":\"qa\""));
        assert!(!receipt.result_json.contains("qa-secret"));
        assert!(!receipt.result_json.contains("dev-secret"));

        let missing = crate::ai_executor::block_on(describe.execute(
            context(),
            r#"{"request_id":"r","environment":"prod"}"#.into(),
        ))
        .expect("execute")
        .expect("receipt");
        assert_eq!(missing.status, fluxdb_core::ToolReceiptStatus::Failed);
        assert_eq!(missing.error_code.as_deref(), Some("environment_not_found"));

        let reloaded = storage.load_settings().expect("reload settings");
        assert_eq!(reloaded.http_active_environment_id.as_deref(), Some("dev"));
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn create_tool_accepts_schema_and_never_returns_credentials() {
        let (dir, storage) = temp_storage("create");
        let mut catalog = ToolCatalog::new(Vec::new());
        add_ai_http_tools(&mut catalog, &storage, HttpToolScope::unrestricted()).expect("add");
        let args = serde_json::json!({
            "name": "Login",
            "method": "POST",
            "url": "https://example.com/login",
            "folder": "Team/Auth",
            "headers": [{"name": "Authorization", "value": "Bearer header-secret"}],
            "body_kind": "raw",
            "body": "{\"password\":\"body-secret\"}",
            "auth_kind": "bearer",
            "auth_fields": {"token": "auth-secret"}
        })
        .to_string();
        catalog
            .prepare("http.create_request", &args)
            .expect("schema accepts create args");
        let tool = catalog
            .executable("http.create_request")
            .expect("create tool");
        assert_eq!(
            tool.effective_risk(&args),
            fluxdb_core::ToolRisk::Write
        );
        let receipt = crate::ai_executor::block_on(tool.execute(context(), args))
            .expect("execute")
            .expect("receipt");
        assert_eq!(receipt.status, fluxdb_core::ToolReceiptStatus::Succeeded);
        for secret in ["header-secret", "body-secret", "auth-secret"] {
            assert!(!receipt.result_json.contains(secret), "leaked {secret}");
        }
        assert!(receipt.result_json.contains("Team/Auth"));
        let stored = storage.load_http_saved_requests().expect("stored");
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored[0].auth_fields.get("token").map(String::as_str),
            Some("auth-secret")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

}
