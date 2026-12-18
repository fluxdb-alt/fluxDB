// API 请求导入导出：把常见接口描述格式转换为内部模型，或把已保存请求导出为 OpenAPI。
//
// 导入只读取传输所需字段；脚本、测试、证书等格式特有内容不映射，避免静默改变语义。
// 导出只写接口结构、参数名与请求体 schema，不写请求头值、鉴权字段或请求体示例值，
// 防止凭据随文档外泄。导出是单向的：不能用导出结果还原脚本或环境。

use serde_json::{Map, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpImportFormat {
    OpenApi,
    Swagger,
    Postman,
    Har,
    Curl,
    YApi,
}

impl HttpImportFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenApi => "OpenAPI",
            Self::Swagger => "Swagger",
            Self::Postman => "Postman",
            Self::Har => "HAR",
            Self::Curl => "cURL",
            Self::YApi => "YApi",
        }
    }
}

#[derive(Clone, Default)]
pub struct HttpImportFolder {
    pub path: Vec<String>,
    pub sort_order: i64,
}

/// 待落库的请求。字段与 `SavedHttpRequest` 对齐，但不带 id/鉴权/脚本。
#[derive(Clone, Default)]
pub struct HttpImportRequest {
    pub name: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub body_kind: String,
    pub body_language: String,
    pub body_fields: Vec<fluxdb_core::HttpBodyField>,
    /// Postman 的 URL `variable` 数组；路径里的 `:name` 仍需自行识别。
    pub path_params: Vec<fluxdb_core::HttpPathParam>,
    pub folder_path: Vec<String>,
    pub sort_order: i64,
}

#[derive(Clone, Default)]
pub struct HttpImportBundle {
    pub format: Option<HttpImportFormat>,
    pub root_name: String,
    pub folders: Vec<HttpImportFolder>,
    pub requests: Vec<HttpImportRequest>,
    pub warnings: Vec<String>,
    /// OpenAPI 文档声明的 `servers[].url`，供导入弹框选择接口地址。
    pub server_urls: Vec<String>,
    /// HAR 过滤选项跳过并提示的请求数。
    pub har_skipped_static: usize,
    pub har_skipped_non_xhr: usize,
}

/// 导入解析选项；默认值与历史行为一致（第一个 server、不过滤 HAR）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HttpImportParseOptions {
    pub server_index: usize,
    pub har_only_xhr: bool,
    pub har_skip_static: bool,
}

/// 「已有请求」导入时对 raw JSON 正文的本次增量覆盖失败原因。
#[derive(Debug, Eq, PartialEq)]
pub enum HttpJsonBodyMergeError {
    /// 保存请求的原正文不是合法 JSON。
    BaseInvalid(String),
    /// 本次覆盖文本不是合法 JSON。
    OverrideInvalid(String),
    /// 本次覆盖只允许 JSON 对象，避免误把整个正文换成数组或标量。
    OverrideNotObject,
    /// 合并结果无法序列化；正常 JSON 值不会走到这里。
    Serialize(String),
}

impl HttpJsonBodyMergeError {
    /// 供展示层拼进本地化文案的原始细节。
    pub fn detail(&self) -> &str {
        match self {
            Self::BaseInvalid(detail)
            | Self::OverrideInvalid(detail)
            | Self::Serialize(detail) => detail,
            Self::OverrideNotObject => "",
        }
    }
}

/// 把本次覆盖对象递归合并进保存请求的 JSON 正文。
///
/// 对象逐键合并；数组、标量和 `null` 直接替换。未出现的键保持原值。
/// 空正文按空对象处理，便于给无正文请求补字段。
pub fn merge_http_json_body(
    base: &str,
    patch: &str,
) -> Result<String, HttpJsonBodyMergeError> {
    let base = if base.trim().is_empty() {
        serde_json::Value::Object(Map::new())
    } else {
        serde_json::from_str(base)
            .map_err(|error| HttpJsonBodyMergeError::BaseInvalid(error.to_string()))?
    };
    let patch: serde_json::Value = serde_json::from_str(patch)
        .map_err(|error| HttpJsonBodyMergeError::OverrideInvalid(error.to_string()))?;
    if !patch.is_object() {
        return Err(HttpJsonBodyMergeError::OverrideNotObject);
    }
    serde_json::to_string(&merge_json_values(base, patch))
        .map_err(|error| HttpJsonBodyMergeError::Serialize(error.to_string()))
}

fn merge_json_values(
    base: serde_json::Value,
    patch: serde_json::Value,
) -> serde_json::Value {
    match (base, patch) {
        (serde_json::Value::Object(mut base), serde_json::Value::Object(patch)) => {
            for (key, patch_value) in patch {
                let merged = match base.remove(&key) {
                    Some(base_value) => merge_json_values(base_value, patch_value),
                    None => patch_value,
                };
                base.insert(key, merged);
            }
            serde_json::Value::Object(base)
        }
        (_, patch) => patch,
    }
}

