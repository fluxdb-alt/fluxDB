// 已保存 HTTP 请求创建：内部 Agent 与 MCP 的 `http.create_request` 共用。
//
// 只创建 FluxDB HTTP 工作台的已保存请求：参数经校验后按既有加密存储落盘，
// 可按 `/` 分隔路径自动创建缺失文件夹。请求头、正文与鉴权字段可能含凭据，
// 只写入加密记录，不出现在返回值、错误文本或日志中；不支持脚本与本地文件上传。

const HTTP_CREATE_MAX_HEADERS: usize = 100;
const HTTP_CREATE_MAX_BODY_FIELDS: usize = 200;
const HTTP_CREATE_MAX_PATH_PARAMS: usize = 50;
const HTTP_CREATE_MAX_BODY_CHARS: usize = 65_536;

fn http_create_opt_string(
    args: &serde_json::Value,
    key: &str,
    max_chars: usize,
) -> std::result::Result<Option<String>, HttpRunError> {
    match args.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(text)) => {
            if text.chars().count() > max_chars {
                return Err(HttpRunError::new(
                    "invalid_arguments",
                    format!("{key} 超过最大长度 {max_chars}"),
                ));
            }
            Ok(Some(text.clone()))
        }
        Some(_) => Err(HttpRunError::new(
            "invalid_arguments",
            format!("{key} 必须是字符串"),
        )),
    }
}

fn http_create_required_string(
    args: &serde_json::Value,
    key: &str,
    max_chars: usize,
) -> std::result::Result<String, HttpRunError> {
    let Some(text) = http_create_opt_string(args, key, max_chars)? else {
        return Err(HttpRunError::new(
            "invalid_arguments",
            format!("缺少 {key}"),
        ));
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(HttpRunError::new(
            "invalid_arguments",
            format!("{key} 不能为空"),
        ));
    }
    Ok(trimmed.to_string())
}

fn http_create_opt_trimmed_string(
    args: &serde_json::Value,
    key: &str,
    max_chars: usize,
) -> std::result::Result<Option<String>, HttpRunError> {
    Ok(http_create_opt_string(args, key, max_chars)?
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty()))
}

fn http_create_new_id(prefix: &str, exists: impl Fn(&str) -> bool) -> String {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    loop {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("{prefix}-{nanos}-{sequence}");
        if !exists(&id) {
            return id;
        }
    }
}

fn http_create_parse_headers(
    args: &serde_json::Value,
) -> std::result::Result<String, HttpRunError> {
    let Some(value) = args.get("headers").filter(|value| !value.is_null()) else {
        return Ok(String::new());
    };
    let items = value.as_array().ok_or_else(|| {
        HttpRunError::new("invalid_arguments", "headers 必须是数组")
    })?;
    if items.len() > HTTP_CREATE_MAX_HEADERS {
        return Err(HttpRunError::new(
            "invalid_arguments",
            format!("headers 最多 {HTTP_CREATE_MAX_HEADERS} 项"),
        ));
    }
    let mut lines = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object().ok_or_else(|| {
            HttpRunError::new("invalid_arguments", "headers 每项必须是对象")
        })?;
        let name = object
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| HttpRunError::new("invalid_header", "请求头名称不能为空"))?;
        if name.chars().count() > 256
            || !name.bytes().all(|byte| {
                byte.is_ascii()
                    && !byte.is_ascii_control()
                    && !byte.is_ascii_whitespace()
                    && byte != b':'
            })
        {
            return Err(HttpRunError::new("invalid_header", "请求头名称无效"));
        }
        let value = object
            .get("value")
            .and_then(|value| value.as_str())
            .ok_or_else(|| HttpRunError::new("invalid_header", "请求头 value 必须是字符串"))?;
        if value.chars().count() > 8192 || value.contains(['\r', '\n']) {
            return Err(HttpRunError::new(
                "invalid_header",
                format!("请求头 {name} 的值无效或过长"),
            ));
        }
        lines.push(format!("{name}: {}", value.trim()));
    }
    Ok(lines.join("\n"))
}

