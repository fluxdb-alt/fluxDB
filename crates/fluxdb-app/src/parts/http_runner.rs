// HTTP 请求工具共享执行层：内部 Agent 与对外 MCP 复用同一套已保存请求
// 解析、授权范围判定与发送边界；不保存、不记录明文凭据。
//
// 安全边界：
// - 只执行已保存请求，不接受任意 URL；
// - 脚本（请求/文件夹）与本地文件上传（binary 正文、form-data 文件字段）不支持；
// - 单次响应正文预览、超时与等待均有上限；
// - 搜索/描述/审计只返回脱敏元数据，不返回请求头值、请求体、鉴权字段或原始凭据。

/// 工具响应正文预览上限：足够模型判断结构，避免把大响应或敏感数据整体带入上下文。
pub const HTTP_TOOL_RESPONSE_PREVIEW_LIMIT: usize = 16 * 1024;
/// 工具单次请求等待上限；用户配置为 0（不超时）或更大值时收敛到此值。
pub const HTTP_TOOL_TIMEOUT_CAP_MS: u64 = 30_000;
/// 集合根级共享配置与根授权使用的稳定标识。
pub const HTTP_TOOL_ROOT_ID: &str = "__collection_root__";

/// 一条 MCP HTTP 文件夹授权。`allows_write` 已结合全局写入策略解析。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpSourceGrant {
    pub folder_id: String,
    pub allows_write: bool,
}

/// 工具可见的已保存请求范围。内部 Agent 不受限；MCP 仅限已授权文件夹子树。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpToolScope {
    Unrestricted,
    Scoped(Vec<HttpSourceGrant>),
}

impl HttpToolScope {
    pub fn unrestricted() -> Self {
        Self::Unrestricted
    }

    pub fn scoped(grants: Vec<HttpSourceGrant>) -> Self {
        Self::Scoped(grants)
    }

    pub fn is_unrestricted(&self) -> bool {
        matches!(self, Self::Unrestricted)
    }

    /// 请求命中授权范围时返回该请求可写性（`Some(allows_write)`）；未授权返回 `None`。
    ///
    /// 文件夹授权覆盖整棵子树；更深层的授权覆盖外层策略（根授权覆盖整个集合）。
    pub fn allows_request(
        &self,
        saved: &fluxdb_core::SavedHttpRequest,
        folders: &[fluxdb_core::HttpFolder],
    ) -> Option<bool> {
        match self {
            Self::Unrestricted => Some(true),
            Self::Scoped(grants) => {
                let mut chain = vec![HTTP_TOOL_ROOT_ID.to_string()];
                chain.extend(
                    http_tool_folder_chain(folders, saved.folder_id.as_deref())
                        .into_iter()
                        .map(|(id, _)| id),
                );
                let mut allowed: Option<bool> = None;
                for folder_id in chain {
                    if let Some(grant) = grants.iter().find(|grant| grant.folder_id == folder_id) {
                        allowed = Some(grant.allows_write);
                    }
                }
                allowed
            }
        }
    }
}

/// 工具侧受控错误（映射到回执的 `code` / `message`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRunError {
    pub code: &'static str,
    pub message: String,
}

impl HttpRunError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// 从存储读取一次请求执行所需的全部 HTTP 配置。
///
/// 含 cookie、全局参数与文件夹鉴权等敏感数据，不派生 `Debug`。
pub struct HttpStoreData {
    pub settings: fluxdb_core::Settings,
    pub folders: Vec<fluxdb_core::HttpFolder>,
    pub folder_settings: BTreeMap<String, fluxdb_core::HttpFolderSettings>,
    pub requests: Vec<fluxdb_core::SavedHttpRequest>,
    pub cookies: Vec<fluxdb_core::HttpCookie>,
    pub global_params: Vec<fluxdb_core::HttpGlobalParam>,
}

impl HttpStoreData {
    pub fn load(storage: &fluxdb_storage::FileStorage) -> fluxdb_core::Result<Self> {
        Ok(Self {
            settings: storage.load_settings()?,
            folders: storage.load_http_folders()?,
            folder_settings: storage.load_http_folder_settings()?,
            requests: storage.load_http_saved_requests()?,
            cookies: storage.load_http_cookies()?,
            global_params: storage.load_http_global_params()?,
        })
    }
}

/// 已解析、可发送的一次请求。含鉴权字段与真实 URL，不派生 `Debug`。
pub struct HttpPreparedRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: String,
    pub body: Vec<u8>,
    pub auth: Option<HttpAuthConfig>,
    pub transport: fluxdb_core::HttpTransportSettings,
}

/// 文件夹完整路径（最外层 → 当前），损坏数据出现环时提前停止。
pub fn http_tool_folder_chain(
    folders: &[fluxdb_core::HttpFolder],
    folder: Option<&str>,
) -> Vec<(String, String)> {
    let mut parts = Vec::new();
    let mut current = folder;
    while let Some(id) = current {
        let Some(found) = folders.iter().find(|folder| folder.id == id) else {
            break;
        };
        if parts.iter().any(|(seen, _)| seen == &found.id) {
            break;
        }
        parts.push((found.id.clone(), found.name.clone()));
        current = found.parent_id.as_deref();
    }
    parts.reverse();
    parts
}

/// 文件夹路径展示文本（`父/子`）；根级返回空串。
pub fn http_tool_folder_path(
    folders: &[fluxdb_core::HttpFolder],
    folder: Option<&str>,
) -> String {
    http_tool_folder_chain(folders, folder)
        .into_iter()
        .map(|(_, name)| name)
        .collect::<Vec<_>>()
        .join("/")
}

fn http_tool_folder_inheritance_chain(
    folders: &[fluxdb_core::HttpFolder],
    folder: Option<&str>,
) -> Vec<String> {
    let mut ids = vec![HTTP_TOOL_ROOT_ID.to_string()];
    for (id, _) in http_tool_folder_chain(folders, folder) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

fn http_tool_parse_header_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, value) = line.split_once(':')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some((name.to_string(), value.trim().to_string()))
        })
        .collect()
}

fn http_tool_parse_variable_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                return None;
            }
            let (name, value) = line.split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some((name.to_string(), value.trim().to_string()))
        })
        .collect()
}