/// 自动识别格式并解析；cURL 走文本，其余按 JSON 或 YAML 读取。
pub fn parse_http_import(text: &str, fallback_name: &str) -> Result<HttpImportBundle, String> {
    parse_http_import_with_options(text, fallback_name, HttpImportParseOptions::default())
}

/// 带格式选项的自动识别解析；默认值保持 `parse_http_import` 的既有行为。
pub fn parse_http_import_with_options(
    text: &str,
    fallback_name: &str,
    options: HttpImportParseOptions,
) -> Result<HttpImportBundle, String> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Err("内容为空".to_string());
    }
    let fallback = fallback_name.trim();
    let fallback = if fallback.is_empty() {
        "Imported"
    } else {
        fallback
    };
    if text.starts_with("curl ") || text.starts_with("curl.exe ") {
        return parse_curl(text, fallback);
    }
    let value: Value = serde_json::from_str(text)
        .or_else(|_| serde_norway::from_str(text))
        .map_err(|error| format!("JSON/YAML 解析失败: {error}"))?;
    if value.get("openapi").is_some() {
        return parse_openapi(&value, fallback, false, options.server_index);
    }
    if value.get("swagger").is_some() {
        return parse_openapi(&value, fallback, true, 0);
    }
    if value.pointer("/log/entries").is_some() {
        return parse_har(&value, fallback, options);
    }
    if value
        .pointer("/info/schema")
        .and_then(Value::as_str)
        .is_some_and(|schema| schema.contains("postman"))
        || value.get("item").is_some()
    {
        return parse_postman(&value, fallback);
    }
    if value.get("interfaces").is_some()
        || value.get("apis").is_some()
        || value.is_array()
    {
        return parse_yapi(&value, fallback);
    }
    Err("未识别的接口格式（支持 OpenAPI/Swagger、Postman、HAR、cURL、YApi）".to_string())
}

/// 自定义导入：运行用户 JS 转换脚本，强制得到 OpenAPI 3 后再走标准解析。
///
/// 脚本输入为 `{ text, fileName, data }`；`data` 在原文是 JSON/YAML 时预先解析，
/// 其他格式由脚本自行处理 `text`。脚本必须在沙箱内返回 OpenAPI 3 对象或 JSON 字符串。
pub fn parse_custom_http_import(
    script: &str,
    text: &str,
    file_name: &str,
    fallback_name: &str,
) -> Result<HttpImportBundle, String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    let data = serde_json::from_str::<Value>(trimmed)
        .or_else(|_| serde_norway::from_str::<Value>(trimmed))
        .ok();
    let input_json = serde_json::to_string(&json!({
        "text": trimmed,
        "fileName": file_name,
        "data": data,
    }))
    .map_err(|error| format!("构造脚本输入失败: {error}"))?;
    let output = fluxdb_http_script::run_transform(script, &input_json)
        .map_err(|error| format!("脚本执行失败: {}", error.message()))?;
    let value: Value =
        serde_json::from_str(&output).map_err(|error| format!("脚本输出不是合法 JSON: {error}"))?;
    if !value
        .get("openapi")
        .and_then(Value::as_str)
        .is_some_and(|version| version.starts_with("3."))
    {
        return Err("脚本输出必须是 OpenAPI 3.x（需要 openapi: \"3.x\"）".to_string());
    }
    if !value.get("paths").is_some_and(Value::is_object) {
        return Err("脚本输出缺少 paths 对象".to_string());
    }
    let fallback = fallback_name.trim();
    let fallback = if fallback.is_empty() {
        "Imported"
    } else {
        fallback
    };
    parse_openapi(&value, fallback, false, 0)
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(boolean) => Some(boolean.to_string()),
        _ => None,
    }
}

fn object_field<'a>(object: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| object.get(*key))
}

fn text_field(object: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    object_field(object, keys).and_then(value_text)
}

fn decode_body_language(value: &str) -> String {
    match value.to_ascii_lowercase().as_str() {
        "json" => "json",
        "xml" => "xml",
        "html" => "html",
        "javascript" | "js" => "javascript",
        _ => "text",
    }
    .to_string()
}