fn http_create_parse_body_fields(
    args: &serde_json::Value,
) -> std::result::Result<Vec<fluxdb_core::HttpBodyField>, HttpRunError> {
    let Some(value) = args.get("body_fields").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let items = value.as_array().ok_or_else(|| {
        HttpRunError::new("invalid_arguments", "body_fields 必须是数组")
    })?;
    if items.len() > HTTP_CREATE_MAX_BODY_FIELDS {
        return Err(HttpRunError::new(
            "invalid_arguments",
            format!("body_fields 最多 {HTTP_CREATE_MAX_BODY_FIELDS} 项"),
        ));
    }
    let mut fields = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object().ok_or_else(|| {
            HttpRunError::new("invalid_arguments", "body_fields 每项必须是对象")
        })?;
        let name = object
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| HttpRunError::new("invalid_body_field", "表单字段名称不能为空"))?;
        if name.chars().count() > 256 {
            return Err(HttpRunError::new("invalid_body_field", "表单字段名称过长"));
        }
        if object.get("is_file").and_then(|value| value.as_bool()) == Some(true) {
            return Err(HttpRunError::new(
                "file_body_unsupported",
                "工具不支持创建本地文件上传字段",
            ));
        }
        let value = object
            .get("value")
            .and_then(|value| value.as_str())
            .ok_or_else(|| HttpRunError::new("invalid_body_field", "表单字段 value 必须是字符串"))?;
        if value.chars().count() > 8192 {
            return Err(HttpRunError::new("invalid_body_field", "表单字段 value 过长"));
        }
        let enabled = match object.get("enabled") {
            None | Some(serde_json::Value::Null) => true,
            Some(serde_json::Value::Bool(enabled)) => *enabled,
            Some(_) => {
                return Err(HttpRunError::new(
                    "invalid_body_field",
                    "表单字段 enabled 必须是布尔值",
                ));
            }
        };
        let description = object
            .get("description")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if description.chars().count() > 500 {
            return Err(HttpRunError::new("invalid_body_field", "表单字段说明过长"));
        }
        fields.push(fluxdb_core::HttpBodyField {
            name: name.to_string(),
            value: value.to_string(),
            enabled,
            is_file: false,
            description,
        });
    }
    Ok(fields)
}

fn http_create_parse_path_params(
    args: &serde_json::Value,
) -> std::result::Result<Vec<fluxdb_core::HttpPathParam>, HttpRunError> {
    let Some(value) = args.get("path_params").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let items = value.as_array().ok_or_else(|| {
        HttpRunError::new("invalid_arguments", "path_params 必须是数组")
    })?;
    if items.len() > HTTP_CREATE_MAX_PATH_PARAMS {
        return Err(HttpRunError::new(
            "invalid_arguments",
            format!("path_params 最多 {HTTP_CREATE_MAX_PATH_PARAMS} 项"),
        ));
    }
    let mut params = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object().ok_or_else(|| {
            HttpRunError::new("invalid_arguments", "path_params 每项必须是对象")
        })?;
        let name = object
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| HttpRunError::new("invalid_path_param", "路径参数名称不能为空"))?;
        if name.chars().count() > 128 {
            return Err(HttpRunError::new("invalid_path_param", "路径参数名称过长"));
        }
        let value = object
            .get("value")
            .and_then(|value| value.as_str())
            .ok_or_else(|| HttpRunError::new("invalid_path_param", "路径参数 value 必须是字符串"))?;
        if value.chars().count() > 4096 {
            return Err(HttpRunError::new("invalid_path_param", "路径参数 value 过长"));
        }
        let description = object
            .get("description")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if description.chars().count() > 500 {
            return Err(HttpRunError::new("invalid_path_param", "路径参数说明过长"));
        }
        params.push(fluxdb_core::HttpPathParam {
            name: name.to_string(),
            value: value.to_string(),
            description,
        });
    }
    Ok(params)
}