fn http_tool_inherited_folder_variables(
    chain: &[String],
    folder_settings: &BTreeMap<String, fluxdb_core::HttpFolderSettings>,
) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for folder_id in chain {
        let Some(settings) = folder_settings.get(folder_id) else {
            continue;
        };
        for (name, value) in http_tool_parse_variable_lines(&settings.variables) {
            vars.insert(name, value);
        }
    }
    vars
}

fn http_tool_inherited_headers(
    chain: &[String],
    folder_settings: &BTreeMap<String, fluxdb_core::HttpFolderSettings>,
    headers: &str,
) -> String {
    let request_headers = http_tool_parse_header_lines(headers);
    let mut inherited: Vec<(String, String)> = Vec::new();
    for folder_id in chain {
        let Some(settings) = folder_settings.get(folder_id) else {
            continue;
        };
        for (name, value) in http_tool_parse_header_lines(&settings.headers) {
            if let Some(existing) = inherited
                .iter_mut()
                .find(|(current, _)| current.eq_ignore_ascii_case(&name))
            {
                *existing = (name, value);
            } else {
                inherited.push((name, value));
            }
        }
    }
    inherited.retain(|(name, _)| {
        !request_headers
            .iter()
            .any(|(current, _)| current.eq_ignore_ascii_case(name))
    });
    if inherited.is_empty() {
        return headers.to_string();
    }
    let mut merged = headers.trim_end().to_string();
    for (name, value) in inherited {
        if !merged.is_empty() {
            merged.push('\n');
        }
        merged.push_str(&name);
        merged.push_str(": ");
        merged.push_str(&value);
    }
    merged
}

fn http_tool_url_is_absolute(text: &str) -> bool {
    let text = text.trim_start();
    let lower = text.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || text.starts_with("{{")
}

fn http_tool_join_host_path(host: &str, path: &str) -> String {
    let host = host.trim().trim_end_matches('/');
    let host = if host.is_empty() || host.contains("://") || host.starts_with("{{") {
        host.to_string()
    } else {
        format!("https://{host}")
    };
    let path = path.trim();
    if path.is_empty() {
        return host;
    }
    if path.starts_with('/') {
        format!("{host}{path}")
    } else {
        format!("{host}/{path}")
    }
}

fn http_tool_url_path_range(url: &str) -> std::ops::Range<usize> {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let start = match url.find("://") {
        Some(scheme_end) if scheme_end < end => {
            let host_start = scheme_end + 3;
            url[host_start..end]
                .find('/')
                .map(|offset| host_start + offset)
                .unwrap_or(end)
        }
        _ => 0,
    };
    start..end
}

fn http_tool_path_variable_spans(url: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let range = http_tool_url_path_range(url);
    let mut spans = Vec::new();
    let mut start = range.start;
    while start < range.end {
        let end = url[start..range.end]
            .find('/')
            .map(|offset| start + offset)
            .unwrap_or(range.end);
        let segment = &url[start..end];
        if let Some(name) = segment.strip_prefix(':')
            && !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        {
            spans.push((start..end, name.to_string()));
        }
        start = if end < range.end { end + 1 } else { range.end };
    }
    spans
}

