// API 请求导出：把已保存请求转换为 OpenAPI 3.0 / Swagger 2.0 文档。
//
// 只写路径、参数名与请求体 schema，不写请求头值、鉴权字段或请求体示例值，
// 防止凭据随文档外泄。导出是单向的：不能用导出结果还原脚本或环境。

fn folder_path(folders: &[fluxdb_core::HttpFolder], id: Option<&str>) -> Vec<String> {
    let mut path = Vec::new();
    let mut current = id;
    for _ in 0..32 {
        let Some(folder) = current.and_then(|id| folders.iter().find(|folder| folder.id == id))
        else {
            break;
        };
        path.push(folder.name.clone());
        current = folder.parent_id.as_deref();
    }
    path.reverse();
    path
}

fn folder_tag(folders: &[fluxdb_core::HttpFolder], request: &fluxdb_core::SavedHttpRequest) -> Option<String> {
    folder_path(folders, request.folder_id.as_deref())
        .last()
        .cloned()
}

fn split_url(url: &str) -> (Option<String>, String) {
    if let Ok(parsed) = url::Url::parse(url) {
        let origin = format!(
            "{}://{}",
            parsed.scheme(),
            parsed
                .host_str()
                .map(|host| match parsed.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_string(),
                })
                .unwrap_or_default()
        );
        let path = if parsed.path().is_empty() {
            "/".to_string()
        } else {
            parsed.path().to_string()
        };
        return (Some(origin), path);
    }
    let path = url.split('?').next().unwrap_or("/");
    (
        None,
        if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        },
    )
}

fn query_names(url: &str) -> Vec<String> {
    let Some(query) = url.split_once('?').map(|(_, query)| query) else {
        return Vec::new();
    };
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(key, _)| key.to_string())
        .filter(|key| !key.is_empty())
        .collect()
}

fn path_parameter_names(path: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = path;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start + 1..].find('}') else {
            break;
        };
        let name = rest[start + 1..start + 1 + end].trim();
        if !name.is_empty() && !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
        rest = &rest[start + 1 + end + 1..];
    }
    names
}

fn content_type_for(request: &fluxdb_core::SavedHttpRequest) -> &'static str {
    match request.body_language.as_str() {
        "json" => "application/json",
        "xml" => "application/xml",
        "html" => "text/html",
        "javascript" => "application/javascript",
        _ => "text/plain",
    }
}

fn json_schema(value: &Value, depth: usize) -> Value {
    if depth > 8 {
        return json!({"type": "string"});
    }
    match value {
        Value::Object(object) => {
            let properties = object
                .iter()
                .map(|(name, value)| (name.clone(), json_schema(value, depth + 1)))
                .collect::<Map<_, _>>();
            json!({"type": "object", "properties": properties})
        }
        Value::Array(items) => json!({
            "type": "array",
            "items": items
                .first()
                .map(|value| json_schema(value, depth + 1))
                .unwrap_or_else(|| json!({"type": "string"})),
        }),
        Value::Bool(_) => json!({"type": "boolean"}),
        Value::Number(number) => json!({
            "type": if number.is_i64() || number.is_u64() { "integer" } else { "number" },
        }),
        Value::String(_) => json!({"type": "string"}),
        Value::Null => json!({"type": "string"}),
    }
}

fn request_body_schema(request: &fluxdb_core::SavedHttpRequest) -> Option<Value> {
    match request.body_kind.as_str() {
        "urlencoded" | "form_data" => {
            let properties = request
                .body_fields
                .iter()
                .filter(|field| field.enabled)
                .map(|field| (field.name.clone(), json!({"type": "string"})))
                .collect::<Map<_, _>>();
            Some(json!({"type": "object", "properties": properties}))
        }
        _ if !request.body.trim().is_empty() => {
            if request.body_language == "json" {
                serde_json::from_str::<Value>(&request.body)
                    .ok()
                    .map(|value| json_schema(&value, 0))
                    .or_else(|| Some(json!({"type": "string"})))
            } else {
                Some(json!({"type": "string"}))
            }
        }
        _ => None,
    }
}