fn guess_language(body: &str, content_type: &str) -> String {
    let content_type = content_type.to_ascii_lowercase();
    if content_type.contains("json") || serde_json::from_str::<Value>(body).is_ok() {
        "json".to_string()
    } else if content_type.contains("xml") {
        "xml".to_string()
    } else if content_type.contains("html") {
        "html".to_string()
    } else if content_type.contains("javascript") {
        "javascript".to_string()
    } else {
        "text".to_string()
    }
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn folder_paths(bundle: &mut HttpImportBundle, paths: impl IntoIterator<Item = Vec<String>>) {
    let mut seen: std::collections::BTreeSet<Vec<String>> = std::collections::BTreeSet::new();
    for path in paths {
        for end in 1..=path.len() {
            let prefix = path[..end].to_vec();
            if seen.insert(prefix.clone()) {
                bundle.folders.push(HttpImportFolder {
                    sort_order: bundle.folders.len() as i64,
                    path: prefix,
                });
            }
        }
    }
}

fn finish_bundle(mut bundle: HttpImportBundle) -> Result<HttpImportBundle, String> {
    if bundle.requests.is_empty() {
        return Err("没有解析到任何请求".to_string());
    }
    let paths: Vec<Vec<String>> = bundle
        .folders
        .iter()
        .map(|folder| folder.path.clone())
        .chain(
            bundle
                .requests
                .iter()
                .map(|request| request.folder_path.clone()),
        )
        .collect();
    bundle.folders.clear();
    folder_paths(&mut bundle, paths);
    if bundle.root_name.trim().is_empty() {
        bundle.root_name = "Imported".to_string();
    }
    Ok(bundle)
}

fn parse_postman(root: &Value, fallback: &str) -> Result<HttpImportBundle, String> {
    let root_name = root
        .pointer("/info/name")
        .and_then(value_text)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string());
    let mut bundle = HttpImportBundle {
        format: Some(HttpImportFormat::Postman),
        root_name: root_name.clone(),
        ..Default::default()
    };
    let mut path = vec![root_name];
    if let Some(items) = root.get("item").and_then(Value::as_array) {
        walk_postman_items(items, &mut path, &mut bundle);
    }
    finish_bundle(bundle)
}

fn walk_postman_items(items: &[Value], path: &mut Vec<String>, bundle: &mut HttpImportBundle) {
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            continue;
        };
        if let Some(children) = object.get("item").and_then(Value::as_array) {
            let name = text_field(object, &["name"]).unwrap_or_else(|| "Folder".to_string());
            path.push(name);
            walk_postman_items(children, path, bundle);
            path.pop();
            continue;
        }
        let Some(request) = object.get("request") else {
            continue;
        };
        let Some(request) = request.as_object() else {
            continue;
        };
        let name = text_field(object, &["name"])
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                request
                    .get("url")
                    .map(postman_url)
                    .filter(|url| !url.trim().is_empty())
            })
            .unwrap_or_else(|| format!("Request {}", index + 1));
        let method = text_field(request, &["method"]).unwrap_or_else(|| "GET".to_string());
        let url = request
            .get("url")
            .map(postman_url)
            .unwrap_or_default();
        if url.trim().is_empty() {
            continue;
        }
        let headers = request
            .get("header")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|header| {
                !header
                    .get("disabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .filter_map(|header| {
                let name = header.get("key").and_then(value_text)?;
                let value = header.get("value").and_then(value_text).unwrap_or_default();
                Some((name, value))
            })
            .collect::<Vec<_>>();
        let (body, body_kind, body_language, body_fields) = request
            .get("body")
            .map(postman_body)
            .unwrap_or_else(|| (String::new(), "none".to_string(), String::new(), Vec::new()));
        let path_params = postman_path_params(request.get("url"));
        bundle.requests.push(HttpImportRequest {
            name,
            method: method.to_ascii_uppercase(),
            url,
            headers,
            body,
            body_kind,
            body_language,
            body_fields,
            path_params,
            folder_path: path.clone(),
            sort_order: index as i64,
        });
    }
}