fn http_tool_path_variable_names(url: &str) -> Vec<String> {
    let mut names = Vec::new();
    for (_, name) in http_tool_path_variable_spans(url) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn http_tool_encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn http_tool_apply_path_variables(
    url: &str,
    values: &BTreeMap<String, String>,
) -> String {
    let spans = http_tool_path_variable_spans(url);
    if spans.is_empty() {
        return url.to_string();
    }
    let mut updated = String::with_capacity(url.len());
    let mut last = 0;
    for (range, name) in spans {
        updated.push_str(&url[last..range.start]);
        match values.get(&name) {
            Some(value) => updated.push_str(value),
            None => updated.push_str(&url[range.clone()]),
        }
        last = range.end;
    }
    updated.push_str(&url[last..]);
    updated
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HttpToolBodyKind {
    None,
    Raw,
    Urlencoded,
    FormData,
    Binary,
}

impl HttpToolBodyKind {
    fn parse(value: &str) -> Self {
        match value {
            "none" => Self::None,
            "urlencoded" => Self::Urlencoded,
            "form_data" => Self::FormData,
            "binary" => Self::Binary,
            _ => Self::Raw,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HttpToolRawLanguage {
    Json,
    Text,
    Xml,
    Html,
    JavaScript,
}

impl HttpToolRawLanguage {
    fn parse(value: &str) -> Self {
        match value {
            "text" => Self::Text,
            "xml" => Self::Xml,
            "html" => Self::Html,
            "javascript" => Self::JavaScript,
            _ => Self::Json,
        }
    }

    fn content_type(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Text => "text/plain",
            Self::Xml => "application/xml",
            Self::Html => "text/html",
            Self::JavaScript => "application/javascript",
        }
    }
}

fn http_tool_multipart_boundary() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("----FluxDBBoundary{nanos:016x}")
}

fn http_tool_multipart_disposition(name: &str) -> String {
    let name = name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n")
}

/// 与工作台一致的正文序列化；文件上传类型已在调用前拒绝。
fn http_tool_body_payload(
    kind: HttpToolBodyKind,
    language: HttpToolRawLanguage,
    body: &str,
    fields: &[(String, String)],
) -> (String, Option<String>) {
    match kind {
        HttpToolBodyKind::None => (String::new(), None),
        HttpToolBodyKind::Raw => {
            if body.is_empty() {
                (String::new(), None)
            } else {
                (body.to_string(), Some(language.content_type().to_string()))
            }
        }
        HttpToolBodyKind::Urlencoded => {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (name, value) in fields {
                serializer.append_pair(name, value);
            }
            let body = serializer.finish();
            let content_type =
                (!body.is_empty()).then(|| "application/x-www-form-urlencoded".to_string());
            (body, content_type)
        }
        HttpToolBodyKind::Binary => (String::new(), None),
        HttpToolBodyKind::FormData => {
            if fields.is_empty() {
                return (String::new(), None);
            }
            let boundary = http_tool_multipart_boundary();
            let mut body = String::new();
            for (name, value) in fields {
                body.push_str(&format!("--{boundary}\r\n"));
                body.push_str(&http_tool_multipart_disposition(name));
                body.push_str(value);
                body.push_str("\r\n");
            }
            body.push_str(&format!("--{boundary}--\r\n"));
            (
                body,
                Some(format!("multipart/form-data; boundary={boundary}")),
            )
        }
    }
}

pub fn http_tool_request_has_scripts(
    saved: &fluxdb_core::SavedHttpRequest,
    chain: &[String],
    folder_settings: &BTreeMap<String, fluxdb_core::HttpFolderSettings>,
) -> bool {
    !saved.pre_request_source.trim().is_empty()
        || !saved.post_response_source.trim().is_empty()
        || saved.pre_request_scripts.iter().any(|script| script.enabled)
        || saved.post_response_scripts.iter().any(|script| script.enabled)
        || chain.iter().any(|folder_id| {
            folder_settings.get(folder_id).is_some_and(|settings| {
                !settings.pre_request_source.trim().is_empty()
                    || !settings.post_response_source.trim().is_empty()
            })
        })
}

pub fn http_tool_request_has_file_body(saved: &fluxdb_core::SavedHttpRequest) -> bool {
    let kind = HttpToolBodyKind::parse(&saved.body_kind);
    kind == HttpToolBodyKind::Binary
        || (kind == HttpToolBodyKind::FormData
            && saved
                .body_fields
                .iter()
                .any(|field| field.enabled && field.is_file))
}

fn http_tool_auth_config(
    saved: &fluxdb_core::SavedHttpRequest,
    chain: &[String],
    folder_settings: &BTreeMap<String, fluxdb_core::HttpFolderSettings>,
) -> HttpAuthConfig {
    let kind = if saved.auth_kind.trim().is_empty() {
        HttpAuthKind::Inherit
    } else {
        HttpAuthKind::from_str(&saved.auth_kind)
    };
    let build = |kind: HttpAuthKind, fields: &BTreeMap<String, String>| {
        let mut config = HttpAuthConfig::new(kind);
        for spec in http_auth_field_specs(kind) {
            config.fields.insert(
                spec.key.to_string(),
                fields
                    .get(spec.key)
                    .cloned()
                    .unwrap_or_else(|| spec.default.to_string()),
            );
        }
        config
    };
    if kind == HttpAuthKind::Inherit {
        for folder_id in chain.iter().rev() {
            let Some(settings) = folder_settings.get(folder_id) else {
                continue;
            };
            let folder_kind = if settings.auth_kind.trim().is_empty() {
                HttpAuthKind::Inherit
            } else {
                HttpAuthKind::from_str(&settings.auth_kind)
            };
            if folder_kind == HttpAuthKind::Inherit {
                continue;
            }
            return build(folder_kind, &settings.auth_fields);
        }
        return HttpAuthConfig::new(HttpAuthKind::None);
    }
    build(kind, &saved.auth_fields)
}

pub fn http_tool_auth_kind_label(
    saved: &fluxdb_core::SavedHttpRequest,
    chain: &[String],
    folder_settings: &BTreeMap<String, fluxdb_core::HttpFolderSettings>,
) -> String {
    http_tool_auth_config(saved, chain, folder_settings)
        .kind
        .as_str()
        .to_string()
}

fn http_tool_env_base_url(settings: &fluxdb_core::Settings, id: Option<&str>) -> String {
    id.and_then(|id| {
        settings
            .http_environments
            .iter()
            .find(|env| env.id == id)
            .map(|env| env.base_url.trim().to_string())
    })
    .unwrap_or_default()
}

fn http_tool_request_environment(
    saved: &fluxdb_core::SavedHttpRequest,
    settings: &fluxdb_core::Settings,
) -> Option<String> {
    saved
        .environment_id
        .clone()
        .filter(|id| settings.http_environments.iter().any(|env| &env.id == id))
        .or_else(|| settings.http_active_environment_id.clone())
}

/// 解析本次调用的环境选择：显式 `environment` 优先（id 或唯一名称），否则沿用
/// 请求绑定环境/当前激活环境。只返回内存中的环境 id，不修改任何持久化状态。
fn http_tool_resolve_environment(
    saved: &fluxdb_core::SavedHttpRequest,
    settings: &fluxdb_core::Settings,
    environment: Option<&str>,
) -> std::result::Result<Option<String>, HttpRunError> {
    let Some(selector) = environment.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(http_tool_request_environment(saved, settings));
    };
    http_tool_resolve_environment_selector(settings, selector).map(Some)
}

/// 按环境 id 或唯一名称解析环境选择；重名时必须使用 id。
fn http_tool_resolve_environment_selector(
    settings: &fluxdb_core::Settings,
    selector: &str,
) -> std::result::Result<String, HttpRunError> {
    let selector = selector.trim();
    if let Some(env) = settings
        .http_environments
        .iter()
        .find(|env| env.id == selector)
    {
        return Ok(env.id.clone());
    }
    let mut matches = settings
        .http_environments
        .iter()
        .filter(|env| env.name.trim() == selector);
    let first = matches.next();
    match (first, matches.next()) {
        (Some(env), None) => Ok(env.id.clone()),
        (Some(_), Some(_)) => Err(HttpRunError::new(
            "environment_ambiguous",
            format!("存在多个同名环境 {selector}，请改用环境 id"),
        )),
        (None, _) => Err(HttpRunError::new(
            "environment_not_found",
            format!("找不到环境 {selector}"),
        )),
    }
}

/// 环境元数据列表：只暴露 id、名称、是否当前激活与脱敏后的 base URL，不含变量值。
fn http_tool_environment_list(settings: &fluxdb_core::Settings) -> Vec<serde_json::Value> {
    settings
        .http_environments
        .iter()
        .map(|env| {
            serde_json::json!({
                "id": env.id,
                "name": env.name,
                "is_active": settings.http_active_environment_id.as_deref() == Some(env.id.as_str()),
                "base_url": http_tool_redact_url(env.base_url.trim()),
            })
        })
        .collect()
}

fn http_tool_resolve_global_params(
    params: &[fluxdb_core::HttpGlobalParam],
    vars: &BTreeMap<String, String>,
) -> Vec<fluxdb_core::HttpGlobalParam> {
    params
        .iter()
        .map(|param| {
            let mut param = param.clone();
            if param.enabled {
                for text in [&mut param.name, &mut param.value] {
                    *text = resolve_http_env_template_lossy(text, vars);
                }
            }
            param
        })
        .collect()
}

fn http_tool_url_parts(url: &str) -> Option<(String, String, String)> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let scheme = parsed.scheme().to_ascii_lowercase();
    let path = parsed.path().to_string();
    Some((scheme, host, path))
}

fn http_tool_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn http_tool_cookie_matches(
    cookie: &fluxdb_core::HttpCookie,
    scheme: &str,
    host: &str,
    path: &str,
) -> bool {
    if cookie.expires_at_ms != 0 && cookie.expires_at_ms <= http_tool_now_ms() {
        return false;
    }
    if cookie.secure && scheme != "https" {
        return false;
    }
    let domain_matches =
        cookie.domain == host || host.strip_suffix(&format!(".{}", cookie.domain)).is_some();
    if !domain_matches {
        return false;
    }
    cookie.path == "/"
        || path == cookie.path
        || path.starts_with(&format!("{}/", cookie.path.trim_end_matches('/')))
}

fn http_tool_cookie_header(url: &str, cookies: &[fluxdb_core::HttpCookie]) -> String {
    let Some((scheme, host, path)) = http_tool_url_parts(url) else {
        return String::new();
    };
    let mut pairs = Vec::new();
    for cookie in cookies {
        if http_tool_cookie_matches(cookie, &scheme, &host, &path) {
            pairs.push(format!("{}={}", cookie.name, cookie.value));
        }
    }
    pairs.join("; ")
}

fn http_tool_has_header(headers: &str, name: &str) -> bool {
    headers.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case(name))
    })
}