fn operation_parameters(
    request: &fluxdb_core::SavedHttpRequest,
    path: &str,
    swagger2: bool,
) -> Vec<Value> {
    let mut parameters = Vec::new();
    for name in path_parameter_names(path) {
        parameters.push(if swagger2 {
            json!({"name": name, "in": "path", "required": true, "type": "string"})
        } else {
            json!({
                "name": name,
                "in": "path",
                "required": true,
                "schema": {"type": "string"},
            })
        });
    }
    let mut seen = std::collections::BTreeSet::new();
    for name in query_names(&request.url) {
        if !seen.insert(name.clone()) {
            continue;
        }
        parameters.push(if swagger2 {
            json!({"name": name, "in": "query", "required": false, "type": "string"})
        } else {
            json!({
                "name": name,
                "in": "query",
                "required": false,
                "schema": {"type": "string"},
            })
        });
    }
    parameters
}

fn operation_body(request: &fluxdb_core::SavedHttpRequest, swagger2: bool) -> (Option<Value>, Option<String>, Vec<Value>) {
    let content_type = content_type_for(request).to_string();
    match request.body_kind.as_str() {
        "urlencoded" | "form_data" => {
            let fields = request
                .body_fields
                .iter()
                .filter(|field| field.enabled)
                .collect::<Vec<_>>();
            if fields.is_empty() {
                return (None, None, Vec::new());
            }
            if swagger2 {
                let parameters = fields
                    .iter()
                    .map(|field| {
                        json!({
                            "name": field.name,
                            "in": "formData",
                            "required": false,
                            "type": "string",
                        })
                    })
                    .collect();
                let mime = if request.body_kind == "form_data" {
                    "multipart/form-data"
                } else {
                    "application/x-www-form-urlencoded"
                };
                (None, Some(mime.to_string()), parameters)
            } else {
                let properties = fields
                    .iter()
                    .map(|field| (field.name.clone(), json!({"type": "string"})))
                    .collect::<Map<_, _>>();
                let mime = if request.body_kind == "form_data" {
                    "multipart/form-data"
                } else {
                    "application/x-www-form-urlencoded"
                };
                (
                    Some(json!({
                        "content": {
                            mime: {
                                "schema": {"type": "object", "properties": properties},
                            }
                        }
                    })),
                    Some(mime.to_string()),
                    Vec::new(),
                )
            }
        }
        _ => {
            let Some(schema) = request_body_schema(request) else {
                return (None, None, Vec::new());
            };
            if swagger2 {
                (
                    Some(json!({
                        "name": "body",
                        "in": "body",
                        "required": false,
                        "schema": schema,
                    })),
                    Some(content_type),
                    Vec::new(),
                )
            } else {
                (
                    Some(json!({"content": {content_type: {"schema": schema}}})),
                    None,
                    Vec::new(),
                )
            }
        }
    }
}

fn operation_json(
    request: &fluxdb_core::SavedHttpRequest,
    folders: &[fluxdb_core::HttpFolder],
    path: &str,
    swagger2: bool,
) -> Value {
    let mut operation = Map::new();
    operation.insert("summary".to_string(), Value::String(request.name.clone()));
    if let Some(tag) = folder_tag(folders, request) {
        operation.insert("tags".to_string(), Value::Array(vec![Value::String(tag)]));
    }
    let mut parameters = operation_parameters(request, path, swagger2);
    let (body, consumes, body_parameters) = operation_body(request, swagger2);
    parameters.extend(body_parameters);
    if !parameters.is_empty() {
        operation.insert("parameters".to_string(), Value::Array(parameters));
    }
    if let Some(body) = body {
        if swagger2 {
            operation.insert("parameters".to_string(), {
                let mut all = operation
                    .get("parameters")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                all.push(body);
                Value::Array(all)
            });
        } else {
            operation.insert("requestBody".to_string(), body);
        }
    }
    if let Some(consumes) = consumes {
        operation.insert(
            "consumes".to_string(),
            Value::Array(vec![Value::String(consumes)]),
        );
    }
    operation.insert(
        "responses".to_string(),
        json!({"200": {"description": "OK"}}),
    );
    Value::Object(operation)
}

/// 导出 OpenAPI 3.0：只含路径、方法、参数名与请求体 schema，不含任何示例值或请求头。
pub fn export_openapi_3(
    folders: &[fluxdb_core::HttpFolder],
    requests: &[fluxdb_core::SavedHttpRequest],
    title: &str,
) -> String {
    openapi_document(folders, requests, title, "3.0.3")
}

/// 导出 OpenAPI 3.1；文档结构与 3.0 相同，只切换规范版本号。
pub fn export_openapi_31(
    folders: &[fluxdb_core::HttpFolder],
    requests: &[fluxdb_core::SavedHttpRequest],
    title: &str,
) -> String {
    openapi_document(folders, requests, title, "3.1.0")
}