fn postman_url(url: &Value) -> String {
    match url {
        Value::String(text) => text.clone(),
        Value::Object(object) => {
            if let Some(raw) = text_field(object, &["raw"]).filter(|raw| !raw.trim().is_empty()) {
                return raw;
            }
            let scheme = text_field(object, &["protocol"]).unwrap_or_else(|| "http".to_string());
            let host = match object.get("host") {
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(value_text)
                    .collect::<Vec<_>>()
                    .join("."),
                Some(value) => value_text(value).unwrap_or_default(),
                None => String::new(),
            };
            let path = match object.get("path") {
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(value_text)
                    .collect::<Vec<_>>()
                    .join("/"),
                Some(value) => value_text(value).unwrap_or_default(),
                None => String::new(),
            };
            let mut url = if host.is_empty() {
                path
            } else {
                format!("{scheme}://{host}/{}", path.trim_start_matches('/'))
            };
            if let Some(query) = object.get("query").and_then(Value::as_array) {
                let pairs = query
                    .iter()
                    .filter(|pair| {
                        !pair
                            .get("disabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                    })
                    .filter_map(|pair| {
                        let key = pair.get("key").and_then(value_text)?;
                        let value = pair.get("value").and_then(value_text).unwrap_or_default();
                        Some(format!("{key}={value}"))
                    })
                    .collect::<Vec<_>>();
                if !pairs.is_empty() {
                    url.push(if url.contains('?') { '&' } else { '?' });
                    url.push_str(&pairs.join("&"));
                }
            }
            url
        }
        _ => String::new(),
    }
}

/// Postman 把路径变量值放在 `request.url.variable`；只保留有 key 的条目。
fn postman_path_params(url: Option<&Value>) -> Vec<fluxdb_core::HttpPathParam> {
    url.and_then(|url| url.get("variable"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| {
            !entry
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            let name = entry.get("key").and_then(value_text)?;
            if name.trim().is_empty() {
                return None;
            }
            Some(fluxdb_core::HttpPathParam {
                name,
                value: entry.get("value").and_then(value_text).unwrap_or_default(),
                description: entry
                    .get("description")
                    .and_then(value_text)
                    .unwrap_or_default(),
            })
        })
        .collect()
}

fn postman_body(body: &Value) -> (String, String, String, Vec<fluxdb_core::HttpBodyField>) {
    let mode = body.get("mode").and_then(value_text).unwrap_or_default();
    match mode.as_str() {
        "raw" => {
            let text = body
                .get("raw")
                .and_then(value_text)
                .unwrap_or_default();
            let language = body
                .pointer("/options/raw/language")
                .and_then(value_text)
                .map(|language| decode_body_language(&language))
                .unwrap_or_else(|| guess_language(&text, ""));
            (text, "raw".to_string(), language, Vec::new())
        }
        "urlencoded" | "formdata" => {
            let fields = body
                .get(mode.as_str())
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|field| {
                    let name = field.get("key").and_then(value_text)?;
                    Some(fluxdb_core::HttpBodyField {
                        name,
                        value: field
                            .get("value")
                            .and_then(value_text)
                            .unwrap_or_default(),
                        is_file: false,
                        description: String::new(),
                        enabled: !field
                            .get("disabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect::<Vec<_>>();
            let kind = if mode == "formdata" {
                "form_data"
            } else {
                "urlencoded"
            };
            (String::new(), kind.to_string(), String::new(), fields)
        }
        "graphql" => {
            let query = body
                .pointer("/graphql/query")
                .and_then(value_text)
                .unwrap_or_default();
            let variables = body
                .pointer("/graphql/variables")
                .and_then(value_text)
                .unwrap_or_default();
            let mut payload = Map::new();
            payload.insert("query".to_string(), Value::String(query));
            if !variables.trim().is_empty() {
                let variables = serde_json::from_str(&variables)
                    .unwrap_or(Value::String(variables));
                payload.insert("variables".to_string(), variables);
            }
            (
                Value::Object(payload).to_string(),
                "raw".to_string(),
                "json".to_string(),
                Vec::new(),
            )
        }
        "file" => (
            body.pointer("/file/src").and_then(value_text).unwrap_or_default(),
            "raw".to_string(),
            "text".to_string(),
            Vec::new(),
        ),
        _ => (String::new(), "none".to_string(), String::new(), Vec::new()),
    }
}

fn parse_har(
    root: &Value,
    fallback: &str,
    options: HttpImportParseOptions,
) -> Result<HttpImportBundle, String> {
    let mut bundle = HttpImportBundle {
        format: Some(HttpImportFormat::Har),
        root_name: fallback.to_string(),
        ..Default::default()
    };
    let entries = root
        .pointer("/log/entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, entry) in entries.iter().enumerate() {
        let Some(request) = entry.get("request") else {
            continue;
        };
        let url = request
            .get("url")
            .and_then(value_text)
            .unwrap_or_default();
        if url.trim().is_empty() {
            continue;
        }
        let resource_type = har_resource_type(entry, request);
        if options.har_skip_static
            && har_entry_is_static(entry, &url, resource_type.as_deref())
        {
            bundle.har_skipped_static += 1;
            continue;
        }
        if options.har_only_xhr
            && !har_entry_is_xhr(entry, request, resource_type.as_deref())
        {
            bundle.har_skipped_non_xhr += 1;
            continue;
        }
        let method = request
            .get("method")
            .and_then(value_text)
            .unwrap_or_else(|| "GET".to_string());
        let headers = request
            .get("headers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|header| {
                let name = header.get("name").and_then(value_text)?;
                if name.starts_with(':')
                    || name.eq_ignore_ascii_case("content-length")
                    || name.eq_ignore_ascii_case("host")
                {
                    return None;
                }
                Some((
                    name,
                    header
                        .get("value")
                        .and_then(value_text)
                        .unwrap_or_default(),
                ))
            })
            .collect::<Vec<_>>();
        let (body, body_kind, body_language, body_fields) = request
            .get("postData")
            .map(har_body)
            .unwrap_or_else(|| (String::new(), "none".to_string(), String::new(), Vec::new()));
        let name = har_request_name(&method, &url, index);
        bundle.requests.push(HttpImportRequest {
            name,
            method: method.to_ascii_uppercase(),
            url,
            headers,
            body,
            body_kind,
            body_language,
            body_fields,
            path_params: Vec::new(),
            folder_path: vec![fallback.to_string()],
            sort_order: index as i64,
        });
    }
    finish_bundle(bundle)
}

fn har_resource_type(entry: &Value, request: &Value) -> Option<String> {
    entry
        .get("_resourceType")
        .and_then(value_text)
        .or_else(|| request.get("_resourceType").and_then(value_text))
        .map(|kind| kind.trim().to_ascii_lowercase())
        .filter(|kind| !kind.is_empty())
}

fn har_entry_is_static(
    entry: &Value,
    url: &str,
    resource_type: Option<&str>,
) -> bool {
    if let Some(kind) = resource_type {
        if matches!(
            kind,
            "image" | "font" | "stylesheet" | "css" | "script" | "media" | "video" | "audio"
        ) {
            return true;
        }
        if matches!(kind, "xhr" | "fetch" | "document") {
            return false;
        }
    }
    let mime = entry
        .pointer("/response/content/mimeType")
        .and_then(value_text)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if mime.starts_with("image/")
        || mime.starts_with("font/")
        || mime.starts_with("video/")
        || mime.starts_with("audio/")
        || mime.contains("text/css")
        || mime.contains("javascript")
    {
        return true;
    }
    // 无 resourceType/mime 时按常见静态资源后缀兜底。
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    const STATIC_EXTENSIONS: &[&str] = &[
        ".png", ".jpg", ".jpeg", ".gif", ".svg", ".ico", ".webp", ".avif", ".bmp", ".woff",
        ".woff2", ".ttf", ".otf", ".eot", ".css", ".js", ".mjs", ".map", ".mp3", ".mp4", ".webm",
        ".wav", ".ogg",
    ];
    STATIC_EXTENSIONS.iter().any(|ext| path.ends_with(ext))
}

fn har_entry_is_xhr(entry: &Value, request: &Value, resource_type: Option<&str>) -> bool {
    if let Some(kind) = resource_type {
        return matches!(kind, "xhr" | "fetch");
    }
    let mime = entry
        .pointer("/response/content/mimeType")
        .and_then(value_text)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if mime.contains("json") || mime.contains("xml") {
        return true;
    }
    request
        .get("headers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|header| {
            header
                .get("name")
                .and_then(value_text)
                .is_some_and(|name| name.eq_ignore_ascii_case("accept"))
                && header
                    .get("value")
                    .and_then(value_text)
                    .is_some_and(|value| {
                        let value = value.to_ascii_lowercase();
                        value.contains("json") || value.contains("xml")
                    })
        })
}

fn har_request_name(method: &str, url: &str, index: usize) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        let path = parsed.path().trim_start_matches('/');
        if !path.is_empty() {
            return format!("{} /{}", method.to_ascii_uppercase(), path);
        }
        if let Some(host) = parsed.host_str() {
            return format!("{} {host}", method.to_ascii_uppercase());
        }
    }
    format!("{} {}", method.to_ascii_uppercase(), index + 1)
}

fn har_body(post: &Value) -> (String, String, String, Vec<fluxdb_core::HttpBodyField>) {
    let mime = post
        .get("mimeType")
        .and_then(value_text)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let text = post.get("text").and_then(value_text).unwrap_or_default();
    if !text.is_empty() {
        return (
            text.clone(),
            "raw".to_string(),
            guess_language(&text, &mime),
            Vec::new(),
        );
    }
    let fields = post
        .get("params")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|param| {
            let name = param.get("name").and_then(value_text)?;
            Some(fluxdb_core::HttpBodyField {
                name,
                value: param
                    .get("value")
                    .and_then(value_text)
                    .unwrap_or_default(),
                enabled: true,
                is_file: false,
                description: String::new(),
            })
        })
        .collect::<Vec<_>>();
    if fields.is_empty() {
        (String::new(), "none".to_string(), String::new(), Vec::new())
    } else {
        let kind = if mime.contains("multipart/form-data") {
            "form_data"
        } else {
            "urlencoded"
        };
        (String::new(), kind.to_string(), String::new(), fields)
    }
}

fn parse_curl(text: &str, fallback: &str) -> Result<HttpImportBundle, String> {
    let tokens = curl_tokens(text);
    let mut iter = tokens.iter().skip(1);
    let mut method: Option<String> = None;
    let mut url = String::new();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut data: Vec<String> = Vec::new();
    let mut form_fields: Vec<fluxdb_core::HttpBodyField> = Vec::new();
    let mut urlencoded = false;
    while let Some(token) = iter.next() {
        let (flag, inline) = match token.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (token.as_str(), None),
        };
        let mut take_value = |inline: Option<&str>| {
            inline
                .map(str::to_string)
                .or_else(|| iter.next().cloned())
                .unwrap_or_default()
        };
        match flag {
            "-X" | "--request" => method = Some(take_value(inline).to_ascii_uppercase()),
            "-H" | "--header" => {
                let header = take_value(inline);
                if let Some((name, value)) = header.split_once(':') {
                    headers.push((name.trim().to_string(), value.trim().to_string()));
                }
            }
            "--url" => url = take_value(inline),
            "-d" | "--data" | "--data-raw" | "--data-binary" => {
                data.push(take_value(inline));
            }
            "--data-urlencode" => {
                urlencoded = true;
                data.push(take_value(inline));
            }
            "-F" | "--form" => {
                let field = take_value(inline);
                let (name, value) = field.split_once('=').unwrap_or((field.as_str(), ""));
                form_fields.push(fluxdb_core::HttpBodyField {
                    name: name.to_string(),
                    value: value.trim_start_matches('@').to_string(),
                    enabled: true,
                    is_file: value.starts_with('@'),
                    description: String::new(),
                });
            }
            "-u" | "--user" => {
                let credentials = take_value(inline);
                let mut encoded = String::new();
                base64::Engine::encode_string(
                    &base64::engine::general_purpose::STANDARD,
                    credentials.as_bytes(),
                    &mut encoded,
                );
                headers.push(("Authorization".to_string(), format!("Basic {encoded}")));
            }
            "-b" | "--cookie" => {
                headers.push(("Cookie".to_string(), take_value(inline)));
            }
            "-A" | "--user-agent" => {
                headers.push(("User-Agent".to_string(), take_value(inline)));
            }
            "-e" | "--referer" => {
                headers.push(("Referer".to_string(), take_value(inline)));
            }
            "-o" | "--output" => {
                let _ = take_value(inline);
            }
            "--compressed" | "-k" | "--insecure" | "-L" | "--location" | "-s" | "--silent"
            | "-v" | "--verbose" | "-i" | "--include" => {}
            "-G" | "--get" => method = Some("GET".to_string()),
            _ if flag.starts_with("-X") && flag.len() > 2 => {
                method = Some(flag[2..].to_ascii_uppercase());
            }
            _ if flag.starts_with('-') => {}
            _ => url = token.clone(),
        }
    }
    if url.trim().is_empty() {
        return Err("cURL 缺少 URL".to_string());
    }
    // `--data-urlencode` 的参数交给表单字段，UI 的 urlencoded 分区只读字段、不读原始正文。
    if urlencoded {
        form_fields.extend(data.drain(..).filter_map(|entry| {
            let (name, value) = entry.split_once('=')?;
            Some(fluxdb_core::HttpBodyField {
                name: name.to_string(),
                value: value.to_string(),
                enabled: true,
                is_file: false,
                description: String::new(),
            })
        }));
    }
    let body_kind = if !form_fields.is_empty() {
        if urlencoded {
            "urlencoded"
        } else {
            "form_data"
        }
    } else if data.is_empty() {
        "none"
    } else {
        "raw"
    };
    let body = data.join("&");
    let body_language = if body_kind == "raw" {
        let content_type = header_value(&headers, "content-type").unwrap_or("");
        guess_language(&body, content_type)
    } else {
        String::new()
    };
    let method = method.unwrap_or_else(|| {
        if data.is_empty() && form_fields.is_empty() {
            "GET".to_string()
        } else {
            "POST".to_string()
        }
    });
    let name = if let Ok(parsed) = url::Url::parse(&url) {
        format!("{} {}", method, parsed.path())
    } else {
        fallback.to_string()
    };
    Ok(HttpImportBundle {
        format: Some(HttpImportFormat::Curl),
        root_name: fallback.to_string(),
        folders: Vec::new(),
        requests: vec![HttpImportRequest {
            name,
            method,
            url,
            headers,
            body,
            body_kind: body_kind.to_string(),
            body_language,
            body_fields: form_fields,
            path_params: Vec::new(),
            // 单条 cURL 没有目录结构，导入时落到目标文件夹/集合根，不新建文件夹。
            folder_path: Vec::new(),
            sort_order: 0,
        }],
        warnings: Vec::new(),
        server_urls: Vec::new(),
        har_skipped_static: 0,
        har_skipped_non_xhr: 0,
    })
}

/// 拆 cURL 参数：支持单/双引号、反斜杠转义与 `\` / `^` 续行。
fn curl_tokens(text: &str) -> Vec<String> {
    let normalized = text
        .replace("\\\r\n", " ")
        .replace("\\\n", " ")
        .replace("^\r\n", " ")
        .replace("^\n", " ");
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = normalized.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    if let Some(next) = chars.next() {
                        current.push(match next {
                            'n' => '\n',
                            't' => '\t',
                            other => other,
                        });
                    }
                } else {
                    current.push(ch);
                }
            }
            _ => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                ch if ch.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(ch),
            },
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}