/// 将已保存请求展开为可发送快照；语义与工作台「发送」一致，同时执行工具安全约束。
pub fn http_tool_prepare_request(
    saved: &fluxdb_core::SavedHttpRequest,
    data: &HttpStoreData,
    scope: &HttpToolScope,
    environment: Option<&str>,
) -> std::result::Result<HttpPreparedRequest, HttpRunError> {
    let method = HttpMethod::parse(&saved.method).ok_or_else(|| {
        HttpRunError::new(
            "invalid_request_method",
            format!("请求 {} 的 HTTP 方法无效", saved.id),
        )
    })?;
    if saved.is_websocket() || saved.kind.trim() == "websocket" {
        return Err(HttpRunError::new(
            "unsupported_request_kind",
            "WebSocket 请求不支持通过工具发送",
        ));
    }
    let allowed_write = scope.allows_request(saved, &data.folders);
    match allowed_write {
        None => {
            return Err(HttpRunError::new(
                "not_authorized",
                format!("请求 {} 不在当前授权范围内", saved.id),
            ));
        }
        Some(false)
            if !matches!(
                method,
                HttpMethod::Get | HttpMethod::Head | HttpMethod::Options
            ) =>
        {
            return Err(HttpRunError::new(
                "write_disabled",
                "当前授权范围只允许只读请求（GET/HEAD/OPTIONS）",
            ));
        }
        Some(_) => {}
    }
    let chain = http_tool_folder_inheritance_chain(&data.folders, saved.folder_id.as_deref());
    if http_tool_request_has_scripts(saved, &chain, &data.folder_settings) {
        return Err(HttpRunError::new(
            "scripts_unsupported",
            "该请求或其文件夹配置了脚本；工具只发送已保存请求，不执行脚本",
        ));
    }
    if http_tool_request_has_file_body(saved) {
        return Err(HttpRunError::new(
            "file_body_unsupported",
            "该请求包含本地文件上传或二进制文件正文，工具不支持读取本机文件",
        ));
    }

    let env_id = http_tool_resolve_environment(saved, &data.settings, environment)?;
    let env_vars = env_id
        .as_deref()
        .and_then(|id| {
            data.settings
                .http_environments
                .iter()
                .find(|env| env.id == id)
        })
        .map(http_environment_variables)
        .unwrap_or_default();
    let mut vars = http_tool_inherited_folder_variables(&chain, &data.folder_settings);
    vars.extend(env_vars);

    let raw_url = saved.url.trim().to_string();
    if raw_url.is_empty() {
        return Err(HttpRunError::new("url_missing", "请求 URL 为空"));
    }
    let target = if http_tool_url_is_absolute(&raw_url) {
        raw_url
    } else {
        let host = saved
            .host_override
            .clone()
            .unwrap_or_else(|| http_tool_env_base_url(&data.settings, env_id.as_deref()));
        if host.trim().is_empty() {
            return Err(HttpRunError::new(
                "host_missing",
                "请求路径缺少 Host，且当前环境未配置前置 URL",
            ));
        }
        http_tool_join_host_path(&host, &raw_url)
    };

    let body_kind = HttpToolBodyKind::parse(&saved.body_kind);
    let body_language = HttpToolRawLanguage::parse(&saved.body_language);
    let fields: Vec<fluxdb_core::HttpBodyField> = saved
        .body_fields
        .iter()
        .filter(|field| field.enabled)
        .cloned()
        .collect();
    let mut dynamic_cache = BTreeMap::new();
    let mut resolve = |text: &str| {
        let env_resolved = resolve_http_env_template_lossy(text, &vars);
        resolve_http_dynamic_variables(&env_resolved, &mut dynamic_cache)
    };

    let path_names = http_tool_path_variable_names(&target);
    let mut path_values = BTreeMap::new();
    let mut missing = Vec::new();
    for name in &path_names {
        let value = saved
            .path_params
            .iter()
            .find(|param| &param.name == name)
            .map(|param| param.value.clone())
            .unwrap_or_default();
        if value.trim().is_empty() {
            missing.push(name.clone());
            continue;
        }
        path_values.insert(name.clone(), http_tool_encode_path_segment(&resolve(&value)));
    }
    if !missing.is_empty() {
        return Err(HttpRunError::new(
            "path_variables_missing",
            format!("URL 路径变量缺少取值：{}", missing.join(", ")),
        ));
    }
    let url = resolve(&http_tool_apply_path_variables(&target, &path_values));
    let mut headers = resolve(&http_tool_inherited_headers(
        &chain,
        &data.folder_settings,
        &saved.headers,
    ));
    let (body_text, content_type) = if method.supports_body() {
        let pairs = fields
            .iter()
            .map(|field| (resolve(&field.name), resolve(&field.value)))
            .collect::<Vec<_>>();
        let raw_body = if body_kind == HttpToolBodyKind::Raw {
            resolve(&saved.body)
        } else {
            saved.body.clone()
        };
        http_tool_body_payload(body_kind, body_language, &raw_body, &pairs)
    } else {
        (String::new(), None)
    };
    if let Some(content_type) = content_type
        && matches!(
            method,
            HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch
        )
        && !http_tool_has_header(&headers, "content-type")
    {
        headers = if headers.trim().is_empty() {
            format!("Content-Type: {content_type}")
        } else {
            format!("{headers}\nContent-Type: {content_type}")
        };
    }
    let mut transport = saved.transport.effective(&data.settings.http_network);
    transport.timeout_ms = if transport.timeout_ms == 0 {
        HTTP_TOOL_TIMEOUT_CAP_MS
    } else {
        transport.timeout_ms.min(HTTP_TOOL_TIMEOUT_CAP_MS)
    };
    if transport.use_cookie_jar {
        let cookie_header = http_tool_cookie_header(&url, &data.cookies);
        let has_cookie_header = headers
            .lines()
            .any(|line| line.trim_start().to_ascii_lowercase().starts_with("cookie:"));
        if !cookie_header.is_empty() && !has_cookie_header {
            headers = if headers.trim().is_empty() {
                format!("Cookie: {cookie_header}")
            } else {
                format!("{headers}\nCookie: {cookie_header}")
            };
        }
    }
    let global_params = http_tool_resolve_global_params(&data.global_params, &vars);
    let (url, headers, body_text) =
        apply_http_global_params(&url, &headers, &body_text, &global_params);
    let auth = Some(http_tool_auth_config(saved, &chain, &data.folder_settings));
    Ok(HttpPreparedRequest {
        method,
        url,
        headers,
        body: body_text.into_bytes(),
        auth,
        transport,
    })
}