fn openapi_document(
    folders: &[fluxdb_core::HttpFolder],
    requests: &[fluxdb_core::SavedHttpRequest],
    title: &str,
    version: &str,
) -> String {
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut servers = std::collections::BTreeSet::new();
    for request in requests {
        // WebSocket 连接不是 OpenAPI 操作，导出时跳过。
        if request.is_websocket() {
            continue;
        }
        let (origin, path) = split_url(&request.url);
        if let Some(origin) = origin {
            servers.insert(origin);
        }
        let method = request.method.to_ascii_lowercase();
        if !matches!(
            method.as_str(),
            "get" | "put" | "post" | "delete" | "options" | "head" | "patch" | "trace"
        ) {
            continue;
        }
        paths
            .entry(path.clone())
            .or_default()
            .insert(method, operation_json(request, folders, &path, false));
    }
    let mut root = Map::new();
    root.insert("openapi".to_string(), Value::String(version.to_string()));
    root.insert(
        "info".to_string(),
        json!({"title": title, "version": "1.0.0"}),
    );
    if !servers.is_empty() {
        root.insert(
            "servers".to_string(),
            Value::Array(
                servers
                    .into_iter()
                    .map(|url| json!({"url": url}))
                    .collect(),
            ),
        );
    }
    root.insert(
        "paths".to_string(),
        Value::Object(paths.into_iter().map(|(path, methods)| (path, Value::Object(methods))).collect()),
    );
    serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default()
}

/// 导出 Swagger 2.0：host 取首个绝对 URL，其余路径保留为相对路径。
pub fn export_swagger_2(
    folders: &[fluxdb_core::HttpFolder],
    requests: &[fluxdb_core::SavedHttpRequest],
    title: &str,
) -> String {
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut host = None;
    for request in requests {
        if request.is_websocket() {
            continue;
        }
        let (origin, path) = split_url(&request.url);
        if host.is_none()
            && let Some(origin) = origin
            && let Ok(parsed) = url::Url::parse(&origin)
        {
            host = parsed
                .host_str()
                .map(|host| {
                    (
                        parsed.scheme().to_string(),
                        match parsed.port() {
                            Some(port) => format!("{host}:{port}"),
                            None => host.to_string(),
                        },
                    )
                });
        }
        let method = request.method.to_ascii_lowercase();
        if !matches!(
            method.as_str(),
            "get" | "put" | "post" | "delete" | "options" | "head" | "patch"
        ) {
            continue;
        }
        paths
            .entry(path.clone())
            .or_default()
            .insert(method, operation_json(request, folders, &path, true));
    }
    let mut root = Map::new();
    root.insert("swagger".to_string(), Value::String("2.0".to_string()));
    root.insert(
        "info".to_string(),
        json!({"title": title, "version": "1.0.0"}),
    );
    if let Some((scheme, host)) = host {
        root.insert("host".to_string(), Value::String(host));
        root.insert(
            "schemes".to_string(),
            Value::Array(vec![Value::String(scheme)]),
        );
    }
    root.insert(
        "paths".to_string(),
        Value::Object(paths.into_iter().map(|(path, methods)| (path, Value::Object(methods))).collect()),
    );
    serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default()
}

/// 把导出的 JSON 文档转成 YAML；调用方只在 JSON 可解析时使用。
pub fn export_yaml(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    serde_norway::to_string(&value).ok()
}

/// Postman Collection v2.1：保留文件夹结构与查询参数名，参数值一律置空。
pub fn export_postman(
    folders: &[fluxdb_core::HttpFolder],
    requests: &[fluxdb_core::SavedHttpRequest],
    title: &str,
) -> String {
    let document = json!({
        "info": {
            "name": title,
            "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json",
        },
        "item": postman_items(folders, requests, None),
    });
    serde_json::to_string_pretty(&document).unwrap_or_default()
}

fn postman_items(
    folders: &[fluxdb_core::HttpFolder],
    requests: &[fluxdb_core::SavedHttpRequest],
    parent: Option<&str>,
) -> Vec<Value> {
    let mut items = Vec::new();
    let mut child_folders: Vec<&fluxdb_core::HttpFolder> = folders
        .iter()
        .filter(|folder| folder.parent_id.as_deref() == parent)
        .collect();
    child_folders.sort_by_key(|folder| folder.sort_order);
    for folder in child_folders {
        items.push(json!({
            "name": folder.name,
            "item": postman_items(folders, requests, Some(&folder.id)),
        }));
    }
    let mut child_requests: Vec<&fluxdb_core::SavedHttpRequest> = requests
        .iter()
        .filter(|request| request.folder_id.as_deref() == parent && !request.is_websocket())
        .collect();
    child_requests.sort_by_key(|request| request.sort_order);
    for request in child_requests {
        items.push(postman_request_item(request));
    }
    items
}