fn http_create_parse_auth(
    args: &serde_json::Value,
) -> std::result::Result<(HttpAuthKind, BTreeMap<String, String>), HttpRunError> {
    let kind = match http_create_opt_trimmed_string(args, "auth_kind", 64)? {
        None => HttpAuthKind::Inherit,
        Some(value) => http_auth_kinds()
            .iter()
            .find(|(kind, _)| kind.as_str() == value)
            .map(|(kind, _)| *kind)
            .ok_or_else(|| HttpRunError::new("invalid_auth_kind", "未知的鉴权类型"))?,
    };
    let Some(value) = args.get("auth_fields").filter(|value| !value.is_null()) else {
        return Ok((kind, BTreeMap::new()));
    };
    let object = value.as_object().ok_or_else(|| {
        HttpRunError::new("invalid_arguments", "auth_fields 必须是对象")
    })?;
    if object.len() > 64 {
        return Err(HttpRunError::new(
            "invalid_arguments",
            "auth_fields 字段过多",
        ));
    }
    if !object.is_empty() && matches!(kind, HttpAuthKind::Inherit | HttpAuthKind::None) {
        return Err(HttpRunError::new(
            "invalid_auth_fields",
            "inherit/none 鉴权类型不接受 auth_fields",
        ));
    }
    let specs = http_auth_field_specs(kind);
    let mut fields = BTreeMap::new();
    for (key, value) in object {
        if key.chars().count() > 128
            || !specs.iter().any(|spec| spec.key == key.as_str())
        {
            return Err(HttpRunError::new(
                "invalid_auth_fields",
                format!("鉴权字段 {key} 不适用于当前 auth_kind"),
            ));
        }
        let value = value.as_str().ok_or_else(|| {
            HttpRunError::new("invalid_auth_fields", "auth_fields 的值必须是字符串")
        })?;
        if value.chars().count() > 65_536 {
            return Err(HttpRunError::new(
                "invalid_auth_fields",
                format!("鉴权字段 {key} 过长"),
            ));
        }
        fields.insert(key.clone(), value.to_string());
    }
    Ok((kind, fields))
}

fn http_create_parse_folder_selector(
    args: &serde_json::Value,
) -> std::result::Result<Option<String>, HttpRunError> {
    let Some(selector) = http_create_opt_trimmed_string(args, "folder", 512)? else {
        return Ok(None);
    };
    if selector.chars().any(char::is_control) {
        return Err(HttpRunError::new("invalid_folder", "文件夹名称包含控制字符"));
    }
    for segment in selector
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
    {
        if segment.chars().count() > 128 {
            return Err(HttpRunError::new("invalid_folder", "文件夹名称过长"));
        }
    }
    Ok(Some(selector))
}

fn http_create_ensure_folder_path(
    storage: &fluxdb_storage::FileStorage,
    folders: &mut Vec<fluxdb_core::HttpFolder>,
    selector: &str,
    created: &mut Vec<fluxdb_core::HttpFolder>,
) -> std::result::Result<Option<String>, HttpRunError> {
    if let Some(existing) = folders.iter().find(|folder| folder.id == selector) {
        return Ok(Some(existing.id.clone()));
    }
    let mut parent: Option<String> = None;
    for part in selector
        .split('/')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let existing = folders
            .iter()
            .find(|folder| folder.parent_id == parent && folder.name == part)
            .map(|folder| folder.id.clone());
        let next = match existing {
            Some(id) => id,
            None => {
                let id = http_create_new_id("http-folder", |id| {
                    folders.iter().any(|folder| folder.id == id)
                });
                let sort_order = folders
                    .iter()
                    .filter(|folder| folder.parent_id == parent)
                    .map(|folder| folder.sort_order + 1)
                    .max()
                    .unwrap_or(0);
                let folder = fluxdb_core::HttpFolder {
                    id,
                    parent_id: parent.clone(),
                    name: part.to_string(),
                    sort_order,
                };
                storage.save_http_folder(&folder).map_err(|error| {
                    tracing::warn!(error = %error, "保存自动创建的 HTTP 文件夹失败");
                    HttpRunError::new("storage_unavailable", "保存 HTTP 文件夹失败")
                })?;
                let id = folder.id.clone();
                folders.push(folder.clone());
                created.push(folder);
                id
            }
        };
        parent = Some(next);
    }
    Ok(parent)
}

fn http_create_rollback_folders(
    storage: &fluxdb_storage::FileStorage,
    created: &[fluxdb_core::HttpFolder],
) {
    for folder in created.iter().rev() {
        if let Err(error) = storage.delete_http_folder(&folder.id) {
            tracing::warn!(error = %error, folder_id = %folder.id, "回滚自动创建的 HTTP 文件夹失败");
        }
    }
}