/// 脱敏判定：请求头 / 查询参数 / Cookie 名称命中敏感关键字时不返回原值。
fn http_tool_is_sensitive_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    [
        "auth",
        "cookie",
        "token",
        "secret",
        "key",
        "password",
        "passwd",
        "credential",
        "signature",
        "session",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn http_tool_redact_query_pair(name: &str, value: &str) -> (String, String) {
    if http_tool_is_sensitive_name(name) {
        (name.to_string(), "[REDACTED]".to_string())
    } else {
        (name.to_string(), value.to_string())
    }
}

/// URL 脱敏：去掉 userinfo 与敏感查询参数值，保留主机/路径便于模型识别目标。
pub fn http_tool_redact_url(raw: &str) -> String {
    if let Ok(mut parsed) = url::Url::parse(raw) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
        }
        if parsed.query().is_some() {
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(name, value)| http_tool_redact_query_pair(&name, &value))
                .collect();
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (name, value) in &pairs {
                serializer.append_pair(name, value);
            }
            parsed.set_query(Some(&serializer.finish()));
        }
        parsed.set_fragment(None);
        return parsed.to_string();
    }
    // 模板或相对路径无法被 url 解析：手工处理 userinfo 与 query。
    let mut text = raw.to_string();
    if let Some(scheme_end) = text.find("://") {
        let host_start = scheme_end + 3;
        if let Some(at) = text[host_start..].find('@') {
            let userinfo_end = host_start + at;
            if !text[host_start..userinfo_end].is_empty() {
                text.replace_range(host_start..userinfo_end, "[REDACTED]");
            }
        }
    }
    if let Some(query_start) = text.find('?') {
        let fragment_start = text[query_start..]
            .find('#')
            .map(|offset| query_start + offset)
            .unwrap_or(text.len());
        let query = text[query_start + 1..fragment_start].to_string();
        let redacted = query
            .split('&')
            .map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                let (name, value) = http_tool_redact_query_pair(name, value);
                if pair.contains('=') {
                    format!("{name}={value}")
                } else {
                    name
                }
            })
            .collect::<Vec<_>>()
            .join("&");
        text.replace_range(query_start + 1..fragment_start, &redacted);
    }
    if let Some(fragment) = text.find('#') {
        text.truncate(fragment);
    }
    text
}

/// 单个请求/响应头值脱敏：敏感头统一替换为 `[REDACTED]`。
pub fn http_tool_redact_header_value(name: &str, value: &str) -> String {
    if http_tool_is_sensitive_name(name) {
        "[REDACTED]".to_string()
    } else {
        value.to_string()
    }
}

pub fn http_tool_redact_headers(headers: &[(String, String)]) -> Vec<serde_json::Value> {
    headers
        .iter()
        .map(|(name, value)| {
            serde_json::json!({
                "name": name,
                "value": http_tool_redact_header_value(name, value),
            })
        })
        .collect()
}