fn postman_request_item(request: &fluxdb_core::SavedHttpRequest) -> Value {
    let mut body = Map::new();
    body.insert(
        "method".to_string(),
        Value::String(request.method.to_ascii_uppercase()),
    );
    body.insert("header".to_string(), Value::Array(Vec::new()));
    body.insert("url".to_string(), postman_export_url(&request.url));
    if let Some(content) = postman_export_body(request) {
        body.insert("body".to_string(), content);
    }
    json!({"name": request.name, "request": Value::Object(body)})
}

fn postman_export_url(url: &str) -> Value {
    let keys = query_names(url);
    let Ok(parsed) = url::Url::parse(url) else {
        return json!({"raw": url.split('?').next().unwrap_or("/")});
    };
    let host = parsed
        .host_str()
        .map(|host| host.split('.').map(str::to_string).collect::<Vec<_>>())
        .unwrap_or_default();
    let path = parsed
        .path_segments()
        .map(|segments| {
            segments
                .filter(|segment| !segment.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut value = json!({
        "raw": format!("{}://{}{}", parsed.scheme(), host.join("."), parsed.path()),
        "protocol": parsed.scheme(),
        "host": host,
        "path": path,
    });
    if !keys.is_empty() {
        value["query"] = Value::Array(
            keys.into_iter()
                .map(|key| json!({"key": key, "value": ""}))
                .collect(),
        );
    }
    value
}

fn postman_export_body(request: &fluxdb_core::SavedHttpRequest) -> Option<Value> {
    match request.body_kind.as_str() {
        "urlencoded" | "form_data" => {
            let fields: Vec<Value> = request
                .body_fields
                .iter()
                .filter(|field| field.enabled)
                .map(|field| json!({"key": field.name, "value": "", "type": "text"}))
                .collect();
            if fields.is_empty() {
                return None;
            }
            let mode = if request.body_kind == "form_data" {
                "formdata"
            } else {
                "urlencoded"
            };
            let mut value = Map::new();
            value.insert("mode".to_string(), Value::String(mode.to_string()));
            value.insert(mode.to_string(), Value::Array(fields));
            Some(Value::Object(value))
        }
        _ if !request.body.trim().is_empty() => Some(json!({
            "mode": "raw",
            "raw": "",
            "options": {"raw": {"language": request.body_language}},
        })),
        _ => None,
    }
}

/// HTML 单页文档：按文件夹分组列出方法与路径，不写请求头、参数值或正文。
pub fn export_html(
    folders: &[fluxdb_core::HttpFolder],
    requests: &[fluxdb_core::SavedHttpRequest],
    title: &str,
) -> String {
    let mut groups: Vec<(String, Vec<&fluxdb_core::SavedHttpRequest>)> = Vec::new();
    for request in requests
        .iter()
        .filter(|request| !request.is_websocket())
    {
        let path = folder_path(folders, request.folder_id.as_deref()).join(" / ");
        let name = if path.is_empty() {
            title.to_string()
        } else {
            path
        };
        match groups.iter_mut().find(|(existing, _)| existing == &name) {
            Some((_, items)) => items.push(request),
            None => groups.push((name, vec![request])),
        }
    }

    let mut body = String::new();
    for (group, items) in groups {
        body.push_str(&format!("<h2>{}</h2>\n", export_html_escape(&group)));
        for request in items {
            let (_, path) = split_url(&request.url);
            body.push_str(&format!(
                "<div class=\"req\"><span class=\"method\">{}</span><code class=\"path\">{}</code><span>{}</span></div>\n",
                export_html_escape(&request.method.to_ascii_uppercase()),
                export_html_escape(&path),
                export_html_escape(&request.name),
            ));
            let mut params: Vec<String> = path_parameter_names(&path);
            for name in query_names(&request.url) {
                if !params.iter().any(|existing| existing == &name) {
                    params.push(name);
                }
            }
            for field in request.body_fields.iter().filter(|field| field.enabled) {
                if !params.iter().any(|existing| existing == &field.name) {
                    params.push(field.name.clone());
                }
            }
            if !params.is_empty() {
                body.push_str("<ul class=\"params\">");
                for name in params {
                    body.push_str(&format!("<li>{}</li>", export_html_escape(&name)));
                }
                body.push_str("</ul>\n");
            }
        }
    }

    format!(
        "<!doctype html>\n<html lang=\"zh-CN\">\n<head>\n<meta charset=\"utf-8\">\n<title>{title}</title>\n<style>\nbody{{font:13px -apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC',sans-serif;max-width:920px;margin:32px auto;padding:0 20px;color:#20242a}}\nh1{{font-size:20px;margin:0 0 4px}}\nh2{{font-size:14px;margin:28px 0 8px;padding-bottom:6px;border-bottom:1px solid #d4d8de}}\n.req{{display:flex;align-items:baseline;gap:8px;margin:12px 0 4px}}\n.method{{font:600 11px monospace;color:#3a63b8;background:#eef2fa;padding:2px 6px;border-radius:4px}}\n.path{{font:12px monospace;color:#737985}}\n.params{{margin:0 0 8px 8px;padding:0;list-style:none;color:#737985;font-size:12px}}\n.params li:before{{content:'· '}}\n</style>\n</head>\n<body>\n<h1>{title}</h1>\n{body}</body>\n</html>\n",
        title = export_html_escape(title),
    )
}

fn export_html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod http_export_tests {
    use super::*;

    fn request(name: &str, url: &str) -> fluxdb_core::SavedHttpRequest {
        fluxdb_core::SavedHttpRequest {
            id: name.to_string(),
            name: name.to_string(),
            kind: String::new(),
            method: "POST".to_string(),
            url: url.to_string(),
            host_override: None,
            headers: "Authorization: Bearer secret".to_string(),
            body: r#"{"password":"secret-value"}"#.to_string(),
            body_kind: "raw".to_string(),
            body_language: "json".to_string(),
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
            auth_kind: String::new(),
            auth_fields: Default::default(),
            transport: Default::default(),
        }
    }
    #[test]
    fn openapi_export_contains_schema_but_no_secret_values() {
        let json = export_openapi_3(&[], &[request("create", "https://api.test/users?active=1")], "Demo");
        let value: Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(value["openapi"], "3.0.3");
        assert_eq!(value["paths"]["/users"]["post"]["summary"], "create");
        assert_eq!(
            value["paths"]["/users"]["post"]["parameters"][0]["name"],
            "active"
        );
        assert_eq!(
            value["paths"]["/users"]["post"]["requestBody"]["content"]["application/json"]["schema"]
                ["properties"]["password"]["type"],
            "string"
        );
        assert!(!json.contains("secret"));
        assert!(!json.contains("secret-value"));
        assert!(!json.contains("Authorization"));
    }

    #[test]
    fn openapi_31_and_yaml_share_document_structure() {
        let json = export_openapi_31(
            &[],
            &[request("create", "https://api.test/users?active=1")],
            "Demo",
        );
        let value: Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(value["openapi"], "3.1.0");
        let yaml = export_yaml(&json).expect("yaml");
        assert!(yaml.contains("openapi: 3.1.0"));
        assert!(!yaml.contains("secret"));
    }

    #[test]
    fn postman_export_keeps_structure_without_values() {
        let json = export_postman(
            &[],
            &[request("create", "https://api.test/users?active=1")],
            "Demo",
        );
        let value: Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(value["info"]["name"], "Demo");
        assert_eq!(value["item"][0]["request"]["method"], "POST");
        assert_eq!(value["item"][0]["request"]["url"]["query"][0]["key"], "active");
        assert_eq!(value["item"][0]["request"]["url"]["query"][0]["value"], "");
        assert_eq!(value["item"][0]["request"]["body"]["raw"], "");
        assert!(!json.contains("secret"));
        assert!(!json.contains("Authorization"));
    }

    #[test]
    fn html_export_lists_methods_and_names_only() {
        let html = export_html(
            &[],
            &[request("create", "https://api.test/users?active=1")],
            "Demo",
        );
        assert!(html.contains("POST"));
        assert!(html.contains("/users"));
        assert!(html.contains("create"));
        assert!(!html.contains("secret"));
        assert!(!html.contains("Authorization"));
    }

    #[test]
    fn swagger_export_sets_host_and_body_parameter() {
        let json = export_swagger_2(&[], &[request("create", "https://api.test/users")], "Demo");
        let value: Value = serde_json::from_str(&json).expect("valid json");
        assert_eq!(value["swagger"], "2.0");
        assert_eq!(value["host"], "api.test");
        assert_eq!(value["paths"]["/users"]["post"]["parameters"][0]["in"], "body");
        assert!(!json.contains("secret"));
    }
}