/// 创建一条已保存 HTTP 请求并返回脱敏元数据。
pub fn http_tool_create_request(
    storage: &fluxdb_storage::FileStorage,
    arguments_json: &str,
) -> std::result::Result<serde_json::Value, HttpRunError> {
    let args: serde_json::Value = serde_json::from_str(arguments_json)
        .map_err(|_| HttpRunError::new("invalid_arguments", "请求参数不是合法 JSON"))?;
    if !args.is_object() {
        return Err(HttpRunError::new("invalid_arguments", "请求参数必须是对象"));
    }

    let name = http_create_required_string(&args, "name", 200)?;
    if name.chars().any(char::is_control) {
        return Err(HttpRunError::new("invalid_arguments", "name 包含控制字符"));
    }
    let method = HttpMethod::parse(&http_create_required_string(&args, "method", 16)?)
        .ok_or_else(|| HttpRunError::new("invalid_request_method", "HTTP 方法无效"))?;
    let url = http_create_required_string(&args, "url", 8192)?;
    if url.chars().any(char::is_control) {
        return Err(HttpRunError::new("invalid_url", "URL 包含控制字符"));
    }
    let host_override = http_create_opt_trimmed_string(&args, "host_override", 512)?;
    if host_override
        .as_deref()
        .is_some_and(|host| host.chars().any(char::is_control))
    {
        return Err(HttpRunError::new(
            "invalid_host_override",
            "host_override 包含控制字符",
        ));
    }
    let headers = http_create_parse_headers(&args)?;

    let body_raw = http_create_opt_string(&args, "body", HTTP_CREATE_MAX_BODY_CHARS)?;
    let body_kind_arg = http_create_opt_string(&args, "body_kind", 32)?;
    let body_kind = match body_kind_arg.as_deref().map(str::trim) {
        None => {
            if body_raw.as_deref().is_some_and(|body| !body.is_empty()) {
                "raw"
            } else {
                "none"
            }
        }
        Some("none") => "none",
        Some("raw") => "raw",
        Some("urlencoded") => "urlencoded",
        Some("form_data") => "form_data",
        Some("binary") => {
            return Err(HttpRunError::new(
                "file_body_unsupported",
                "工具不支持创建二进制文件正文请求",
            ));
        }
        Some(_) => {
            return Err(HttpRunError::new(
                "invalid_body_kind",
                "body_kind 必须是 none/raw/urlencoded/form_data",
            ));
        }
    };
    let body_fields = http_create_parse_body_fields(&args)?;
    let body = match body_kind {
        "none" => {
            if body_raw.as_deref().is_some_and(|body| !body.is_empty()) {
                return Err(HttpRunError::new(
                    "invalid_body",
                    "body_kind=none 时不能提供 body",
                ));
            }
            if !body_fields.is_empty() {
                return Err(HttpRunError::new(
                    "invalid_body_fields",
                    "body_kind=none 时不能提供 body_fields",
                ));
            }
            String::new()
        }
        "raw" => {
            if !body_fields.is_empty() {
                return Err(HttpRunError::new(
                    "invalid_body_fields",
                    "body_kind=raw 时不能提供 body_fields",
                ));
            }
            body_raw.unwrap_or_default()
        }
        _ => {
            if body_raw.as_deref().is_some_and(|body| !body.is_empty()) {
                return Err(HttpRunError::new(
                    "invalid_body",
                    "表单正文请使用 body_fields，不要同时提供 body",
                ));
            }
            String::new()
        }
    };
    let body_language = match http_create_opt_trimmed_string(&args, "body_language", 32)? {
        None => "json".to_string(),
        Some(value)
            if matches!(
                value.as_str(),
                "json" | "text" | "xml" | "html" | "javascript"
            ) =>
        {
            value
        }
        Some(_) => {
            return Err(HttpRunError::new(
                "invalid_body_language",
                "body_language 必须是 json/text/xml/html/javascript",
            ));
        }
    };
    let path_params = http_create_parse_path_params(&args)?;
    let environment_selector =
        http_create_opt_trimmed_string(&args, "environment", 128)?;
    let (auth_kind, auth_fields) = http_create_parse_auth(&args)?;
    let folder_selector = http_create_parse_folder_selector(&args)?;

    let data = HttpStoreData::load(storage)
        .map_err(|_| HttpRunError::new("storage_unavailable", "读取 HTTP 请求配置失败"))?;
    let environment_id = match environment_selector {
        Some(selector) => Some(http_tool_resolve_environment_selector(
            &data.settings,
            &selector,
        )?),
        None => None,
    };

    let mut folders = data.folders.clone();
    let mut created_folders = Vec::new();
    let folder_id = match folder_selector {
        Some(selector) => {
            match http_create_ensure_folder_path(
                storage,
                &mut folders,
                &selector,
                &mut created_folders,
            ) {
                Ok(folder_id) => folder_id,
                Err(error) => {
                    http_create_rollback_folders(storage, &created_folders);
                    return Err(error);
                }
            }
        }
        None => None,
    };
    let folder_path = http_tool_folder_path(&folders, folder_id.as_deref());
    let request_id = http_create_new_id("http-saved", |id| {
        data.requests.iter().any(|request| request.id == id)
    });
    let sort_order = data
        .requests
        .iter()
        .filter(|request| request.folder_id.as_deref() == folder_id.as_deref())
        .map(|request| request.sort_order + 1)
        .max()
        .unwrap_or(0);
    let saved = fluxdb_core::SavedHttpRequest {
        id: request_id,
        name,
        kind: String::new(),
        method: method.as_str().to_string(),
        url,
        host_override,
        headers,
        body,
        body_kind: body_kind.to_string(),
        body_language,
        body_fields,
        path_params,
        environment_id,
        collection: folder_path.clone(),
        folder_id: folder_id.clone(),
        sort_order,
        pre_request_scripts: Vec::new(),
        post_response_scripts: Vec::new(),
        pre_request_source: String::new(),
        post_response_source: String::new(),
        auth_kind: auth_kind.as_str().to_string(),
        auth_fields,
        transport: fluxdb_core::HttpTransportSettings::default(),
    };
    if let Err(error) = storage.save_http_saved_request(&saved) {
        tracing::warn!(error = %error, "保存 HTTP 请求失败");
        http_create_rollback_folders(storage, &created_folders);
        return Err(HttpRunError::new(
            "storage_unavailable",
            "保存 HTTP 请求失败",
        ));
    }
    let created_folder_items: Vec<serde_json::Value> = created_folders
        .iter()
        .map(|folder| {
            serde_json::json!({
                "id": &folder.id,
                "name": &folder.name,
                "parent_id": &folder.parent_id,
                "path": http_tool_folder_path(&folders, Some(&folder.id)),
            })
        })
        .collect();
    Ok(serde_json::json!({
        "created": true,
        "request_id": &saved.id,
        "name": &saved.name,
        "method": &saved.method,
        "url": http_tool_redact_url(saved.url.trim()),
        "folder_id": &saved.folder_id,
        "folder_path": folder_path,
        "created_folders": created_folder_items,
        "environment_id": &saved.environment_id,
        "auth_kind": &saved.auth_kind,
        "header_count": http_tool_parse_header_lines(&saved.headers).len(),
        "body_kind": &saved.body_kind,
        "body_language": &saved.body_language,
        "body_field_count": saved.body_fields.iter().filter(|field| field.enabled).count(),
        "path_param_count": saved.path_params.len(),
    }))
}