/// 原始请求头文本脱敏：保留普通头，敏感头值替换为 `[REDACTED]`。
pub fn http_tool_redact_headers_text(text: &str) -> String {
    http_tool_parse_header_lines(text)
        .into_iter()
        .map(|(name, value)| {
            format!(
                "{name}: {}",
                http_tool_redact_header_value(&name, &value)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn http_tool_preview_body(body: &str) -> (String, bool) {
    if body.len() <= HTTP_TOOL_RESPONSE_PREVIEW_LIMIT {
        return (body.to_string(), false);
    }
    let mut end = HTTP_TOOL_RESPONSE_PREVIEW_LIMIT;
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    (body[..end].to_string(), true)
}

/// 请求元数据描述：不包含请求头值、请求体正文、鉴权字段值或解析后的环境变量值。
pub fn http_tool_describe_request(
    saved: &fluxdb_core::SavedHttpRequest,
    data: &HttpStoreData,
    scope: &HttpToolScope,
    environment: Option<&str>,
) -> std::result::Result<serde_json::Value, HttpRunError> {
    let Some(allows_write) = scope.allows_request(saved, &data.folders) else {
        return Err(HttpRunError::new(
            "not_authorized",
            format!("请求 {} 不在当前授权范围内", saved.id),
        ));
    };
    let effective_environment_id =
        http_tool_resolve_environment(saved, &data.settings, environment)?;
    let chain = http_tool_folder_inheritance_chain(&data.folders, saved.folder_id.as_deref());
    let method = HttpMethod::parse(&saved.method);
    let write_required = method.is_some_and(|method| {
        !matches!(
            method,
            HttpMethod::Get | HttpMethod::Head | HttpMethod::Options
        )
    });
    let has_scripts = http_tool_request_has_scripts(saved, &chain, &data.folder_settings);
    let has_file_body = http_tool_request_has_file_body(saved);
    let websocket = saved.is_websocket() || saved.kind.trim() == "websocket";
    let send_blocked_reason = if websocket {
        Some("unsupported_request_kind")
    } else if method.is_none() {
        Some("invalid_request_method")
    } else if has_scripts {
        Some("scripts_unsupported")
    } else if has_file_body {
        Some("file_body_unsupported")
    } else if write_required && !allows_write {
        Some("write_disabled")
    } else {
        None
    };
    let path_variables = http_tool_path_variable_names(saved.url.trim())
        .into_iter()
        .map(|name| {
            let filled = saved
                .path_params
                .iter()
                .find(|param| param.name == name)
                .is_some_and(|param| !param.value.trim().is_empty());
            serde_json::json!({ "name": name, "filled": filled })
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({
        "request_id": saved.id,
        "name": saved.name,
        "kind": if websocket { "websocket" } else { "http" },
        "method": saved.method.trim().to_ascii_uppercase(),
        "url": http_tool_redact_url(saved.url.trim()),
        "folder_id": saved.folder_id,
        "folder_path": http_tool_folder_path(&data.folders, saved.folder_id.as_deref()),
        "environment_id": saved.environment_id,
        "effective_environment_id": effective_environment_id,
        "environments": http_tool_environment_list(&data.settings),
        "body_kind": match HttpToolBodyKind::parse(&saved.body_kind) {
            HttpToolBodyKind::None => "none",
            HttpToolBodyKind::Raw => "raw",
            HttpToolBodyKind::Urlencoded => "urlencoded",
            HttpToolBodyKind::FormData => "form_data",
            HttpToolBodyKind::Binary => "binary",
        },
        "body_language": saved.body_language,
        "body_field_count": saved.body_fields.iter().filter(|field| field.enabled).count(),
        "header_count": http_tool_parse_header_lines(&saved.headers).len(),
        "auth_kind": http_tool_auth_kind_label(saved, &chain, &data.folder_settings),
        "has_scripts": has_scripts,
        "has_file_body": has_file_body,
        "path_variables": path_variables,
        "requires_write": write_required,
        "write_allowed": allows_write,
        "can_send": send_blocked_reason.is_none(),
        "send_blocked_reason": send_blocked_reason,
    }))
}

/// 搜索已授权请求：按名称/方法/脱敏 URL/文件夹/ID 过滤，只返回公开元数据。
pub fn http_tool_search_requests(
    data: &HttpStoreData,
    scope: &HttpToolScope,
    query: &str,
    limit: usize,
) -> serde_json::Value {
    let needle = query.trim().to_lowercase();
    let limit = limit.clamp(1, 50);
    let mut items: Vec<&fluxdb_core::SavedHttpRequest> = data
        .requests
        .iter()
        .filter(|saved| scope.allows_request(saved, &data.folders).is_some())
        .filter(|saved| {
            if needle.is_empty() {
                return true;
            }
            let folder_path = http_tool_folder_path(&data.folders, saved.folder_id.as_deref());
            let url = http_tool_redact_url(saved.url.trim());
            saved.id.to_lowercase().contains(&needle)
                || saved.name.to_lowercase().contains(&needle)
                || saved.method.to_lowercase().contains(&needle)
                || url.to_lowercase().contains(&needle)
                || folder_path.to_lowercase().contains(&needle)
        })
        .collect();
    items.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    let total = items.len();
    let results = items
        .into_iter()
        .take(limit)
        .map(|saved| {
            let chain =
                http_tool_folder_inheritance_chain(&data.folders, saved.folder_id.as_deref());
            let has_scripts = http_tool_request_has_scripts(saved, &chain, &data.folder_settings);
            let has_file_body = http_tool_request_has_file_body(saved);
            serde_json::json!({
                "request_id": saved.id,
                "name": saved.name,
                "method": saved.method.trim().to_ascii_uppercase(),
                "kind": if saved.is_websocket() { "websocket" } else { "http" },
                "url": http_tool_redact_url(saved.url.trim()),
                "folder_path": http_tool_folder_path(&data.folders, saved.folder_id.as_deref()),
                "can_send": !saved.is_websocket()
                    && HttpMethod::parse(&saved.method).is_some()
                    && !has_scripts
                    && !has_file_body,
                "blocked_reason": if saved.is_websocket() {
                    Some("unsupported_request_kind")
                } else if HttpMethod::parse(&saved.method).is_none() {
                    Some("invalid_request_method")
                } else if has_scripts {
                    Some("scripts_unsupported")
                } else if has_file_body {
                    Some("file_body_unsupported")
                } else {
                    None
                },
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "query": query,
        "total": total,
        "count": results.len(),
        "environments": http_tool_environment_list(&data.settings),
        "results": results,
    })
}

fn http_tool_user_error(error: UserFacingError) -> HttpRunError {
    HttpRunError::new("request_failed", error.message)
}

/// 执行已解析请求；超时与取消检查通过流式接口接入，最终只返回受控快照。
pub fn http_tool_execute_request(
    prepared: &HttpPreparedRequest,
    cancel: &fluxdb_core::CancelFlag,
) -> std::result::Result<HttpResponseState, HttpRunError> {
    if cancel.is_cancelled() {
        return Err(HttpRunError::new("cancelled", "HTTP 请求已取消"));
    }
    let cancel_atomic = std::sync::atomic::AtomicBool::new(false);
    let cancel_ref = &cancel_atomic;
    let cancel_flag = cancel.clone();
    let mut response: Option<HttpResponseState> = None;
    let headers_text = prepared.headers.as_str();
    let user_agent = format!("FluxDB/{}", env!("CARGO_PKG_VERSION"));
    let result = execute_http_request_streaming(
        prepared.method,
        &prepared.url,
        headers_text,
        &prepared.body,
        &user_agent,
        &[],
        prepared.auth.as_ref(),
        prepared.transport.clone(),
        cancel_ref,
        &mut |event| {
            if cancel_flag.is_cancelled() {
                cancel_ref.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if let HttpStreamEvent::Finished(state) = event {
                response = Some(state);
            }
        },
    );
    match result {
        Ok(()) => response.ok_or_else(|| HttpRunError::new("request_failed", "请求未返回响应")),
        Err(error) => {
            if cancel.is_cancelled() {
                Err(HttpRunError::new("cancelled", "HTTP 请求已取消"))
            } else {
                Err(http_tool_user_error(error))
            }
        }
    }
}

/// 发送已保存请求并返回脱敏摘要 + 有界响应预览。
pub fn http_tool_send_request(
    saved: &fluxdb_core::SavedHttpRequest,
    data: &HttpStoreData,
    scope: &HttpToolScope,
    environment: Option<&str>,
    cancel: &fluxdb_core::CancelFlag,
) -> std::result::Result<serde_json::Value, HttpRunError> {
    let prepared = http_tool_prepare_request(saved, data, scope, environment)?;
    let response = http_tool_execute_request(&prepared, cancel)?;
    let (body_preview, preview_truncated) = http_tool_preview_body(&response.body);
    Ok(serde_json::json!({
        "request_id": saved.id,
        "name": saved.name,
        "method": prepared.method.as_str(),
        "url": http_tool_redact_url(&prepared.url),
        "status": response.status,
        "reason": response.reason,
        "http_version": response.http_version,
        "headers": http_tool_redact_headers(&response.headers),
        "body": body_preview,
        "body_preview_truncated": preview_truncated || response.truncated,
        "body_bytes": response.body_bytes,
        "response_truncated": response.truncated,
        "elapsed_ms": response.elapsed_ms,
    }))
}

/// 解析请求参数里的 `request_id`。
pub fn http_tool_request_id(arguments_json: &str) -> std::result::Result<String, HttpRunError> {
    let value: serde_json::Value = serde_json::from_str(arguments_json).map_err(|_| {
        HttpRunError::new("invalid_arguments", "请求参数不是合法 JSON")
    })?;
    let request_id = value
        .get("request_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| HttpRunError::new("invalid_arguments", "缺少 request_id"))?;
    Ok(request_id.to_string())
}

/// 读取可选 `environment` 参数；空字符串或非字符串按参数错误处理。
pub fn http_tool_environment_arg(
    arguments_json: &str,
) -> std::result::Result<Option<String>, HttpRunError> {
    let value: serde_json::Value = serde_json::from_str(arguments_json).map_err(|_| {
        HttpRunError::new("invalid_arguments", "请求参数不是合法 JSON")
    })?;
    match value.get("environment") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err(HttpRunError::new(
                    "invalid_arguments",
                    "environment 不能为空",
                ));
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(HttpRunError::new(
            "invalid_arguments",
            "environment 必须是字符串",
        )),
    }
}

#[cfg(test)]
mod http_runner_tests {
    use super::*;

    fn folder(id: &str, parent: Option<&str>, name: &str) -> fluxdb_core::HttpFolder {
        fluxdb_core::HttpFolder {
            id: id.into(),
            parent_id: parent.map(str::to_string),
            name: name.into(),
            sort_order: 0,
        }
    }

    fn request(id: &str, folder_id: Option<&str>, method: &str, url: &str) -> fluxdb_core::SavedHttpRequest {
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
            folder_id: folder_id.map(str::to_string),
            sort_order: 0,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: String::new(),
            post_response_source: String::new(),
            auth_kind: "none".into(),
            auth_fields: BTreeMap::new(),
            transport: fluxdb_core::HttpTransportSettings::default(),
        }
    }

    #[test]
    fn scope_matches_subtree_and_deepest_write_policy_wins() {
        let folders = vec![folder("a", None, "A"), folder("b", Some("a"), "B")];
        let in_b = request("r", Some("b"), "GET", "https://example.com");
        let in_a = request("ra", Some("a"), "GET", "https://example.com");
        let scope = HttpToolScope::scoped(vec![
            HttpSourceGrant { folder_id: "a".into(), allows_write: false },
            HttpSourceGrant { folder_id: "b".into(), allows_write: true },
        ]);
        assert_eq!(scope.allows_request(&in_b, &folders), Some(true));
        assert_eq!(scope.allows_request(&in_a, &folders), Some(false));
        let root_only = HttpToolScope::scoped(vec![HttpSourceGrant {
            folder_id: HTTP_TOOL_ROOT_ID.into(),
            allows_write: false,
        }]);
        assert_eq!(root_only.allows_request(&in_b, &folders), Some(false));
        assert_eq!(HttpToolScope::scoped(Vec::new()).allows_request(&in_b, &folders), None);
    }

    #[test]
    fn redaction_hides_credentials_and_sensitive_query_values() {
        assert_eq!(
            http_tool_redact_url("https://user:pass@example.com/path?api_key=secret&page=2#frag"),
            "https://example.com/path?api_key=%5BREDACTED%5D&page=2"
        );
        let headers = http_tool_redact_headers(&[
            ("Authorization".into(), "Bearer secret".into()),
            ("Accept".into(), "application/json".into()),
        ]);
        assert_eq!(headers[0]["value"], "[REDACTED]");
        assert_eq!(headers[1]["value"], "application/json");
        assert_eq!(
            http_tool_redact_headers_text(
                "Authorization: Bearer secret\nX-Trace: trace-1\nCookie: sid=cookie-secret"
            ),
            "Authorization: [REDACTED]\nX-Trace: trace-1\nCookie: [REDACTED]"
        );
    }

    #[test]
    fn prepare_rejects_scripts_and_file_bodies() {
        let mut saved = request("r", None, "GET", "https://example.com");
        saved.pre_request_source = "console.log(1)".into();
        let data = HttpStoreData {
            settings: fluxdb_core::Settings::default(),
            folders: Vec::new(),
            folder_settings: BTreeMap::new(),
            requests: vec![saved.clone()],
            cookies: Vec::new(),
            global_params: Vec::new(),
        };
        let error = http_tool_prepare_request(&saved, &data, &HttpToolScope::unrestricted(), None)
            .err()
            .expect("scripts rejected");
        assert_eq!(error.code, "scripts_unsupported");

        saved.pre_request_source.clear();
        saved.body_kind = "binary".into();
        let error = http_tool_prepare_request(&saved, &data, &HttpToolScope::unrestricted(), None)
            .err()
            .expect("binary rejected");
        assert_eq!(error.code, "file_body_unsupported");
    }

    #[test]
    fn prepare_resolves_env_headers_and_redacts_describe() {
        let mut settings = fluxdb_core::Settings::default();
        settings.http_environments.push(fluxdb_core::HttpEnvironment {
            id: "e".into(),
            name: "E".into(),
            base_url: "https://api.example.com".into(),
            variables: vec![fluxdb_core::HttpEnvironmentVariable {
                name: "token".into(),
                value: "secret-token".into(),
            }],
        });
        let mut saved = request("r", None, "POST", "/users?token={{token}}");
        saved.environment_id = Some("e".into());
        saved.headers = "X-Test: {{token}}".into();
        saved.body_kind = "raw".into();
        saved.body = "{\"token\":\"{{token}}\"}".into();
        saved.auth_kind = "bearer".into();
        saved.auth_fields.insert("token".into(), "bearer-secret".into());
        let data = HttpStoreData {
            settings,
            folders: Vec::new(),
            folder_settings: BTreeMap::new(),
            requests: vec![saved.clone()],
            cookies: Vec::new(),
            global_params: Vec::new(),
        };
        let prepared = http_tool_prepare_request(&saved, &data, &HttpToolScope::unrestricted(), None)
            .expect("prepare");
        assert_eq!(prepared.method, HttpMethod::Post);
        assert_eq!(prepared.url, "https://api.example.com/users?token=secret-token");
        assert!(prepared.headers.contains("Content-Type: application/json"));
        assert!(prepared.headers.contains("X-Test: secret-token"));
        assert_eq!(prepared.body, b"{\"token\":\"secret-token\"}");

        let described = http_tool_describe_request(&saved, &data, &HttpToolScope::unrestricted(), None)
            .expect("describe")
            .to_string();
        assert!(!described.contains("secret-token"));
        assert!(!described.contains("bearer-secret"));
        assert!(described.contains("requires_write"));
    }

    #[test]
    fn read_only_scope_blocks_write_but_allows_get() {
        let data = HttpStoreData {
            settings: fluxdb_core::Settings::default(),
            folders: Vec::new(),
            folder_settings: BTreeMap::new(),
            requests: Vec::new(),
            cookies: Vec::new(),
            global_params: Vec::new(),
        };
        let scope = HttpToolScope::scoped(vec![HttpSourceGrant {
            folder_id: HTTP_TOOL_ROOT_ID.into(),
            allows_write: false,
        }]);
        let get = request("get", None, "GET", "https://example.com");
        assert!(http_tool_prepare_request(&get, &data, &scope, None).is_ok());
        let post = request("post", None, "POST", "https://example.com");
        let error = http_tool_prepare_request(&post, &data, &scope, None)
            .err()
            .expect("write rejected");
        assert_eq!(error.code, "write_disabled");
    }

    #[test]
    fn environment_override_applies_to_one_call_without_changing_active_environment() {
        let mut settings = fluxdb_core::Settings {
            http_active_environment_id: Some("dev".into()),
            ..Default::default()
        };
        settings.http_environments.push(fluxdb_core::HttpEnvironment {
            id: "dev".into(),
            name: "开发".into(),
            base_url: "https://dev.example.com".into(),
            variables: vec![fluxdb_core::HttpEnvironmentVariable {
                name: "token".into(),
                value: "dev-secret".into(),
            }],
        });
        settings.http_environments.push(fluxdb_core::HttpEnvironment {
            id: "qa".into(),
            name: "测试".into(),
            base_url: "https://qa.example.com".into(),
            variables: vec![fluxdb_core::HttpEnvironmentVariable {
                name: "token".into(),
                value: "qa-secret".into(),
            }],
        });
        settings.http_environments.push(fluxdb_core::HttpEnvironment {
            id: "qa-2".into(),
            name: "测试".into(),
            base_url: "https://qa2.example.com".into(),
            variables: Vec::new(),
        });
        settings.http_environments.push(fluxdb_core::HttpEnvironment {
            id: "staging".into(),
            name: "预发".into(),
            base_url: "https://staging.example.com".into(),
            variables: vec![fluxdb_core::HttpEnvironmentVariable {
                name: "token".into(),
                value: "staging-secret".into(),
            }],
        });
        let saved = request("r", None, "GET", "/ping?token={{token}}");
        let data = HttpStoreData {
            settings,
            folders: Vec::new(),
            folder_settings: BTreeMap::new(),
            requests: vec![saved.clone()],
            cookies: Vec::new(),
            global_params: Vec::new(),
        };
        let scope = HttpToolScope::unrestricted();

        let by_name = http_tool_prepare_request(&saved, &data, &scope, Some("测试"))
            .err()
            .expect("duplicate name rejected");
        assert_eq!(by_name.code, "environment_ambiguous");

        let by_id = http_tool_prepare_request(&saved, &data, &scope, Some("qa"))
            .expect("prepare qa");
        assert_eq!(by_id.url, "https://qa.example.com/ping?token=qa-secret");

        let by_unique_name = http_tool_prepare_request(&saved, &data, &scope, Some("预发"))
            .expect("prepare by name");
        assert_eq!(
            by_unique_name.url,
            "https://staging.example.com/ping?token=staging-secret"
        );

        let default_env = http_tool_prepare_request(&saved, &data, &scope, None)
            .expect("prepare default");
        assert_eq!(
            default_env.url,
            "https://dev.example.com/ping?token=dev-secret"
        );
        assert_eq!(
            data.settings.http_active_environment_id.as_deref(),
            Some("dev")
        );

        let missing = http_tool_prepare_request(&saved, &data, &scope, Some("prod"))
            .err()
            .expect("missing environment rejected");
        assert_eq!(missing.code, "environment_not_found");

        let described = http_tool_describe_request(&saved, &data, &scope, Some("qa"))
            .expect("describe")
            .to_string();
        assert!(described.contains("\"effective_environment_id\":\"qa\""));
        assert!(described.contains("\"is_active\":true"));
        assert!(described.contains("https://qa.example.com"));
        assert!(!described.contains("qa-secret"));
        assert!(!described.contains("dev-secret"));
        assert!(!described.contains("staging-secret"));

        let searched = http_tool_search_requests(&data, &scope, "", 20).to_string();
        assert!(searched.contains("\"environments\""));
        assert!(searched.contains("\"name\":\"测试\""));
        assert!(searched.contains("\"name\":\"预发\""));
        assert!(!searched.contains("qa-secret"));
    }
}