#[cfg(test)]
mod http_import_export_tests {
    use super::*;


    #[test]
    fn postman_collection_imports_folders_headers_and_body() {
        let text = r#"{
          "info": {"name": "Demo", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},
          "item": [{
            "name": "Users",
            "item": [{
              "name": "Create",
              "request": {
                "method": "POST",
                "header": [{"key": "X-Trace", "value": "1"}],
                "url": {
                  "raw": "https://api.test/users/:id?active=1",
                  "variable": [{"key": "id", "value": "42", "description": "user id"}]
                },
                "body": {"mode": "raw", "raw": "{\"name\":\"a\"}", "options": {"raw": {"language": "json"}}}
              }
            }]
          }]
        }"#;
        let bundle = parse_http_import(text, "fallback").expect("postman");
        assert_eq!(bundle.format, Some(HttpImportFormat::Postman));
        assert_eq!(bundle.requests.len(), 1);
        let request = &bundle.requests[0];
        assert_eq!(request.folder_path, vec!["Demo", "Users"]);
        assert_eq!(request.url, "https://api.test/users/:id?active=1");
        assert_eq!(request.body_language, "json");
        assert_eq!(request.headers, vec![("X-Trace".to_string(), "1".to_string())]);
        assert_eq!(request.path_params.len(), 1);
        assert_eq!(request.path_params[0].name, "id");
        assert_eq!(request.path_params[0].value, "42");
        assert_eq!(request.path_params[0].description, "user id");
    }

    #[test]
    fn har_and_curl_import_requests() {
        let har = r#"{"log":{"entries":[{"request":{"method":"GET","url":"https://api.test/ping","headers":[{"name":":authority","value":"api.test"},{"name":"Accept","value":"*/*"}]}}]}}"#;
        let bundle = parse_http_import(har, "capture").expect("har");
        assert_eq!(bundle.requests.len(), 1);
        assert_eq!(bundle.requests[0].headers, vec![("Accept".to_string(), "*/*".to_string())]);

        let curl = "curl 'https://api.test/users' -X POST -H 'Content-Type: application/json' --data-raw '{\"name\":\"a\"}'";
        let bundle = parse_http_import(curl, "curl").expect("curl");
        assert_eq!(bundle.requests[0].method, "POST");
        assert_eq!(bundle.requests[0].url, "https://api.test/users");
        assert_eq!(bundle.requests[0].body, r#"{"name":"a"}"#);
        assert_eq!(bundle.requests[0].body_language, "json");

        let curl = "curl https://api.test/form --data-urlencode 'q=a b'";
        let bundle = parse_http_import(curl, "curl").expect("curl urlencoded");
        assert_eq!(bundle.requests[0].body_kind, "urlencoded");
        assert_eq!(bundle.requests[0].body_fields[0].name, "q");
        assert_eq!(bundle.requests[0].body_fields[0].value, "a b");
    }

    #[test]
    fn openapi_imports_server_path_query_and_body() {
        let text = r#"{
          "openapi": "3.0.3",
          "info": {"title": "Pets", "version": "1"},
          "servers": [{"url": "https://api.test/v1"}],
          "paths": {"/pets/{id}": {"get": {
            "summary": "Get pet",
            "tags": ["pets"],
            "parameters": [
              {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}},
              {"name": "verbose", "in": "query", "schema": {"type": "boolean", "default": true}}
            ]
          }}}
        }"#;
        let bundle = parse_http_import(text, "fallback").expect("openapi");
        assert_eq!(bundle.format, Some(HttpImportFormat::OpenApi));
        let request = &bundle.requests[0];
        assert_eq!(request.url, "https://api.test/v1/pets/{id}?verbose=true");
        assert_eq!(request.folder_path, vec!["pets"]);
        assert_eq!(request.method, "GET");
    }

    /// OpenAPI 默认按第一个 tag 分组，title 不再生成根目录。
    #[test]
    fn openapi_import_uses_first_tag_as_folder() {
        let text = r#"{
          "openapi": "3.1.0",
          "info": {"title": "种植导航", "version": "1.0.0"},
          "paths": {"/implant/order/list": {"get": {
            "summary": "订单列表",
            "tags": ["种植导航"]
          }}}
        }"#;
        let bundle = parse_http_import(text, "fallback").expect("openapi");
        assert_eq!(bundle.requests[0].folder_path, vec!["种植导航"]);
    }

    /// 没有 tag 的 OpenAPI 请求直接落到导入目标文件夹，不生成 title 目录。
    #[test]
    fn openapi_without_tag_imports_flat() {
        let text = r#"{
          "openapi": "3.1.0",
          "info": {"title": "Picas API", "version": "1.0.0"},
          "paths": {"/implant/order/list": {"get": {"summary": "订单列表"}}}
        }"#;
        let bundle = parse_http_import(text, "fallback").expect("openapi");
        assert!(bundle.folders.is_empty());
        assert!(bundle.requests[0].folder_path.is_empty());
    }

    #[test]
    fn json_body_override_merges_objects_and_replaces_other_values() {
        let merged = merge_http_json_body(
            r#"{"apiName":"old","page":1,"filter":{"orgID":"a","status":"all"},"tags":["x"]}"#,
            r#"{"apiName":"new","filter":{"orgID":"b"},"tags":["y"],"extra":null}"#,
        )
        .expect("merge");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&merged).expect("valid json"),
            serde_json::json!({
                "apiName": "new",
                "page": 1,
                "filter": { "orgID": "b", "status": "all" },
                "tags": ["y"],
                "extra": null
            })
        );
    }

    #[test]
    fn json_body_override_requires_object_patch_and_valid_base() {
        assert_eq!(
            merge_http_json_body(r#"{"a":1}"#, "[1,2]"),
            Err(HttpJsonBodyMergeError::OverrideNotObject)
        );
        assert!(matches!(
            merge_http_json_body(r#"{"a":1}"#, "{bad"),
            Err(HttpJsonBodyMergeError::OverrideInvalid(_))
        ));
        assert!(matches!(
            merge_http_json_body("{bad", r#"{"a":1}"#),
            Err(HttpJsonBodyMergeError::BaseInvalid(_))
        ));
        assert_eq!(
            merge_http_json_body("", r#"{"a":1}"#).expect("empty base becomes object"),
            r#"{"a":1}"#
        );
    }

    #[test]
    fn custom_script_imports_openapi_output() {
        let script = r#"
return {
  openapi: "3.0.3",
  info: { title: input.fileName, version: "1" },
  paths: { "/from-script": { get: { summary: "From " + input.data.name } } }
};
"#;
        let bundle =
            parse_custom_http_import(script, r#"{"name":"custom"}"#, "custom.json", "fallback")
                .expect("custom import");
        assert_eq!(bundle.format, Some(HttpImportFormat::OpenApi));
        assert_eq!(bundle.requests.len(), 1);
        assert_eq!(bundle.requests[0].name, "From custom");
        assert_eq!(bundle.requests[0].url, "/from-script");
    }

    #[test]
    fn custom_script_rejects_non_openapi_output() {
        let error = parse_custom_http_import(
            "return { openapi: '2.0', paths: {} };",
            "{}",
            "input.json",
            "fallback",
        )
        .err()
        .expect("swagger 2 must be rejected");
        assert!(error.contains("OpenAPI 3.x"), "{error}");

        let error = parse_custom_http_import(
            "return { openapi: '3.0.3' };",
            "{}",
            "input.json",
            "fallback",
        )
        .err()
        .expect("missing paths must be rejected");
        assert!(error.contains("paths"), "{error}");

        let error = parse_custom_http_import(
            "throw new Error('boom');",
            "{}",
            "input.json",
            "fallback",
        )
        .err()
        .expect("script error must surface");
        assert!(error.contains("boom"), "{error}");
    }

    #[test]
    fn yapi_categories_and_form_body_import() {
        let text = r#"{
          "project": {"name": "Shop"},
          "cats": [{"_id": "1", "name": "Orders"}],
          "interfaces": [{
            "title": "Create order",
            "path": "https://api.test/orders",
            "method": "POST",
            "catid": "1",
            "req_headers": [{"name": "X-Token", "value": "t"}],
            "req_body_type": "form",
            "req_body_form": [{"name": "sku", "value": "A1"}]
          }]
        }"#;
        let bundle = parse_http_import(text, "fallback").expect("yapi");
        assert_eq!(bundle.format, Some(HttpImportFormat::YApi));
        let request = &bundle.requests[0];
        assert_eq!(request.folder_path, vec!["Shop", "Orders"]);
        assert_eq!(request.body_kind, "urlencoded");
        assert_eq!(request.body_fields[0].name, "sku");
    }

    #[test]
    fn openapi_servers_option_selects_server_and_exposes_urls() {
        let text = r#"{
          "openapi": "3.0.3",
          "info": {"title": "Pets", "version": "1"},
          "servers": [
            {"url": "https://api.test/v1"},
            {"url": "https://staging.test/v2"}
          ],
          "paths": {"/pets": {"get": {"summary": "List"}}}
        }"#;
        let first = parse_http_import(text, "fallback").expect("openapi default");
        assert_eq!(
            first.server_urls,
            vec!["https://api.test/v1", "https://staging.test/v2"]
        );
        assert_eq!(first.requests[0].url, "https://api.test/v1/pets");
        let second = parse_http_import_with_options(
            text,
            "fallback",
            HttpImportParseOptions {
                server_index: 1,
                ..Default::default()
            },
        )
        .expect("openapi second server");
        assert_eq!(second.requests[0].url, "https://staging.test/v2/pets");
        let fallback = parse_http_import_with_options(
            text,
            "fallback",
            HttpImportParseOptions {
                server_index: 9,
                ..Default::default()
            },
        )
        .expect("openapi out of range");
        assert_eq!(fallback.requests[0].url, "https://api.test/v1/pets");
    }

    #[test]
    fn har_filters_skip_static_and_non_xhr_entries() {
        let text = r#"{
          "log": {"entries": [
            {"_resourceType": "xhr", "request": {"method": "GET", "url": "https://api.test/users", "headers": []}},
            {"_resourceType": "fetch", "request": {"method": "POST", "url": "https://api.test/orders", "headers": []}},
            {"_resourceType": "image", "request": {"method": "GET", "url": "https://api.test/logo.png", "headers": []}},
            {"_resourceType": "document", "request": {"method": "GET", "url": "https://api.test/", "headers": []}},
            {"request": {"method": "GET", "url": "https://api.test/app.js", "headers": []}},
            {"request": {"method": "GET", "url": "https://api.test/feed", "headers": [{"name": "Accept", "value": "application/json"}]}}
          ]}
        }"#;
        let unfiltered = parse_http_import(text, "capture").expect("har unfiltered");
        assert_eq!(unfiltered.requests.len(), 6);
        let filtered = parse_http_import_with_options(
            text,
            "capture",
            HttpImportParseOptions {
                har_only_xhr: true,
                har_skip_static: true,
                ..Default::default()
            },
        )
        .expect("har filtered");
        let urls: Vec<&str> = filtered
            .requests
            .iter()
            .map(|request| request.url.as_str())
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://api.test/users",
                "https://api.test/orders",
                "https://api.test/feed"
            ]
        );
        assert_eq!(filtered.har_skipped_static, 2);
        assert_eq!(filtered.har_skipped_non_xhr, 1);
    }
}