#[cfg(test)]
mod http_create_tests {
    use super::*;

    fn temp_storage(label: &str) -> (std::path::PathBuf, fluxdb_storage::FileStorage) {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-http-create-{label}-{}-{}",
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

    #[test]
    fn create_request_auto_creates_folders_and_redacts_result() {
        let (dir, storage) = temp_storage("create");
        let mut settings = fluxdb_core::Settings::default();
        settings.http_environments.push(fluxdb_core::HttpEnvironment {
            id: "qa".into(),
            name: "测试".into(),
            base_url: "https://qa.example.com".into(),
            variables: Vec::new(),
        });
        storage.save_settings(&settings).expect("save settings");

        let result = http_tool_create_request(
            &storage,
            r#"{
                "name": "Login",
                "method": "POST",
                "url": "https://example.com/login?token=query-secret",
                "folder": "Team/Auth",
                "headers": [
                    {"name": "Authorization", "value": "Bearer header-secret"},
                    {"name": "X-Trace", "value": "trace-1"}
                ],
                "body_kind": "raw",
                "body": "{\"password\":\"body-secret\"}",
                "auth_kind": "basic",
                "auth_fields": {"username": "alice", "password": "auth-secret"},
                "environment": "测试"
            }"#,
        )
        .expect("create request");
        let result_text = result.to_string();
        for secret in [
            "query-secret",
            "header-secret",
            "body-secret",
            "auth-secret",
        ] {
            assert!(!result_text.contains(secret), "result leaked {secret}");
        }
        assert_eq!(result["folder_path"], "Team/Auth");
        assert_eq!(result["environment_id"], "qa");
        assert_eq!(result["created_folders"].as_array().expect("folders").len(), 2);
        let request_id = result["request_id"].as_str().expect("request id");
        let saved = storage
            .load_http_saved_requests()
            .expect("load requests")
            .into_iter()
            .find(|request| request.id == request_id)
            .expect("saved request");
        assert_eq!(saved.folder_id.as_deref(), result["folder_id"].as_str());
        assert_eq!(saved.collection, "Team/Auth");
        assert_eq!(saved.environment_id.as_deref(), Some("qa"));
        assert_eq!(saved.auth_kind, "basic");
        assert_eq!(
            saved.auth_fields.get("password").map(String::as_str),
            Some("auth-secret")
        );
        assert!(saved.headers.contains("Authorization: Bearer header-secret"));
        assert!(saved.headers.contains("X-Trace: trace-1"));
        assert_eq!(saved.body, "{\"password\":\"body-secret\"}");
        let folders = storage.load_http_folders().expect("folders");
        let team = folders
            .iter()
            .find(|folder| folder.name == "Team")
            .expect("Team folder");
        let auth = folders
            .iter()
            .find(|folder| folder.name == "Auth")
            .expect("Auth folder");
        assert_eq!(team.parent_id, None);
        assert_eq!(auth.parent_id.as_deref(), Some(team.id.as_str()));

        let second = http_tool_create_request(
            &storage,
            r#"{"name":"Second","method":"GET","url":"/ping","folder":"Team/Auth"}"#,
        )
        .expect("second request");
        assert!(
            second["created_folders"]
                .as_array()
                .expect("created folders")
                .is_empty()
        );
        let second_id = second["request_id"].as_str().expect("second id");
        let second_saved = storage
            .load_http_saved_requests()
            .expect("load requests")
            .into_iter()
            .find(|request| request.id == second_id)
            .expect("second saved");
        assert_eq!(second_saved.folder_id, saved.folder_id);
        assert_eq!(second_saved.collection, "Team/Auth");
        assert!(second_saved.sort_order > saved.sort_order);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn create_request_rejects_invalid_and_unsupported_inputs_without_writing() {
        let (dir, storage) = temp_storage("invalid");
        let cases = [
            (
                r#"{"name":"x","method":"TRACE","url":"https://example.com"}"#,
                "invalid_request_method",
            ),
            (
                r#"{"name":"x","method":"POST","url":"https://example.com","body_kind":"binary"}"#,
                "file_body_unsupported",
            ),
            (
                r#"{"name":"x","method":"POST","url":"https://example.com","body_kind":"form_data","body_fields":[{"name":"f","value":"v","is_file":true}]}"#,
                "file_body_unsupported",
            ),
            (
                r#"{"name":"x","method":"GET","url":"https://example.com","auth_kind":"basic","auth_fields":{"token":"x"}}"#,
                "invalid_auth_fields",
            ),
            (
                r#"{"name":"x","method":"POST","url":"https://example.com","body_kind":"none","body":"x"}"#,
                "invalid_body",
            ),
        ];
        for (args, code) in cases {
            let error = http_tool_create_request(&storage, args).expect_err(args);
            assert_eq!(error.code, code, "{args}");
        }
        assert!(storage.load_http_saved_requests().expect("requests").is_empty());
        assert!(storage.load_http_folders().expect("folders").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn create_request_reports_ambiguous_environment_before_creating_folders() {
        let (dir, storage) = temp_storage("env");
        let mut settings = fluxdb_core::Settings::default();
        for id in ["one", "two"] {
            settings.http_environments.push(fluxdb_core::HttpEnvironment {
                id: id.into(),
                name: "测试".into(),
                base_url: format!("https://{id}.example.com"),
                variables: Vec::new(),
            });
        }
        storage.save_settings(&settings).expect("save settings");
        let error = http_tool_create_request(
            &storage,
            r#"{"name":"x","method":"GET","url":"/ping","folder":"New/Sub","environment":"测试"}"#,
        )
        .expect_err("ambiguous environment");
        assert_eq!(error.code, "environment_ambiguous");
        assert!(storage.load_http_folders().expect("folders").is_empty());
        assert!(storage.load_http_saved_requests().expect("requests").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
