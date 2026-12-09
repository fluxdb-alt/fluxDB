// HTTP / API 请求工作台 UI。
//
// 输入控件按标签页惰性创建：URL 单行输入、请求头 / 请求体多行文本。
// 点击「发送」时从控件读当前值，先同步置 loading，再在后台线程执行真实请求；
// 响应通过 AppEvent 回到主线程写进标签页状态。

#[derive(serde::Serialize, serde::Deserialize)]
struct HttpRedactedExport {
    kind: String,
    version: u8,
    #[serde(default)]
    exported_at: String,
    #[serde(default)]
    folders: Vec<HttpRedactedFolder>,
    requests: Vec<HttpRedactedRequest>,
    #[serde(default)]
    scopes: Vec<HttpRedactedScope>,
}

/// 只导出文件夹路径与顺序，不携带请求内容。
#[derive(serde::Serialize, serde::Deserialize)]
struct HttpRedactedFolder {
    path: Vec<String>,
    #[serde(default)]
    order: i64,
}

/// 环境 / 作用域只保留名称，任何值都不导出。
#[derive(serde::Serialize, serde::Deserialize)]
struct HttpRedactedScope {
    id: String,
    names: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HttpRedactedRequest {
    name: String,
    method: String,
    url: String,
    /// 自定义 Host；导出保留（普通配置，不含凭据）。
    #[serde(default)]
    host_override: Option<String>,
    /// 所属文件夹路径；空数组表示集合最外层。
    #[serde(default)]
    folder: Vec<String>,
    #[serde(default)]
    order: i64,
    /// 旧版导出只有集合路径字符串，保留兼容读取。
    #[serde(default)]
    collection: String,
    /// 只保留请求头名称；值一律替换为 `<redacted>`。
    headers: Vec<String>,
    body_redacted: bool,
}

const HTTP_EXPORT_KIND: &str = "fluxdb-http-redacted";

/// API 请求的 User-Agent；与「自动生成的请求头」展示保持一致。
pub(crate) const HTTP_USER_AGENT: &str = concat!("FluxDB/", env!("CARGO_PKG_VERSION"));

/// 发送前的模板替换结果：URL、请求头、正文，以及本次使用的变量表。
type ResolvedHttpSend = (
    String,
    String,
    String,
    std::collections::BTreeMap<String, String>,
);

/// 请求编辑区当前显示的分区。只控制 UI 切换，不影响发送内容。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HttpRequestSection {
    Headers,
    #[default]
    Params,
    Raw,
    Body,
    Auth,
    Scripts,
    Settings,
}

/// 请求体类型。`Raw` 为缺省，保持旧请求「输入什么就发什么」的行为。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpBodyKind {
    None,
    #[default]
    Raw,
    Urlencoded,
    FormData,
}

impl HttpBodyKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Raw => "raw",
            Self::Urlencoded => "urlencoded",
            Self::FormData => "form_data",
        }
    }

    /// 旧数据没有 `body_kind`，空串按 `raw` 处理。
    fn parse(value: &str) -> Self {
        match value {
            "none" => Self::None,
            "urlencoded" => Self::Urlencoded,
            "form_data" => Self::FormData,
            _ => Self::Raw,
        }
    }
}

/// raw 请求体的语言；只影响语法高亮提示与自动 Content-Type。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
enum HttpRawLanguage {
    #[default]
    Json,
    Text,
    Xml,
    Html,
    JavaScript,
}

impl HttpRawLanguage {
    const ALL: [Self; 5] = [
        Self::Text,
        Self::Json,
        Self::Xml,
        Self::Html,
        Self::JavaScript,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Text => "text",
            Self::Xml => "xml",
            Self::Html => "html",
            Self::JavaScript => "javascript",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "text" => Self::Text,
            "xml" => Self::Xml,
            "html" => Self::Html,
            "javascript" => Self::JavaScript,
            _ => Self::Json,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Json => "app.http.body_lang_json",
            Self::Text => "app.http.body_lang_text",
            Self::Xml => "app.http.body_lang_xml",
            Self::Html => "app.http.body_lang_html",
            Self::JavaScript => "app.http.body_lang_javascript",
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

    /// 编辑器高亮语法名；没有独立 XML 语法时用 HTML 近似。
    fn grammar(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Text => "text",
            Self::Xml => "xml",
            Self::Html => "html",
            Self::JavaScript => "javascript",
        }
    }
}

/// 按请求体类型生成真正上线的正文与 Content-Type。
///
/// `fields` 是启用且名字非空的表单行；raw 直接用编辑器文本。
fn http_body_payload(
    kind: HttpBodyKind,
    language: HttpRawLanguage,
    body: &str,
    fields: &[(String, String)],
) -> (String, Option<String>) {
    match kind {
        HttpBodyKind::None => (String::new(), None),
        HttpBodyKind::Raw => {
            if body.is_empty() {
                (String::new(), None)
            } else {
                (body.to_string(), Some(language.content_type().to_string()))
            }
        }
        HttpBodyKind::Urlencoded => {
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (name, value) in fields {
                serializer.append_pair(name, value);
            }
            let body = serializer.finish();
            let content_type =
                (!body.is_empty()).then(|| "application/x-www-form-urlencoded".to_string());
            (body, content_type)
        }
        HttpBodyKind::FormData => {
            if fields.is_empty() {
                return (String::new(), None);
            }
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let boundary = format!("----FluxDBBoundary{nanos:016x}");
            let mut body = String::new();
            for (name, value) in fields {
                let name = name.replace('\\', "\\\\").replace('"', "\\\"");
                body.push_str(&format!("--{boundary}\r\n"));
                body.push_str(&format!(
                    "Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"
                ));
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpParamBulkMode {
    #[default]
    Comma,
    Colon,
    /// 查询串格式：`a=1&b=2`，与 URL 里的 query 完全一致。
    Equals,
}

impl HttpParamBulkMode {
    /// 输入框占位提示的 i18n key，随模式切换。
    fn format_key(self) -> &'static str {
        match self {
            Self::Comma => "app.http.param_bulk_comma_format",
            Self::Colon => "app.http.param_bulk_colon_format",
            Self::Equals => "app.http.param_bulk_equals_format",
        }
    }
}

#[derive(Clone)]
struct HttpParamBulkModal {
    tab_id: TabId,
    mode: HttpParamBulkMode,
    input: Entity<TextareaState>,
}

/// 输入 `{{` 后弹出的变量补全目标字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HttpCompletionTarget {
    Url,
    Param(usize),
    Header(usize),
}

#[derive(Clone, Debug)]
struct HttpVarCompletion {
    tab_id: TabId,
    target: HttpCompletionTarget,
    /// 要替换的字节区间（从 `{{` 到光标）。
    range: std::ops::Range<usize>,
    /// `{{` 后已输入的过滤前缀。
    query: String,
    selected: usize,
}

use fluxdb_app::{
    HttpAuthConfig, HttpAuthKind, http_auth_field_specs, http_auth_help_key, http_auth_kinds,
};

/// 鉴权表单字段的稳定键（见 `fluxdb_app::http_auth_keys`）。
type HttpAuthField = &'static str;

/// 响应区当前显示的分区。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HttpResponseSection {
    #[default]
    Body,
    Cookies,
    Headers,
    Tests,
}

/// 本次响应下发的单条 Cookie，仅用于「Cookies」分区展示。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HttpResponseCookieRow {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    /// `Expires`/`Max-Age` 原文；空串表示会话 Cookie。
    pub expires: String,
    pub http_only: bool,
    pub secure: bool,
}

/// 响应体查找条的渲染快照；输入框实体由 `NavicatMain` 惰性创建。
struct HttpResponseSearchBar {
    input: Entity<InputState>,
    case_sensitive: bool,
    label: String,
    has_matches: bool,
}

/// 从响应的 `Set-Cookie` 头解析展示行；域/路径缺省取请求 URL。
pub(crate) fn http_response_cookie_rows(
    url: &str,
    headers: &[(String, String)],
) -> Vec<HttpResponseCookieRow> {
    let Some((_, host, request_path)) = http_url_parts(url) else {
        return Vec::new();
    };
    let default_path = request_path
        .rsplit_once('/')
        .map(|(prefix, _)| if prefix.is_empty() { "/" } else { prefix }.to_string())
        .unwrap_or_else(|| "/".to_string());
    let mut rows = Vec::new();
    for (name, raw) in headers {
        if !name.eq_ignore_ascii_case("set-cookie") {
            continue;
        }
        let mut parts = raw.split(';').map(str::trim);
        let Some(pair) = parts.next() else { continue };
        let Some((cookie_name, cookie_value)) = pair.split_once('=') else {
            continue;
        };
        let mut row = HttpResponseCookieRow {
            name: cookie_name.trim().to_string(),
            value: cookie_value.trim().to_string(),
            domain: host.clone(),
            path: default_path.clone(),
            ..Default::default()
        };
        for attr in parts {
            let Some((key, value)) = attr.split_once('=') else {
                if attr.eq_ignore_ascii_case("secure") {
                    row.secure = true;
                } else if attr.eq_ignore_ascii_case("httponly") {
                    row.http_only = true;
                }
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "domain" => row.domain = value.trim().trim_start_matches('.').to_string(),
                "path" => row.path = value.trim().to_string(),
                "expires" => row.expires = value.trim().to_string(),
                "max-age" => row.expires = format!("Max-Age {}", value.trim()),
                _ => {}
            }
        }
        if !row.name.is_empty() {
            rows.push(row);
        }
    }
    rows
}

/// 响应体的显示格式；未手动选择时按 Content-Type 与正文自动判断，识别不了用 `Raw`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HttpResponseBodyFormat {
    Json,
    Xml,
    Html,
    Yaml,
    JavaScript,
    Markdown,
    #[default]
    Raw,
    Hex,
    Base64,
}

impl HttpResponseBodyFormat {
    fn all() -> [Self; 9] {
        [
            Self::Json,
            Self::Xml,
            Self::Html,
            Self::Yaml,
            Self::JavaScript,
            Self::Markdown,
            Self::Raw,
            Self::Hex,
            Self::Base64,
        ]
    }

    fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Html => "HTML",
            Self::Yaml => "YAML",
            Self::JavaScript => "JavaScript",
            Self::Markdown => "Markdown",
            Self::Raw => "Raw",
            Self::Hex => "Hex",
            Self::Base64 => "Base64",
        }
    }

    /// 从 Content-Type 判断；识别不了返回 `None`。
    fn from_content_type(value: &str) -> Option<Self> {
        let value = value.to_ascii_lowercase();
        if value.contains("json") {
            Some(Self::Json)
        } else if value.contains("html") {
            Some(Self::Html)
        } else if value.contains("xml") {
            Some(Self::Xml)
        } else if value.contains("yaml") || value.contains("yml") {
            Some(Self::Yaml)
        } else if value.contains("javascript") || value.contains("ecmascript") {
            Some(Self::JavaScript)
        } else if value.contains("markdown") {
            Some(Self::Markdown)
        } else {
            None
        }
    }

    /// 先看 Content-Type，再嗅探正文；都识别不了按纯文本处理。
    fn detect(headers: &[(String, String)], body: &str) -> Self {
        if let Some(value) = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.as_str())
            && let Some(format) = Self::from_content_type(value)
        {
            return format;
        }
        let trimmed = body.trim_start();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
        {
            return Self::Json;
        }
        if trimmed.starts_with('<') {
            let head = trimmed[..trimmed.len().min(512)].to_ascii_lowercase();
            if head.contains("<!doctype html") || head.contains("<html") {
                return Self::Html;
            }
            return Self::Xml;
        }
        Self::Raw
    }

    /// 代码编辑器使用的语法；没有对应 grammar 时用纯文本。
    fn highlight_language(self) -> &'static str {
        match self {
            Self::Json => JSON_HIGHLIGHT_LANGUAGE,
            Self::Xml => XML_HIGHLIGHT_LANGUAGE,
            Self::Html => "html",
            Self::JavaScript => "javascript",
            _ => "text",
        }
    }
}

/// 按显示格式生成响应体文本；JSON 美化，Hex/Base64 转码，其余原样。
fn http_response_body_text(format: HttpResponseBodyFormat, body: &str) -> String {
    match format {
        HttpResponseBodyFormat::Json => serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok())
            .unwrap_or_else(|| body.to_string()),
        HttpResponseBodyFormat::Hex => http_hex_dump(body.as_bytes()),
        HttpResponseBodyFormat::Base64 => {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(body.as_bytes())
        }
        _ => body.to_string(),
    }
}

/// 响应大小：B / KB / MB / GB，保留两位小数。
fn http_size_label(bytes: usize) -> String {
    const KB: f64 = 1024.;
    const MB: f64 = KB * 1024.;
    const GB: f64 = MB * 1024.;
    let bytes_f = bytes as f64;
    if bytes_f < KB {
        format!("{bytes} B")
    } else if bytes_f < MB {
        format!("{:.2} KB", bytes_f / KB)
    } else if bytes_f < GB {
        format!("{:.2} MB", bytes_f / MB)
    } else {
        format!("{:.2} GB", bytes_f / GB)
    }
}

/// 耗时：1 秒以上用秒，否则用毫秒。
fn http_elapsed_label(elapsed_ms: u64) -> String {
    if elapsed_ms < 1000 {
        format!("{elapsed_ms} ms")
    } else {
        format!("{:.2} s", elapsed_ms as f64 / 1000.)
    }
}

/// 悬停卡片骨架：图标 + 标题 + 右侧总量。
fn http_metric_card(icon: AppIcon, title: SharedString, total: String, colors: UiColors) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w(px(300.))
        .max_w(px(380.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pb_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(app_icon_box(icon, 16., 12., colors.muted))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(total),
                ),
        )
}

/// Settings 分区的一行：左侧标题 + 说明，右侧控件。
fn http_settings_row(
    label: SharedString,
    help: SharedString,
    control: impl IntoElement,
    colors: UiColors,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .text_color(colors.text)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(help),
                ),
        )
        .child(div().flex_none().child(control))
}

fn http_metric_row(label: SharedString, value: String, colors: UiColors) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .text_size(ui_text_size(11.))
        .child(div().text_color(colors.muted).child(label))
        .child(div().text_color(colors.text).child(value))
}

/// 响应耗时瀑布图：准备 → DNS → TCP → TLS → TTFB → 下载 → 处理，按请求顺序排布。
fn http_timing_card(response: &HttpResponseState, colors: UiColors) -> Div {
    let total = response.elapsed_ms.max(1);
    let mut card = http_metric_card(
        AppIcon::CalendarClock,
        tr("app.http.response_time"),
        http_elapsed_label(response.elapsed_ms),
        colors,
    );
    // 连接阶段已包含在 wait_ms 里；拆出来按请求顺序画瀑布图。
    let connect = response
        .dns_ms
        .saturating_add(response.tcp_ms)
        .saturating_add(response.tls_ms);
    let ttfb_ms = response.wait_ms.saturating_sub(connect);
    let mut rows = vec![
        (tr("app.http.time_prepare"), response.prepare_ms, false),
        (tr("app.http.time_dns"), response.dns_ms, true),
        (tr("app.http.time_tcp"), response.tcp_ms, true),
    ];
    if response.tls_ms > 0 {
        rows.push((tr("app.http.time_tls"), response.tls_ms, true));
    }
    rows.extend([
        (tr("app.http.time_wait"), ttfb_ms, false),
        (tr("app.http.time_download"), response.download_ms, false),
        (tr("app.http.time_process"), response.process_ms, false),
    ]);
    let mut offset_ms = 0u64;
    for (label, ms, indent) in rows {
        let start = (offset_ms as f32 / total as f32).clamp(0.0, 1.0);
        let width = (ms as f32 / total as f32).clamp(0.0, 1.0 - start);
        offset_ms = offset_ms.saturating_add(ms);
        card = card.child(http_timing_row(label, ms, start, width, indent, colors));
    }
    card
}

/// 响应时间瀑布图的一行：左侧标签，中间按起点/宽度画彩条，右侧耗时。
fn http_timing_row(
    label: SharedString,
    ms: u64,
    start: f32,
    width: f32,
    indent: bool,
    colors: UiColors,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(ui_text_size(11.))
        .child(
            div()
                .w(px(92.))
                .flex_none()
                .when(indent, |this| this.pl(px(12.)))
                .text_color(if indent { colors.muted } else { colors.text })
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .h(px(6.))
                .rounded_full()
                .bg(colors.border_soft)
                .flex()
                .child(div().w(gpui::relative(start)).flex_none())
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(width))
                        .rounded_full()
                        .bg(colors.info),
                ),
        )
        .child(
            div()
                .w(px(64.))
                .flex_none()
                .text_right()
                .text_color(if indent { colors.muted } else { colors.text })
                .child(http_elapsed_label(ms)),
        )
}

/// 响应/请求大小明细。
fn http_size_card(response: &HttpResponseState, colors: UiColors) -> Div {
    let response_total = response.response_header_bytes + response.body_bytes;
    let request_total = response.request_header_bytes + response.request_body_bytes;
    let mut card = http_metric_card(
        AppIcon::ArrowDown,
        tr("app.http.response_size"),
        http_size_label(response_total),
        colors,
    );
    card = card
        .child(http_metric_row(
            tr("app.http.size_header"),
            http_size_label(response.response_header_bytes),
            colors,
        ))
        .child(http_metric_row(
            tr("app.http.size_body"),
            http_size_label(response.body_bytes),
            colors,
        ))
        .child(
            div()
                .mt_1()
                .pt_1()
                .border_t_1()
                .border_color(colors.border_soft)
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .text_size(ui_text_size(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .child(tr("app.http.request_size"))
                .child(http_size_label(request_total)),
        )
        .child(http_metric_row(
            tr("app.http.size_header"),
            http_size_label(response.request_header_bytes),
            colors,
        ))
        .child(http_metric_row(
            tr("app.http.size_body"),
            http_size_label(response.request_body_bytes),
            colors,
        ));
    card
}

fn http_addr_label(value: &str) -> String {
    if value.is_empty() {
        "—".to_string()
    } else {
        value.to_string()
    }
}

/// 网络概况：HTTP 版本、本机/远端地址、主机与协议。
fn http_network_card(request_url: &str, response: &HttpResponseState, colors: UiColors) -> Div {
    let (scheme, host) = http_url_parts(request_url)
        .map(|(scheme, host, _)| (scheme.to_ascii_uppercase(), host))
        .unwrap_or_else(|| (String::new(), request_url.to_string()));
    http_metric_card(
        AppIcon::Globe,
        tr("app.http.network"),
        String::new(),
        colors,
    )
    .child(http_metric_row(
        tr("app.http.http_version"),
        if response.http_version.is_empty() {
            "—".to_string()
        } else {
            response.http_version.clone()
        },
        colors,
    ))
    .child(http_metric_row(
        tr("app.http.local_addr"),
        http_addr_label(&response.local_addr),
        colors,
    ))
    .child(http_metric_row(
        tr("app.http.remote_addr"),
        http_addr_label(&response.remote_addr),
        colors,
    ))
    .child(http_metric_row(
        tr("app.http.host"),
        if host.is_empty() {
            "—".to_string()
        } else {
            host
        },
        colors,
    ))
    .child(http_metric_row(
        tr("app.http.scheme"),
        if scheme.is_empty() {
            "—".to_string()
        } else {
            scheme
        },
        colors,
    ))
}

fn http_hex_dump(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 4);
    for (row, chunk) in bytes.chunks(16).enumerate() {
        let mut hex = String::with_capacity(48);
        let mut ascii = String::with_capacity(16);
        for byte in chunk {
            hex.push_str(&format!("{byte:02x} "));
            ascii.push(if byte.is_ascii_graphic() || *byte == b' ' {
                *byte as char
            } else {
                '.'
            });
        }
        while hex.len() < 48 {
            hex.push(' ');
        }
        out.push_str(&format!("{:08x}  {hex} |{ascii}|\n", row * 16));
    }
    out
}

fn http_url_parts(url: &str) -> Option<(String, String, String)> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let scheme = parsed.scheme().to_ascii_lowercase();
    let path = parsed.path().to_string();
    Some((scheme, host, path))
}

fn http_cookie_matches(
    cookie: &fluxdb_core::HttpCookie,
    scheme: &str,
    host: &str,
    path: &str,
) -> bool {
    let now = http_now_ms();
    if cookie.expires_at_ms != 0 && cookie.expires_at_ms <= now {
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

/// 取当前 URL 可用的 Cookie 请求头；值只留在内存与加密存储中。
pub(crate) fn http_cookie_header(url: &str, cookies: &[fluxdb_core::HttpCookie]) -> String {
    let Some((scheme, host, path)) = http_url_parts(url) else {
        return String::new();
    };
    let mut pairs = Vec::new();
    for cookie in cookies {
        if http_cookie_matches(cookie, &scheme, &host, &path) {
            pairs.push(format!("{}={}", cookie.name, cookie.value));
        }
    }
    pairs.join("; ")
}

/// 界面展示的自动请求头：发送层默认值 + 发送时计算的占位。
/// 用户在表格里写了同名头时不再展示，避免看起来发了两次。
fn http_auto_headers(user_headers: &str) -> Vec<(&'static str, Option<&'static str>)> {
    let has_user_header = |name: &str| {
        user_headers.lines().any(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return false;
            }
            line.split_once(':')
                .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case(name))
        })
    };
    fluxdb_app::http_auto_headers(HTTP_USER_AGENT)
        .into_iter()
        .filter(|(name, _)| !has_user_header(name))
        .collect()
}

/// 处理 `Set-Cookie` 响应头；返回本次新增或覆盖的 Cookie，供调用方落加密存储。
pub(crate) fn http_store_response_cookies(
    url: &str,
    headers: &[(String, String)],
    cookies: &mut Vec<fluxdb_core::HttpCookie>,
) -> Vec<fluxdb_core::HttpCookie> {
    let Some((_, host, request_path)) = http_url_parts(url) else {
        return Vec::new();
    };
    let default_path = request_path
        .rsplit_once('/')
        .map(|(prefix, _)| if prefix.is_empty() { "/" } else { prefix }.to_string())
        .unwrap_or_else(|| "/".to_string());
    let now = http_now_ms();
    let mut changed = Vec::new();
    for (name, raw) in headers {
        if !name.eq_ignore_ascii_case("set-cookie") {
            continue;
        }
        let mut parts = raw.split(';').map(str::trim);
        let Some(pair) = parts.next() else { continue };
        let Some((cookie_name, cookie_value)) = pair.split_once('=') else {
            continue;
        };
        let cookie_name = cookie_name.trim();
        if cookie_name.is_empty() {
            continue;
        }
        let mut domain = host.clone();
        let mut path = default_path.clone();
        let mut expires_at_ms = 0u64;
        let mut secure = false;
        for attr in parts {
            let Some((key, value)) = attr.split_once('=') else {
                if attr.eq_ignore_ascii_case("secure") {
                    secure = true;
                }
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "domain" => domain = value.trim().trim_start_matches('.').to_ascii_lowercase(),
                "path" => path = value.trim().to_string(),
                "max-age" => {
                    if let Ok(seconds) = value.trim().parse::<i64>() {
                        expires_at_ms = now.saturating_add(seconds.max(0) as u64 * 1000);
                    }
                }
                _ => {}
            }
        }
        if domain.is_empty()
            || !(domain == host || host.strip_suffix(&format!(".{domain}")).is_some())
        {
            continue;
        }
        let cookie = fluxdb_core::HttpCookie {
            id: format!("{domain}|{path}|{cookie_name}"),
            domain,
            path,
            name: cookie_name.to_string(),
            value: cookie_value.trim().to_string(),
            expires_at_ms,
            secure,
        };
        cookies.retain(|item| item.id != cookie.id);
        cookies.push(cookie.clone());
        changed.push(cookie);
    }
    cookies.retain(|item| item.expires_at_ms == 0 || item.expires_at_ms > now);
    changed.retain(|item| item.expires_at_ms == 0 || item.expires_at_ms > now);
    changed
}

/// 一行一个断言：`status <code>` / `body [not] contains <text>` /
/// `header <name> [contains|equals|exists] [text]`；`#` 开头为注释。
pub(crate) fn evaluate_http_tests(
    source: &str,
    status: u16,
    headers: &[(String, String)],
    body: &str,
) -> Vec<(String, bool)> {
    let mut results = Vec::new();
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (label, passed) = if let Some(code) = line.strip_prefix("status ") {
            (
                line.to_string(),
                code.trim()
                    .parse::<u16>()
                    .map(|value| value == status)
                    .unwrap_or(false),
            )
        } else if let Some(rest) = line.strip_prefix("body contains ") {
            (line.to_string(), body.contains(rest))
        } else if let Some(rest) = line.strip_prefix("body not contains ") {
            (line.to_string(), !body.contains(rest))
        } else if let Some(rest) = line.strip_prefix("header ") {
            let mut parts = rest.splitn(3, ' ');
            let name = parts.next().unwrap_or("");
            let op = parts.next().unwrap_or("exists").to_lowercase();
            let expected = parts.next().unwrap_or("").trim();
            let value = headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str());
            let passed = match op.as_str() {
                "exists" => value.is_some(),
                "equals" => value.map(|value| value == expected).unwrap_or(false),
                "contains" => value
                    .map(|value| value.to_lowercase().contains(&expected.to_lowercase()))
                    .unwrap_or(false),
                _ => false,
            };
            (line.to_string(), passed)
        } else {
            (line.to_string(), false)
        };
        results.push((label, passed));
    }
    results
}

fn http_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 单调性足够的历史 id：同一毫秒内也带纳秒，碰撞概率可忽略。
fn http_history_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("http-history-{nanos}")
}

// API 请求侧边栏：集合（最外层文件夹）+ 文件夹 + 请求 + 历史记录。
//
// 文件夹是 SQLite 里的独立实体；请求保存到 `folder_id`，同一父级内按 `sort_order` 排序。
// 新建请求先打开标签页草稿，点「保存」后才落进目标文件夹。

/// 侧边栏拖动载荷。
#[derive(Clone, PartialEq, Eq)]
struct DraggedHttpNode {
    id: String,
    kind: HttpNodeKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HttpNodeKind {
    Folder,
    Request,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HttpDropPos {
    Before,
    Inside,
    After,
}

/// 拖动载荷只用于落点判定，不渲染拖影；`on_drag` 要求载荷实现 `Render`。
impl Render for DraggedHttpNode {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// 内联重命名的目标：请求或文件夹。
#[derive(Clone)]
struct HttpRenameTarget {
    id: String,
    kind: HttpNodeKind,
}

/// 侧边栏菜单：集合行、文件夹行、请求行或空白处右键。
#[derive(Clone)]
struct HttpSidebarMenu {
    position: Point<Pixels>,
    target: HttpSidebarMenuTarget,
}

#[derive(Clone)]
enum HttpSidebarMenuTarget {
    Collection,
    Blank,
    Folder(String),
    Request(String),
}

/// 同一父级下的显示顺序：文件夹与请求共用一个 sort_order 序列。
#[derive(Clone, PartialEq, Eq)]
enum HttpTreeEntry {
    Folder(String),
    Request(String),
}

impl HttpTreeEntry {
    fn id(&self) -> &str {
        match self {
            Self::Folder(id) | Self::Request(id) => id,
        }
    }
}

fn http_new_id(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{prefix}-{nanos}")
}

fn http_folder_by_id<'a>(
    folders: &'a [fluxdb_core::HttpFolder],
    id: &str,
) -> Option<&'a fluxdb_core::HttpFolder> {
    folders.iter().find(|folder| folder.id == id)
}

fn http_folder_request_count(
    saved: &[fluxdb_core::SavedHttpRequest],
    folders: &[fluxdb_core::HttpFolder],
    folder: Option<&str>,
) -> usize {
    let direct = saved
        .iter()
        .filter(|request| request.folder_id.as_deref() == folder)
        .count();
    direct
        + folders
            .iter()
            .filter(|child| child.parent_id.as_deref() == folder)
            .map(|child| http_folder_request_count(saved, folders, Some(child.id.as_str())))
            .sum::<usize>()
}

/// 文件夹的完整路径，仅用于兼容旧 `collection` 字段与导出。
/// 从最外层到当前文件夹的链；损坏数据出现环时提前停止。
fn http_folder_chain(
    folders: &[fluxdb_core::HttpFolder],
    folder: Option<&str>,
) -> Vec<(String, String)> {
    let mut parts = Vec::new();
    let mut current = folder;
    while let Some(id) = current {
        let Some(found) = http_folder_by_id(folders, id) else {
            break;
        };
        if parts.iter().any(|(seen, _): &(String, String)| seen == &found.id) {
            break;
        }
        parts.push((found.id.clone(), found.name.clone()));
        current = found.parent_id.as_deref();
    }
    parts.reverse();
    parts
}

fn http_folder_path(folders: &[fluxdb_core::HttpFolder], folder: Option<&str>) -> String {
    http_folder_chain(folders, folder)
        .into_iter()
        .map(|(_, name)| name)
        .collect::<Vec<_>>()
        .join("/")
}

/// 文件夹是否位于 `ancestor` 的子树内（含自身）。
fn http_folder_in_subtree(
    folders: &[fluxdb_core::HttpFolder],
    ancestor: &str,
    id: &str,
) -> bool {
    if ancestor == id {
        return true;
    }
    let mut current = http_folder_by_id(folders, id).and_then(|f| f.parent_id.clone());
    while let Some(parent) = current {
        if parent == ancestor {
            return true;
        }
        current = http_folder_by_id(folders, &parent).and_then(|f| f.parent_id.clone());
    }
    false
}

fn http_sibling_entries(
    folders: &[fluxdb_core::HttpFolder],
    saved: &[fluxdb_core::SavedHttpRequest],
    parent: Option<&str>,
) -> Vec<HttpTreeEntry> {
    let mut entries: Vec<(i64, String, HttpTreeEntry)> = Vec::new();
    for folder in folders
        .iter()
        .filter(|folder| folder.parent_id.as_deref() == parent)
    {
        entries.push((
            folder.sort_order,
            folder.name.clone(),
            HttpTreeEntry::Folder(folder.id.clone()),
        ));
    }
    for request in saved
        .iter()
        .filter(|request| request.folder_id.as_deref() == parent)
    {
        entries.push((
            request.sort_order,
            request.name.clone(),
            HttpTreeEntry::Request(request.id.clone()),
        ));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    entries.into_iter().map(|(_, _, entry)| entry).collect()
}

fn http_request_matches(request: &fluxdb_core::SavedHttpRequest, filter: &str) -> bool {
    filter.is_empty()
        || request.name.to_lowercase().contains(filter)
        || request.method.to_lowercase().contains(filter)
        || request.url.to_lowercase().contains(filter)
}

/// 请求的可读路由：绝对 URL 只显示 path + query，其余原样展示（含模板变量）。
fn http_request_route(request: &fluxdb_core::SavedHttpRequest) -> String {
    url::Url::parse(&request.url)
        .ok()
        .map(|parsed| match parsed.query() {
            Some(query) => format!("{}?{}", parsed.path(), query),
            None => parsed.path().to_string(),
        })
        .unwrap_or_else(|| request.url.clone())
}

fn http_folder_matches(
    folders: &[fluxdb_core::HttpFolder],
    saved: &[fluxdb_core::SavedHttpRequest],
    folder: &fluxdb_core::HttpFolder,
    filter: &str,
) -> bool {
    if filter.is_empty() || folder.name.to_lowercase().contains(filter) {
        return true;
    }
    saved.iter().any(|request| {
        request.folder_id.as_deref() == Some(folder.id.as_str())
            && http_request_matches(request, filter)
    }) || folders
        .iter()
        .filter(|child| child.parent_id.as_deref() == Some(folder.id.as_str()))
        .any(|child| http_folder_matches(folders, saved, child, filter))
}

/// 启动时把旧集合路径迁移成文件夹实体，并给旧请求补 `folder_id`/排序。
fn restore_http_folders(
    storage: &FileStorage,
    requests: &mut [fluxdb_core::SavedHttpRequest],
    legacy_collections: &[String],
) -> Vec<fluxdb_core::HttpFolder> {
    let mut folders = storage.load_http_folders().unwrap_or_else(|error| {
        tracing::warn!(error = %error, "API 文件夹读取失败，按空列表启动");
        Vec::new()
    });
    for path in legacy_collections {
        http_ensure_folder_path(&mut folders, storage, path);
    }
    for index in 0..requests.len() {
        if requests[index].folder_id.is_some() || requests[index].collection.trim().is_empty() {
            continue;
        }
        let path = requests[index].collection.clone();
        let Some(folder_id) = http_ensure_folder_path(&mut folders, storage, &path) else {
            continue;
        };
        let order = requests
            .iter()
            .enumerate()
            .filter(|(other, request)| {
                *other != index && request.folder_id.as_deref() == Some(folder_id.as_str())
            })
            .count() as i64;
        requests[index].folder_id = Some(folder_id);
        requests[index].sort_order = order;
        if let Err(error) = storage.save_http_saved_request(&requests[index]) {
            tracing::warn!(error = %error, "迁移 API 请求文件夹失败");
        }
    }
    folders
}

/// 逐级确保路径存在；返回最末一级文件夹 id。
fn http_ensure_folder_path(
    folders: &mut Vec<fluxdb_core::HttpFolder>,
    storage: &FileStorage,
    path: &str,
) -> Option<String> {
    let mut parent: Option<String> = None;
    for part in path.split('/').map(str::trim).filter(|part| !part.is_empty()) {
        let existing = folders
            .iter()
            .find(|folder| folder.parent_id == parent && folder.name == part)
            .map(|folder| folder.id.clone());
        parent = Some(match existing {
            Some(id) => id,
            None => {
                let id = http_new_id("http-folder");
                let order = folders
                    .iter()
                    .filter(|folder| folder.parent_id == parent)
                    .map(|folder| folder.sort_order + 1)
                    .max()
                    .unwrap_or(0);
                let folder = fluxdb_core::HttpFolder {
                    id: id.clone(),
                    parent_id: parent.clone(),
                    name: part.to_string(),
                    sort_order: order,
                };
                if let Err(error) = storage.save_http_folder(&folder) {
                    tracing::warn!(error = %error, "迁移 API 文件夹失败");
                }
                folders.push(folder);
                id
            }
        });
    }
    parent
}

fn http_history_day_label(created_at_ms: u64) -> String {
    use chrono::{Datelike, Local, TimeZone as _};
    let Some(time) = Local
        .timestamp_millis_opt(created_at_ms.min(i64::MAX as u64) as i64)
        .single()
    else {
        return String::new();
    };
    let date = time.date_naive();
    let today = Local::now().date_naive();
    if date == today {
        tr("app.http.history_today").to_string()
    } else if date == today.pred_opt().unwrap_or(today) {
        tr("app.http.history_yesterday").to_string()
    } else {
        format!("{}-{:02}-{:02}", date.year(), date.month(), date.day())
    }
}

/// 集合树递归渲染。`parent = None` 表示集合最外层。
#[allow(clippy::too_many_arguments)]
fn http_sidebar_tree(
    folders: &[fluxdb_core::HttpFolder],
    saved: &[fluxdb_core::SavedHttpRequest],
    parent: Option<&str>,
    depth: usize,
    collapsed: &BTreeSet<String>,
    rename: Option<&HttpRenameTarget>,
    rename_input: &Entity<InputState>,
    new_folder_parent: Option<&str>,
    new_folder_open: bool,
    collection_input: &Entity<InputState>,
    focus: Option<&str>,
    selected_saved: Option<&str>,
    drag_hover: Option<(&str, HttpDropPos)>,
    filter: &str,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Vec<gpui::AnyElement> {
    let filtering = !filter.is_empty();
    let mut rows: Vec<gpui::AnyElement> = Vec::new();
    // 每级缩进 8px，加上子级容器的 10px，共 18px/层：嵌套再深也给请求名留宽度。
    let indent = px(8. + depth as f32 * 8.);

    // 文件夹与请求按同一个 sort_order 序列交错展示。
    for entry in http_sibling_entries(folders, saved, parent) {
        match entry {
            HttpTreeEntry::Folder(id) => {
                let Some(folder) = http_folder_by_id(folders, &id) else {
                    continue;
                };
                if !http_folder_matches(folders, saved, folder, filter) {
                    continue;
                }
                let open = filtering || !collapsed.contains(&id);
                let count = http_folder_request_count(saved, folders, Some(id.as_str()));
                let focused = focus == Some(id.as_str()) && selected_saved.is_none();
                let hover = drag_hover.filter(|(hover_id, _)| *hover_id == id);
                let group = SharedString::from(format!("http-folder-row-{id}"));
                let folder_name = folder.name.clone();
                let hover_new_id = id.clone();
                let hover_menu_id = id.clone();
                let click_id = id.clone();
                let drag_hover_id = id.clone();
                let drop_id = id.clone();
                let chevron = if open {
                    AppIcon::ChevronDown
                } else {
                    AppIcon::ChevronRight
                };
                let mut row = div()
                    .id(SharedString::from(format!("http-folder-{id}")))
                    .debug_selector({
                        let selector = format!("http-folder:{id}");
                        move || selector.clone()
                    })
                    .h(px(28.))
                    .pl(indent)
                    .pr_1()
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .group(group.clone())
                    .when(focused, |this| this.bg(colors.tree_selected))
                    .when(!focused, |this| this.hover(move |style| style.bg(colors.hover)))
                    .when_some(hover, |this, (_, pos)| match pos {
                        HttpDropPos::Before => {
                            this.border_t_1().border_color(colors.info)
                        }
                        HttpDropPos::After => this.border_b_1().border_color(colors.info),
                        HttpDropPos::Inside => this
                            .bg(colors.tree_selected)
                            .border_1()
                            .border_color(colors.info),
                    })
                    .child(app_icon(chevron, 12., colors.muted))
                    .child(app_icon(AppIcon::Folder, 14., colors.info));
                if rename.is_some_and(|target| {
                    target.kind == HttpNodeKind::Folder && target.id == id
                }) {
                    row = row
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(Input::new(rename_input).h(px(24.))),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "http-folder-rename-confirm-{id}"
                            )))
                            .debug_selector({
                                let selector = format!("http-folder-rename-confirm:{id}");
                                move || selector.clone()
                            })
                            .label(tr("app.http.rename_save"))
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.commit_http_rename(cx);
                            })),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "http-folder-rename-cancel-{id}"
                            )))
                            .label(tr("app.http.rename_cancel"))
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_http_rename(cx);
                            })),
                        );
                } else {
                    row = row
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(ui_text_size(12.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if focused { colors.info } else { colors.text })
                                .child(folder_name),
                        )
                        .when(count > 0, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .min_w(px(16.))
                                    .px_1()
                                    .rounded(px(8.))
                                    .bg(colors.panel_alt)
                                    .text_size(ui_text_size(9.5))
                                    .text_color(colors.muted)
                                    .child(count.to_string()),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                .opacity(0.)
                                .group_hover(group, |style| style.opacity(1.))
                                .child(
                                    div()
                                        .debug_selector({
                                            let selector = format!("http-folder-new:{id}");
                                            move || selector.clone()
                                        })
                                        .size(px(20.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(colors.radius)
                                        .hover(move |style| style.bg(colors.border))
                                        .child(app_icon(AppIcon::Plus, 12., colors.muted))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                this.open_http_request_in_folder(
                                                    Some(hover_new_id.clone()),
                                                    window,
                                                    cx,
                                                );
                                                cx.stop_propagation();
                                            }),
                                        ),
                                )
                                .child(
                                    div()
                                        .debug_selector({
                                            let selector = format!("http-folder-menu:{id}");
                                            move || selector.clone()
                                        })
                                        .size(px(20.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(colors.radius)
                                        .hover(move |style| style.bg(colors.border))
                                        .child(app_icon(AppIcon::List, 12., colors.muted))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                                this.http_sidebar_menu = Some(HttpSidebarMenu {
                                                    position: event.position,
                                                    target: HttpSidebarMenuTarget::Folder(
                                                        hover_menu_id.clone(),
                                                    ),
                                                });
                                                cx.notify();
                                                cx.stop_propagation();
                                            }),
                                        ),
                                ),
                        );
                }
                let dragged = DraggedHttpNode {
                    id: id.clone(),
                    kind: HttpNodeKind::Folder,
                };
                row = row
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            // 文件夹不提供双击重命名；忽略第二次按下，避免折叠状态被来回切换。
                            if event.click_count >= 2 {
                                cx.stop_propagation();
                                return;
                            }
                            this.http_focus_folder = Some(click_id.clone());
                            if !this.http_folder_collapsed.remove(&click_id) {
                                this.http_folder_collapsed.insert(click_id.clone());
                            }
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                    .on_drag(dragged, |drag, _, _, cx| {
                        cx.stop_propagation();
                        cx.new(|_| drag.clone())
                    })
                    .drag_over::<DraggedHttpNode>(|style, _, _, _| style)
                    .on_drag_move(
                        cx.listener(
                            move |this, event: &DragMoveEvent<DraggedHttpNode>, _, cx| {
                                if event.drag(cx).id == drag_hover_id {
                                    return;
                                }
                                let ratio = (f32::from(event.event.position.y)
                                    - f32::from(event.bounds.origin.y))
                                    / f32::from(event.bounds.size.height).max(1.);
                                let pos = if (0.3..0.7).contains(&ratio) {
                                    HttpDropPos::Inside
                                } else if ratio < 0.5 {
                                    HttpDropPos::Before
                                } else {
                                    HttpDropPos::After
                                };
                                this.http_drag_hover =
                                    Some((drag_hover_id.clone(), pos));
                                cx.notify();
                            },
                        ),
                    )
                    .on_drop(cx.listener(
                        move |this, drag: &DraggedHttpNode, _, cx| {
                            let pos = this
                                .http_drag_hover
                                .as_ref()
                                .filter(|(id, _)| id == &drop_id)
                                .map(|(_, pos)| *pos)
                                .unwrap_or(HttpDropPos::After);
                            this.http_drag_hover = None;
                            this.move_http_node(drag, &drop_id, pos, cx);
                            cx.stop_propagation();
                        },
                    ));
                rows.push(row.into_any_element());

                if new_folder_open && new_folder_parent == Some(id.as_str()) {
                    rows.push(http_sidebar_new_folder_row(
                        indent,
                        collection_input,
                        colors,
                        cx,
                    ));
                }
                if open {
                    let children = http_sidebar_tree(
                        folders,
                        saved,
                        Some(id.as_str()),
                        depth + 1,
                        collapsed,
                        rename,
                        rename_input,
                        new_folder_parent,
                        new_folder_open,
                        collection_input,
                        focus,
                        selected_saved,
                        drag_hover,
                        filter,
                        colors,
                        cx,
                    );
                    if !children.is_empty() {
                        rows.push(
                            div()
                                .ml(px(8.))
                                .pl(px(2.))
                                .border_l_1()
                                .border_color(colors.border_soft)
                                .flex()
                                .flex_col()
                                .children(children)
                                .into_any_element(),
                        );
                    }
                }
            }
            HttpTreeEntry::Request(id) => {
                let Some(request) = saved.iter().find(|request| request.id == id) else {
                    continue;
                };
                if !http_request_matches(request, filter) {
                    continue;
                }
                let method = HttpMethod::parse(&request.method).unwrap_or(HttpMethod::Get);
                let selected = selected_saved == Some(id.as_str());
                let hover = drag_hover.filter(|(hover_id, _)| *hover_id == id);
                let group = SharedString::from(format!("http-request-row-{id}"));
                let hover_menu_id = id.clone();
                let click_id = id.clone();
                let drag_hover_id = id.clone();
                let drop_id = id.clone();
                let request_name = request.name.clone();
                let mut row = div()
                    .id(SharedString::from(format!("http-saved-request-{id}")))
                    .debug_selector({
                        let selector = format!("http-saved-request:{id}");
                        move || selector.clone()
                    })
                    // 搜索时多显示一行路由，让「按路由命中」的结果可解释、可高亮。
                    .h(if filtering { px(40.) } else { px(28.) })
                    .pl(indent + px(18.))
                    .pr_1()
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .cursor_pointer()
                    .group(group.clone())
                    .when(selected, |this| this.bg(colors.tree_selected))
                    .when(!selected, |this| this.hover(move |style| style.bg(colors.hover)))
                    .when_some(hover, |this, (_, pos)| match pos {
                        HttpDropPos::Before | HttpDropPos::Inside => {
                            this.border_t_1().border_color(colors.info)
                        }
                        HttpDropPos::After => this.border_b_1().border_color(colors.info),
                    })
                    .child(
                        div()
                            .w(px(38.))
                            .flex_none()
                            .rounded(colors.radius * 0.5)
                            .bg(http_method_color(method, colors).opacity(0.14))
                            .py_0p5()
                            .flex()
                            .justify_center()
                            .text_size(ui_text_size(9.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(http_method_color(method, colors))
                            .child(method.as_str()),
                    );
                if rename.is_some_and(|target| {
                    target.kind == HttpNodeKind::Request && target.id == id
                }) {
                    row = row
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(Input::new(rename_input).h(px(24.))),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "http-saved-rename-confirm-{id}"
                            )))
                            .debug_selector({
                                let selector = format!("http-saved-rename-confirm:{id}");
                                move || selector.clone()
                            })
                            .label(tr("app.http.rename_save"))
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.commit_http_rename(cx);
                            })),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "http-saved-rename-cancel-{id}"
                            )))
                            .label(tr("app.http.rename_cancel"))
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_http_rename(cx);
                            })),
                        );
                } else {
                    let route = http_request_route(request);
                    let tooltip_route = route.clone();
                    let tooltip_filter = filtering.then(|| filter.to_string());
                    row = row
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "http-saved-request-name-{id}"
                                        )))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_size(ui_text_size(12.))
                                        .text_color(colors.text)
                                        .tooltip(move |window, cx| {
                                            let route = tooltip_route.clone();
                                            let filter = tooltip_filter.clone();
                                            Tooltip::element(move |_, _| {
                                                highlighted_tree_label(
                                                    &route,
                                                    filter.as_deref(),
                                                    colors,
                                                )
                                            })
                                            .build(window, cx)
                                        })
                                        .child(highlighted_tree_label(
                                            &request_name,
                                            filtering.then_some(filter),
                                            colors,
                                        )),
                                )
                                .when(filtering, |this| {
                                    this.child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_size(ui_text_size(10.5))
                                            .text_color(colors.muted)
                                            .child(highlighted_tree_label(
                                                &route,
                                                Some(filter),
                                                colors,
                                            )),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .opacity(0.)
                                .group_hover(group, |style| style.opacity(1.))
                                .child(
                                    div()
                                        .debug_selector({
                                            let selector =
                                                format!("http-saved-request-menu:{id}");
                                            move || selector.clone()
                                        })
                                        .size(px(20.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(colors.radius)
                                        .hover(move |style| style.bg(colors.border))
                                        .child(app_icon(AppIcon::List, 12., colors.muted))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                                this.http_sidebar_menu = Some(HttpSidebarMenu {
                                                    position: event.position,
                                                    target: HttpSidebarMenuTarget::Request(
                                                        hover_menu_id.clone(),
                                                    ),
                                                });
                                                cx.notify();
                                                cx.stop_propagation();
                                            }),
                                        ),
                                ),
                        );
                }
                let dragged = DraggedHttpNode {
                    id: id.clone(),
                    kind: HttpNodeKind::Request,
                };
                row = row
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            if event.click_count >= 2 {
                                if let Some(request) = this
                                    .http_saved_requests
                                    .iter()
                                    .find(|request| request.id == click_id)
                                    .cloned()
                                {
                                    this.begin_http_rename(
                                        click_id.clone(),
                                        HttpNodeKind::Request,
                                        request.name,
                                        window,
                                        cx,
                                    );
                                }
                                cx.stop_propagation();
                                return;
                            }
                            this.open_http_saved_request(&click_id, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_drag(dragged, |drag, _, _, cx| {
                        cx.stop_propagation();
                        cx.new(|_| drag.clone())
                    })
                    .drag_over::<DraggedHttpNode>(|style, _, _, _| style)
                    .on_drag_move(
                        cx.listener(
                            move |this, event: &DragMoveEvent<DraggedHttpNode>, _, cx| {
                                if event.drag(cx).id == drag_hover_id {
                                    return;
                                }
                                let ratio = (f32::from(event.event.position.y)
                                    - f32::from(event.bounds.origin.y))
                                    / f32::from(event.bounds.size.height).max(1.);
                                let pos = if ratio < 0.5 {
                                    HttpDropPos::Before
                                } else {
                                    HttpDropPos::After
                                };
                                this.http_drag_hover =
                                    Some((drag_hover_id.clone(), pos));
                                cx.notify();
                            },
                        ),
                    )
                    .on_drop(cx.listener(
                        move |this, drag: &DraggedHttpNode, _, cx| {
                            let pos = this
                                .http_drag_hover
                                .as_ref()
                                .filter(|(id, _)| id == &drop_id)
                                .map(|(_, pos)| *pos)
                                .unwrap_or(HttpDropPos::After);
                            this.http_drag_hover = None;
                            this.move_http_node(drag, &drop_id, pos, cx);
                            cx.stop_propagation();
                        },
                    ));
                rows.push(row.into_any_element());
            }
        }
    }
    rows
}

fn http_sidebar_new_folder_row(
    indent: Pixels,
    collection_input: &Entity<InputState>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> gpui::AnyElement {
    div()
        .pl(indent + px(18.))
        .pr_1()
        .h(px(28.))
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h(px(24.))
                .px_1()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.info)
                .bg(colors.input_bg)
                .flex()
                .items_center()
                .child(Input::new(collection_input).xsmall().appearance(false)),
        )
        .child(
            div()
                .debug_selector(|| "http-collection-add".into())
                .flex_none()
                .cursor_pointer()
                .text_size(ui_text_size(10.5))
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
                .child(tr("app.http.inline_confirm_hint"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.commit_http_collection(cx);
                        cx.stop_propagation();
                    }),
                ),
        )
        .child(
            div()
                .debug_selector(|| "http-collection-cancel".into())
                .flex_none()
                .cursor_pointer()
                .text_size(ui_text_size(10.5))
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
                .child(tr("app.http.rename_cancel"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.http_collection_input_open = false;
                        this.http_new_folder_parent = None;
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ),
        )
        .text_color(colors.text)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
/// 与数据库侧边栏同款的搜索框：34px 高、圆角、无边框输入、可一键清空。
fn http_sidebar_search(
    filter_input: &Entity<InputState>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let has_value = !filter_input.read(cx).value().is_empty();
    let clear_input = filter_input.clone();
    div()
        .flex_none()
        .px_2()
        .py_2()
        .border_b_1()
        .border_color(colors.border_soft)
        .debug_selector(|| "http-sidebar-filter".into())
        .child(
            div()
                .h(px(34.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .text_color(colors.muted)
                .child(app_icon(AppIcon::Search, 16., colors.muted))
                .child(
                    Input::new(filter_input)
                        .appearance(false)
                        .focus_bordered(false)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(14.)),
                )
                .when(has_value, |this| {
                    this.child(
                        div()
                            .size(px(20.))
                            .rounded(colors.radius * 0.5)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(colors.hover))
                            .child(app_icon(AppIcon::Close, 13., colors.muted))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |_this, _, window, cx| {
                                    clear_input.update(cx, |input, cx| {
                                        input.set_value("", window, cx);
                                    });
                                    // set_value 是静默替换，不触发 InputEvent::Change；
                                    // 侧边栏每帧直接读输入值，这里补一次重绘即可。
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                }),
        )
}

fn http_sidebar(
    compact: bool,
    width: f32,
    state: &AppState,
    folders: &[fluxdb_core::HttpFolder],
    saved: &[fluxdb_core::SavedHttpRequest],
    folder_collapsed: &BTreeSet<String>,
    collections_open: bool,
    focus_folder: Option<&str>,
    tab_saved_id: &BTreeMap<TabId, String>,
    filter_input: &Entity<InputState>,
    history: &[fluxdb_core::HttpHistoryRecord],
    history_section_open: bool,
    history_groups_open: &BTreeMap<String, bool>,
    history_clear_armed: bool,
    cookies: &[fluxdb_core::HttpCookie],
    rename_target: Option<&HttpRenameTarget>,
    rename_input: Entity<InputState>,
    collection_input: Entity<InputState>,
    collection_input_open: bool,
    new_folder_parent: Option<&str>,
    drag_hover: Option<(&str, HttpDropPos)>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    let selected_saved = state
        .active_tab()
        .and_then(|tab| tab_saved_id.get(&tab.id))
        .cloned();
    let filter = filter_input.read(cx).value().trim().to_lowercase();
    let filtering = !filter.is_empty();
    let collections_visible = collections_open || filtering;
    let root_focused = focus_folder.is_none() && selected_saved.is_none();

    let mut tree_rows = http_sidebar_tree(
        folders,
        saved,
        None,
        0,
        folder_collapsed,
        rename_target,
        &rename_input,
        new_folder_parent,
        collection_input_open,
        &collection_input,
        focus_folder,
        selected_saved.as_deref(),
        drag_hover,
        &filter,
        colors,
        cx,
    );
    if collection_input_open && new_folder_parent.is_none() {
        tree_rows.insert(
            0,
            http_sidebar_new_folder_row(px(0.), &collection_input, colors, cx),
        );
    }
    if tree_rows.is_empty() {
        tree_rows.push(
            div()
                .px_3()
                .py_2()
                .text_size(ui_text_size(11.5))
                .text_color(colors.muted)
                .child(if filtering {
                    tr("app.http.sidebar_no_match")
                } else {
                    tr("app.http.sidebar_empty")
                })
                .into_any_element(),
        );
    }

    let collection_header = div()
        .id("http-collections-header")
        .debug_selector(|| "http-collections".into())
        .h(px(30.))
        .px_1()
        .rounded(colors.radius)
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .when(root_focused, |this| this.bg(colors.tree_selected))
        .when(!root_focused, |this| this.hover(move |style| style.bg(colors.hover)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                if !this.http_sidebar_filter.read(cx).value().trim().is_empty() {
                    this.http_sidebar_filter.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                    });
                }
                this.http_collections_open = !this.http_collections_open;
                this.http_focus_folder = None;
                this.http_sidebar_menu = None;
                cx.notify();
            }),
        )
        .child(app_icon(
            if collections_visible {
                AppIcon::ChevronDown
            } else {
                AppIcon::ChevronRight
            },
            12.,
            colors.muted,
        ))
        .child(app_icon(AppIcon::Folder, 14., colors.info))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(ui_text_size(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if root_focused { colors.info } else { colors.text })
                .child(tr("app.http.collections")),
        )
        .child(
            div()
                .debug_selector(|| "http-new-request".into())
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(colors.radius)
                .hover(move |style| style.bg(colors.border))
                .child(app_icon(AppIcon::Plus, 12., colors.muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        let folder = this.http_focus_folder.clone();
                        this.open_http_request_in_folder(folder, window, cx);
                        cx.stop_propagation();
                    }),
                ),
        )
        .child(
            div()
                .debug_selector(|| "http-new-folder".into())
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(colors.radius)
                .hover(move |style| style.bg(colors.border))
                .child(app_icon(AppIcon::FolderInput, 12., colors.muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        let parent = this.http_focus_folder.clone();
                        this.begin_http_new_folder(parent, window, cx);
                        cx.stop_propagation();
                    }),
                ),
        )
        .child(
            div()
                .debug_selector(|| "http-collections-more".into())
                .size(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(colors.radius)
                .hover(move |style| style.bg(colors.border))
                .child(app_icon(AppIcon::List, 12., colors.muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        this.http_sidebar_menu = Some(HttpSidebarMenu {
                            position: event.position,
                            target: HttpSidebarMenuTarget::Collection,
                        });
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.http_sidebar_menu = Some(HttpSidebarMenu {
                    position: event.position,
                    target: HttpSidebarMenuTarget::Collection,
                });
                cx.notify();
                cx.stop_propagation();
            }),
        );

    let mut history_elements: Vec<gpui::AnyElement> = Vec::new();
    let history_filter_matches = |record: &fluxdb_core::HttpHistoryRecord| {
        filter.is_empty()
            || record.url.to_lowercase().contains(&filter)
            || record.method.to_lowercase().contains(&filter)
            || record.status.to_string().contains(&filter)
    };
    let mut group_order: Vec<String> = Vec::new();
    let mut grouped: BTreeMap<String, Vec<&fluxdb_core::HttpHistoryRecord>> = BTreeMap::new();
    for record in history.iter().filter(|record| history_filter_matches(record)).take(50) {
        let label = http_history_day_label(record.created_at_ms);
        if !grouped.contains_key(&label) {
            group_order.push(label.clone());
        }
        grouped.entry(label).or_default().push(record);
    }
    let history_visible = history_section_open || filtering;
    if history_visible {
        for label in group_order {
            let rows = grouped.remove(&label).unwrap_or_default();
            let open = filtering || history_groups_open.get(&label).copied().unwrap_or(true);
            let count = rows.len();
            let group_label = label.clone();
            history_elements.push(
                div()
                    .h(px(26.))
                    .px_1()
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .hover(move |style| style.bg(colors.hover))
                    .child(app_icon(
                        if open {
                            AppIcon::ChevronDown
                        } else {
                            AppIcon::ChevronRight
                        },
                        10.,
                        colors.muted,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(ui_text_size(11.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors.muted)
                            .child(label.clone()),
                    )
                    .child(
                        div()
                            .text_size(ui_text_size(9.5))
                            .text_color(colors.muted)
                            .child(count.to_string()),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            let open = this
                                .http_history_groups_open
                                .get(&group_label)
                                .copied()
                                .unwrap_or(true);
                            this.http_history_groups_open
                                .insert(group_label.clone(), !open);
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
            if !open {
                continue;
            }
            for record in rows {
                let method = HttpMethod::parse(&record.method).unwrap_or(HttpMethod::Get);
                let status_color = if !record.error.is_empty() || record.status >= 400 {
                    colors.danger
                } else if record.status >= 300 {
                    colors.warning
                } else {
                    colors.success
                };
                let display_path = url::Url::parse(&record.url)
                    .ok()
                    .map(|parsed| match parsed.query() {
                        Some(query) => format!("{}?{}", parsed.path(), query),
                        None => parsed.path().to_string(),
                    })
                    .unwrap_or_else(|| record.url.clone());
                let status = if record.error.is_empty() {
                    record.status.to_string()
                } else {
                    tr("app.http.history_error").to_string()
                };
                let open_id = record.id.clone();
                let record_id = record.id.clone();
                history_elements.push(
                    div()
                        .id(SharedString::from(format!("http-history-{}", record.id)))
                        .debug_selector({
                            let selector = format!("http-history:{}", record.id);
                            move || selector.clone()
                        })
                        .h(px(28.))
                        .pl(px(24.))
                        .pr_1()
                        .rounded(colors.radius)
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .child(
                            div()
                                .w(px(30.))
                                .flex_none()
                                .text_size(ui_text_size(9.5))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(status_color)
                                .child(status),
                        )
                        .child(
                            div()
                                .w(px(38.))
                                .flex_none()
                                .text_size(ui_text_size(9.))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(http_method_color(method, colors))
                                .child(method.as_str()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(display_path),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(ui_text_size(9.5))
                                .text_color(colors.muted)
                                .child(http_elapsed_label(record.elapsed_ms)),
                        )
                        .child(
                            div()
                                .w(px(18.))
                                .flex_none()
                                .flex()
                                .justify_center()
                                .text_color(colors.muted)
                                .hover(move |style| style.text_color(colors.danger))
                                .debug_selector({
                                    let selector = format!("http-history-delete:{}", record.id);
                                    move || selector.clone()
                                })
                                .child(app_icon(AppIcon::Close, 11., colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.delete_http_history(&record_id, cx);
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.open_http_history_record(&open_id, window, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .into_any_element(),
                );
            }
        }
    }

    let history_empty = history_elements.is_empty();
    if history_empty {
        history_elements.push(
            div()
                .px_3()
                .py_1()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(if filtering {
                    tr("app.http.history_no_match")
                } else {
                    tr("app.http.history_empty")
                })
                .into_any_element(),
        );
    }

    let cookie_rows = cookies
        .iter()
        .map(|cookie| {
            let cookie_id = cookie.id.clone();
            div()
                .id(SharedString::from(format!("http-cookie-{}", cookie.id)))
                .debug_selector({
                    let selector = format!("http-cookie:{}", cookie.id);
                    move || selector.clone()
                })
                .h(px(26.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .hover(move |style| style.bg(colors.hover))
                .child(
                    div()
                        .w(px(30.))
                        .flex_none()
                        .text_size(ui_text_size(9.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(colors.info)
                        .child("CK"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(ui_text_size(10.5))
                        .text_color(colors.muted)
                        .child(format!("{} · {}", cookie.domain, cookie.name)),
                )
                .child(
                    div()
                        .w(px(18.))
                        .flex_none()
                        .flex()
                        .justify_center()
                        .text_color(colors.muted)
                        .hover(move |style| style.text_color(colors.danger))
                        .debug_selector({
                            let selector = format!("http-cookie-delete:{}", cookie.id);
                            move || selector.clone()
                        })
                        .child(app_icon(AppIcon::Close, 11., colors.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.delete_http_cookie(&cookie_id, cx);
                                cx.stop_propagation();
                            }),
                        ),
                )
                .into_any_element()
        })
        .collect::<Vec<_>>();

    let scroll_area = div()
        .id("http-sidebar-scroll")
        .debug_selector(|| "http-sidebar-scroll".into())
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .p_1()
        .flex()
        .flex_col()
        .gap_0p5()
        .drag_over::<DraggedHttpNode>(|style, _, _, _| style)
        .on_drop(cx.listener(|this, drag: &DraggedHttpNode, _, cx| {
            this.http_drag_hover = None;
            this.move_http_node_to_root(drag, cx);
            cx.stop_propagation();
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.http_sidebar_menu = Some(HttpSidebarMenu {
                    position: event.position,
                    target: HttpSidebarMenuTarget::Blank,
                });
                cx.notify();
                cx.stop_propagation();
            }),
        )
        .child(collection_header)
        .when(collections_visible, |this| {
            this.child(
                div()
                    .ml(px(8.))
                    .pl(px(2.))
                    .border_l_1()
                    .border_color(colors.border_soft)
                    .flex()
                    .flex_col()
                    .children(tree_rows),
            )
        })
        .child(
            div()
                .id("http-history-header")
                .debug_selector(|| "http-history".into())
                .h(px(28.))
                .mt_1()
                .px_1()
                .rounded(colors.radius)
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .hover(move |style| style.bg(colors.hover))
                .child(app_icon(
                    if history_visible {
                        AppIcon::ChevronDown
                    } else {
                        AppIcon::ChevronRight
                    },
                    12.,
                    colors.muted,
                ))
                .child(app_icon(AppIcon::Folder, 14., colors.info))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(tr("app.http.history")),
                )
                .when(!history.is_empty(), |this| {
                    this.child(
                        Button::new("http-history-clear")
                            .debug_selector(|| {
                                if history_clear_armed {
                                    "http-history-clear-confirm".to_string()
                                } else {
                                    "http-history-clear".to_string()
                                }
                            })
                            .label(if history_clear_armed {
                                tr("app.http.history_clear_confirm")
                            } else {
                                tr("app.http.history_clear")
                            })
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.arm_or_clear_http_history(cx);
                                cx.stop_propagation();
                            })),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        if !this.http_sidebar_filter.read(cx).value().trim().is_empty() {
                            this.http_sidebar_filter.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                            });
                        }
                        this.http_history_section_open = !this.http_history_section_open;
                        cx.notify();
                    }),
                ),
        )
        .when(history_visible, |this| {
            this.child(
                div()
                    .ml(px(15.))
                    .pl(px(4.))
                    .border_l_1()
                    .border_color(colors.border_soft)
                    .flex()
                    .flex_col()
                    .children(history_elements),
            )
        })
        .when(!cookies.is_empty(), |this| {
            this.child(
                div()
                    .mt_1()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(ui_text_size(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors.muted)
                    .child(tr("app.http.cookies"))
                    .child(
                        Button::new("http-cookies-clear")
                            .debug_selector(|| "http-cookies-clear".to_string())
                            .label(tr("app.http.cookie_clear"))
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_http_cookies(cx);
                            })),
                    ),
            )
            .children(cookie_rows)
        });

    div()
        .debug_selector(|| "http-sidebar".into())
        .relative()
        .w(px(if compact { width.min(260.) } else { width }))
        .h_full()
        .flex_none()
        .bg(colors.sidebar_bg)
        .border_r_1()
        .border_color(colors.border)
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(36.))
                .flex_none()
                .border_b_1()
                .border_color(colors.border)
                .px_2()
                .flex()
                .items_center()
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(tr("app.http.sidebar_title")),
                ),
        )
        .child(http_sidebar_search(filter_input, colors, cx))
        .child(scroll_area)
        .child(connection_browser_resize_handle(width, colors, cx))
}

/// 侧边栏菜单内容：集合行 / 空白处 / 文件夹 / 请求。
fn http_sidebar_context_menu(
    menu: HttpSidebarMenu,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let mut panel = div()
        .debug_selector(|| "http-sidebar-menu".into())
        .absolute()
        .top(menu.position.y)
        .left(menu.position.x)
        .w(px(188.))
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_bg)
        .occlude()
        .shadow(vec![box_shadow(
            px(0.),
            px(14.),
            px(30.),
            px(0.),
            hsla(0., 0., 0., 0.18),
        )])
        .p_1()
        .text_size(ui_text_size(12.))
        .text_color(colors.text)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

    macro_rules! item {
        ($panel:expr, $key:expr, $icon:expr, $label:expr, $danger:expr, $handler:expr $(,)?) => {
            $panel.child(
                div()
                    .id(SharedString::from($key))
                    .debug_selector(move || $key.to_string())
                    .h(px(26.))
                    .rounded(colors.radius)
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .text_color(if $danger { colors.danger } else { colors.text })
                    .hover(move |style| style.bg(colors.hover))
                    .child(app_icon_box($icon, 18., 13., colors.muted))
                    .child($label)
                    .on_mouse_down(MouseButton::Left, cx.listener($handler)),
            )
        };
    }

    match menu.target {
        HttpSidebarMenuTarget::Collection => {
            panel = item!(
                panel,
                "http-menu-import",
                AppIcon::FolderInput,
                tr("app.http.import").to_string(),
                false,
                |this, _, _, cx| {
                    this.http_sidebar_menu = None;
                    this.http_import_requests(cx);
                    cx.stop_propagation();
                },
            );
            panel = item!(
                panel,
                "http-menu-export",
                AppIcon::Save,
                tr("app.http.export").to_string(),
                false,
                |this, _, _, cx| {
                        this.http_sidebar_menu = None;
                        this.http_export_requests(cx);
                        cx.stop_propagation();
                    },
            );
        }
        HttpSidebarMenuTarget::Blank => {
            panel = item!(
                panel,
                "http-menu-new-request",
                AppIcon::Plus,
                tr("app.http.new_request").to_string(),
                false,
                |this, _, window, cx| {
                        this.http_sidebar_menu = None;
                        this.open_http_request_in_folder(None, window, cx);
                        cx.stop_propagation();
                    },
            );
            panel = item!(
                panel,
                "http-menu-new-folder",
                AppIcon::FolderInput,
                tr("app.http.new_folder").to_string(),
                false,
                |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.begin_http_new_folder(None, window, cx);
                    cx.stop_propagation();
                },
            );
        }
        HttpSidebarMenuTarget::Folder(id) => {
            let new_request_id = id.clone();
            panel = item!(
                panel,
                "http-menu-new-request-here",
                AppIcon::Plus,
                tr("app.http.new_request").to_string(),
                false,
                move |this, _, window, cx| {
                        this.http_sidebar_menu = None;
                        this.open_http_request_in_folder(Some(new_request_id.clone()), window, cx);
                        cx.stop_propagation();
                    },
            );
            let new_folder_id = id.clone();
            panel = item!(
                panel,
                "http-menu-new-subfolder",
                AppIcon::FolderInput,
                tr("app.http.new_subfolder").to_string(),
                false,
                move |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.begin_http_new_folder(Some(new_folder_id.clone()), window, cx);
                    cx.stop_propagation();
                },
            );
            let rename_id = id.clone();
            panel = item!(
                panel,
                "http-menu-rename",
                AppIcon::Edit,
                tr("app.http.rename_item").to_string(),
                false,
                move |this, _, window, cx| {
                        this.http_sidebar_menu = None;
                        if let Some(folder) =
                            http_folder_by_id(&this.http_folders, &rename_id).cloned()
                        {
                            this.begin_http_rename(
                                rename_id.clone(),
                                HttpNodeKind::Folder,
                                folder.name,
                                window,
                                cx,
                            );
                        }
                        cx.stop_propagation();
                    },
            );
            let copy_id = id.clone();
            panel = item!(
                panel,
                "http-menu-duplicate",
                AppIcon::Copy,
                tr("app.http.duplicate").to_string(),
                false,
                move |this, _, _, cx| {
                        this.http_sidebar_menu = None;
                        this.duplicate_http_folder(&copy_id, cx);
                        cx.stop_propagation();
                    },
            );
            let delete_id = id;
            panel = item!(
                panel,
                "http-menu-delete",
                AppIcon::Trash,
                tr("app.http.delete").to_string(),
                true,
                move |this, _, _, cx| {
                        this.http_sidebar_menu = None;
                        this.delete_http_folder_tree(&delete_id, cx);
                        cx.stop_propagation();
                    },
            );
        }
        HttpSidebarMenuTarget::Request(id) => {
            let open_id = id.clone();
            panel = item!(
                panel,
                "http-menu-open",
                AppIcon::Play,
                tr("app.http.open").to_string(),
                false,
                move |this, _, window, cx| {
                        this.http_sidebar_menu = None;
                        this.open_http_saved_request(&open_id, window, cx);
                        cx.stop_propagation();
                    },
            );
            let rename_id = id.clone();
            panel = item!(
                panel,
                "http-menu-rename",
                AppIcon::Edit,
                tr("app.http.rename_item").to_string(),
                false,
                move |this, _, window, cx| {
                        this.http_sidebar_menu = None;
                        if let Some(request) = this
                            .http_saved_requests
                            .iter()
                            .find(|request| request.id == rename_id)
                            .cloned()
                        {
                            this.begin_http_rename(
                                rename_id.clone(),
                                HttpNodeKind::Request,
                                request.name,
                                window,
                                cx,
                            );
                        }
                        cx.stop_propagation();
                    },
            );
            let copy_id = id.clone();
            panel = item!(
                panel,
                "http-menu-duplicate",
                AppIcon::Copy,
                tr("app.http.duplicate").to_string(),
                false,
                move |this, _, window, cx| {
                        this.http_sidebar_menu = None;
                        this.duplicate_http_saved_request(&copy_id, window, cx);
                        cx.stop_propagation();
                    },
            );
            let delete_id = id;
            panel = item!(
                panel,
                "http-menu-delete",
                AppIcon::Trash,
                tr("app.http.delete").to_string(),
                true,
                move |this, _, _, cx| {
                        this.http_sidebar_menu = None;
                        this.delete_http_saved_request(&delete_id, cx);
                        cx.stop_propagation();
                    },
            );
        }
    }
    panel
}


/// 用参数行替换 URL 查询串；保留 fragment，并还原模板占位符的花括号。
///
/// 参数值里的 `{{变量}}` 会先被 form 编码成 `%7B%7B…%7D%7D`，后面的模板替换就认不出；
/// 这里只还原花括号，其余编码保持不变。
fn http_merge_params_into_url(
    url: &str,
    rows: impl IntoIterator<Item = (String, String)>,
) -> String {
    let (without_fragment, fragment) = match url.split_once('#') {
        Some((head, tail)) => (head.to_string(), Some(tail.to_string())),
        None => (url.to_string(), None),
    };
    let base = without_fragment
        .split_once('?')
        .map(|(head, _)| head.to_string())
        .unwrap_or(without_fragment);
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in rows {
        if key.trim().is_empty() {
            continue;
        }
        serializer.append_pair(&key, &value);
    }
    let query = serializer.finish();
    let query = query.replace("%7B%7B", "{{").replace("%7D%7D", "}}");
    let mut updated = if query.is_empty() {
        base
    } else {
        format!("{base}?{query}")
    };
    if let Some(fragment) = fragment {
        updated.push('#');
        updated.push_str(&fragment);
    }
    updated
}

/// 光标是否落在未闭合的 `{{prefix` 里；是则返回替换区间与过滤前缀。
fn http_var_query_at(text: &str, caret: usize) -> Option<(std::ops::Range<usize>, String)> {
    let before = text.get(..caret)?;
    let start = before.rfind("{{")?;
    let fragment = &text[start + 2..caret];
    if fragment.contains("}}") || fragment.contains('{') {
        return None;
    }
    if !fragment
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return None;
    }
    Some((start..caret, fragment.to_string()))
}

/// 找出文本里所有闭合且非空的 `{{name}}` 字节区间，用于安装内联 chip。
fn http_template_spans(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut spans = Vec::new();
    let mut offset = 0;
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let absolute_start = offset + start;
        let absolute_end = absolute_start + 2 + end + 2;
        let name = after[..end].trim();
        if !name.is_empty() {
            spans.push((absolute_start..absolute_end, name.to_string()));
        }
        offset = absolute_end;
        rest = &text[absolute_end..];
    }
    spans
}

/// 失焦：把 `{{name}}` 安装成原子 chip；聚焦：还原纯文本继续编辑。
fn http_tokenize_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let text = input.read(cx).value().to_string();
    if http_template_spans(&text).is_empty() {
        http_plain_input(input, window, cx);
        return;
    }
    // 已装好 chip 就不重复 set_value，避免每次渲染重置滚动/光标。
    if !input.read(cx).tokens().is_empty() {
        return;
    }
    let mut content = InputContent::new(text.clone());
    for (range, name) in http_template_spans(&text) {
        let slice = text[range.clone()].to_string();
        if let Ok(next) = content
            .clone()
            .with_token(range, InlineToken::new(name, slice))
        {
            content = next;
        }
    }
    input.update(cx, |input, cx| input.set_value(content, window, cx));
}

fn http_plain_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    if input.read(cx).tokens().is_empty() {
        return;
    }
    let text = input.read(cx).value().to_string();
    input.update(cx, |input, cx| input.set_value(text, window, cx));
}

/// chip 渲染：未失焦时占位符直接显示解析值；未定义变量保留 `{{name}}` 并用危险色。
fn http_token_renderer(
    values: std::collections::BTreeMap<String, (String, bool)>,
    colors: UiColors,
) -> impl Fn(&InlineTokenContext, &mut Window, &mut App) -> AnyElement + 'static {
    move |context, _, _| {
        let name = context.token().id().to_string();
        let (display, missing) = match values.get(&name) {
            Some((value, missing)) => (value.clone(), *missing),
            None => (context.token().text().to_string(), false),
        };
        div()
            .px(px(2.))
            .max_w(context.available_width())
            .overflow_hidden()
            .rounded(px(3.))
            .bg(if missing {
                colors.danger.opacity(0.14)
            } else {
                colors.info.opacity(0.14)
            })
            .text_color(if missing { colors.danger } else { colors.info })
            .child(div().overflow_hidden().text_ellipsis().child(display))
            .into_any_element()
    }
}

/// 参数表 / 请求头表里的 chip 保持 `{{name}}` 原样：表里编辑的是模板，
/// 真实值只在接口路径里预览；未定义变量用危险色提示。
fn http_raw_token_renderer(
    values: std::collections::BTreeMap<String, (String, bool)>,
    colors: UiColors,
) -> impl Fn(&InlineTokenContext, &mut Window, &mut App) -> AnyElement + 'static {
    move |context, _, _| {
        let name = context.token().id().to_string();
        let missing = values.get(&name).is_some_and(|(_, missing)| *missing);
        div()
            .px(px(2.))
            .max_w(context.available_width())
            .overflow_hidden()
            .rounded(px(3.))
            .bg(if missing {
                colors.danger.opacity(0.14)
            } else {
                colors.info.opacity(0.14)
            })
            .text_color(if missing { colors.danger } else { colors.info })
            .child(
                div()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(context.token().text().to_string()),
            )
            .into_any_element()
    }
}

/// 悬停卡片：逐条列出字段里的变量名与解析值。
fn http_template_card(rows: &[(String, String, bool)], colors: UiColors) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w(px(180.))
        .max_w(px(360.));
    for (name, value, missing) in rows {
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(name.clone()),
                )
                .child(if *missing {
                    div()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.danger)
                        .child(tr("app.http.env.missing").replace("%{names}", name))
                } else {
                    div()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.text)
                        .truncate()
                        .child(value.clone())
                }),
        );
    }
    card
}

/// 完整 URL 模式：显式 http(s)，或以模板开头的 URL（`{{base}}/...`）。
/// 其余按接口路径处理，Host 来自环境前置 URL 或自定义 Host。
fn http_url_is_absolute(text: &str) -> bool {
    let text = text.trim_start();
    let lower = text.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || text.starts_with("{{")
}

/// 拼接 Host 与接口路径；Host 没写协议时默认 https，路径首尾斜杠归一化。
fn http_join_host_path(host: &str, path: &str) -> String {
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

/// 全局参数的名称与值同样支持 `{{变量}}`；停用的参数不参与解析。
///
/// 未定义变量保留字面量继续发送，与请求 URL / 请求头 / 请求体的处理一致。
fn resolve_http_global_params(
    params: &[HttpGlobalParam],
    vars: &BTreeMap<String, String>,
) -> Vec<HttpGlobalParam> {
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

fn http_method_color(method: HttpMethod, colors: UiColors) -> gpui::Rgba {
    match method {
        HttpMethod::Get | HttpMethod::Head | HttpMethod::Options => colors.info,
        HttpMethod::Post | HttpMethod::Patch => colors.success,
        HttpMethod::Put => colors.warning,
        HttpMethod::Delete => colors.danger,
    }
}

/// 请求方法下拉：一个带颜色的按钮 + 7 个选项，替代横排按钮条。
fn http_method_picker(
    tab_id: TabId,
    method: HttpMethod,
    url: Entity<InputState>,
    headers: Entity<gpui_component::input::TextareaState>,
    body: Entity<EditorState>,
    view: WeakEntity<NavicatMain>,
    colors: UiColors,
) -> Popover {
    let color = http_method_color(method, colors);
    let trigger = Button::new(("http-method-trigger", tab_id.0))
        .debug_selector(move || format!("http-method-trigger:{}", tab_id.0))
        .min_w(px(96.))
        .h(px(34.))
        .rounded(colors.radius)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_alt)
        .dropdown_caret(true)
        .child(
            div()
                .whitespace_nowrap()
                .text_size(ui_text_size(12.))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(color)
                .child(method.as_str()),
        );

    Popover::new(gpui::ElementId::Name(SharedString::from(format!(
        "http-method-picker-{}",
        tab_id.0
    ))))
    .anchor(Anchor::TopLeft)
    .trigger(trigger)
    // 调试入口：截图验证方法下拉布局（仅 debug 构建）。
    .default_open(
        cfg!(debug_assertions) && std::env::var("FLUXDB_DEBUG_OPEN_METHOD_PICKER").is_ok(),
    )
    .content(move |_, _, cx| {
        let popover = cx.entity().downgrade();
        let mut panel = div()
            .w(px(150.))
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.panel_bg)
            .shadow_md()
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5();
        // 需要在闭包里拿到 popover 句柄，重新构造选项。
        for item_method in HttpMethod::ALL {
            let item_color = http_method_color(item_method, colors);
            let selector = format!("http-method:{}:{}", item_method.as_str(), tab_id.0);
            let (url, headers, body) = (url.clone(), headers.clone(), body.clone());
            let view = view.clone();
            let popover = popover.clone();
            panel = panel.child(
                div()
                    .debug_selector(move || selector.clone())
                    .h(px(28.))
                    .px_2()
                    .rounded(colors.radius * 0.5)
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(if method == item_method {
                        colors.tree_selected
                    } else {
                        colors.panel_bg
                    })
                    .hover(move |style| style.bg(colors.hover))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(ui_text_size(11.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(item_color)
                            .child(item_method.as_str()),
                    )
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.http_update_request(
                                tab_id,
                                item_method,
                                &url,
                                &headers,
                                &body,
                                cx,
                            );
                        });
                        let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                        cx.stop_propagation();
                    }),
            );
        }
        panel
    })
}

/// 拆分模式 Host 控件：可编辑输入框 + 环境前置 URL 下拉。
fn http_host_picker(
    tab_id: TabId,
    host_input: Entity<InputState>,
    active: Option<String>,
    envs: Vec<HttpEnvironment>,
    view: WeakEntity<NavicatMain>,
    colors: UiColors,
) -> Div {
    let trigger = Button::new(("http-host-trigger", tab_id.0))
        .debug_selector(move || format!("http-host-trigger:{}", tab_id.0))
        .ghost()
        .xsmall()
        .h(px(28.))
        .w(px(26.))
        .child(app_icon(AppIcon::ChevronDown, 13., colors.muted));
    let active_for_items = active.clone();
    let make_item = {
        let view = view.clone();
        move |env: HttpEnvironment, popover: WeakEntity<PopoverState>| {
            let view = view.clone();
            let selected = active_for_items.as_deref() == Some(env.id.as_str());
            let selector = format!("http-host-option:{}", env.id);
            let host_label = if env.base_url.trim().is_empty() {
                tr("app.http.host_no_base").to_string()
            } else {
                env.base_url.clone()
            };
            let env_id = env.id.clone();
            div()
                .debug_selector(move || selector.clone())
                .w_full()
                .px_2()
                .py_1p5()
                .rounded(colors.radius * 0.5)
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .when(selected, |this| this.bg(colors.tree_selected))
                .when(!selected, |this| {
                    this.hover(move |style| style.bg(colors.hover))
                })
                .child(
                    div()
                        .size(px(14.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { colors.info } else { colors.border })
                        .when(selected, |this| this.bg(colors.info))
                        .child(
                            div()
                                .size(px(6.))
                                .m_auto()
                                .rounded_full()
                                .bg(colors.panel_bg),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(12.))
                        .text_color(if selected { colors.text } else { colors.muted })
                        .child(host_label),
                )
                .child(
                    div()
                        .flex_none()
                        .max_w(px(120.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(env.name.clone()),
                )
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    let env_id = env_id.clone();
                    let _ = view.update(cx, |this, cx| {
                        this.http_select_env_for_host(tab_id, env_id, window, cx);
                    });
                    let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                    cx.stop_propagation();
                })
        }
    };

    let picker = Popover::new(gpui::ElementId::Name(SharedString::from(format!(
        "http-host-picker-{}",
        tab_id.0
    ))))
    .anchor(Anchor::TopLeft)
    .trigger(trigger)
    .content({
        let view = view.clone();
        move |_, _window, cx| {
            let popover = cx.entity().downgrade();
            let mut list = div()
                .w(px(340.))
                .flex()
                .flex_col()
                .gap_0p5()
                .p_1()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow_md()
                .max_h(px(320.))
                .overflow_y_scrollbar();
            if envs.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .py_2()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(tr("app.http.env.empty")),
                );
            }
            for env in envs.clone() {
                list = list.child(make_item(env, popover.clone()));
            }
            let view = view.clone();
            list.child(
                div()
                    .debug_selector(|| "http-host-manage".to_string())
                    .mt_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(colors.border_soft)
                    .px_2()
                    .py_1p5()
                    .rounded(colors.radius * 0.5)
                    .cursor_pointer()
                    .text_size(ui_text_size(12.))
                    .text_color(colors.muted)
                    .hover(move |style| style.bg(colors.hover))
                    .child(tr("app.http.env.manage"))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.http_env_manager_open_modal(window, cx);
                        });
                        cx.stop_propagation();
                    }),
            )
        }
    });

    div()
        .flex_none()
        .w(px(250.))
        .h(px(30.))
        .flex()
        .items_center()
        .rounded(colors.radius)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_alt)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .debug_selector(move || format!("http-host-input:{}", tab_id.0))
                .child(
                    Input::new(&host_input)
                        .h(px(28.))
                        .border_0()
                        .bg(gpui::transparent_black()),
                ),
        )
        .child(picker)
}

/// 请求体右上角的查找/替换浮层，行为对齐 VS Code：不占正文行，浮在编辑器上。
#[derive(Clone)]
struct HttpBodySearchResizeDrag;

impl Render for HttpBodySearchResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// 请求 / 响应面板之间的上下拖拽分隔条。
#[derive(Clone)]
struct HttpRequestPanelResizeDrag;

impl Render for HttpRequestPanelResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

fn http_body_search_overlay(
    tab_id: TabId,
    query: &Entity<InputState>,
    replace_input: &Entity<InputState>,
    replace_mode: bool,
    width: f32,
    editor: &Entity<EditorState>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement + use<> {
    let session = editor.read(cx).search_session().clone();
    let label = session.matcher.label();
    let has_matches = !session.matcher.is_empty();
    let case_insensitive = session.case_insensitive;
    let icon_button =
        |id: (&'static str, u64), icon: IconName| Button::new(id).xsmall().ghost().icon(icon);
    let find_row = h_flex()
        .w_full()
        .gap_1()
        .items_center()
        .child(
            icon_button(
                ("http-body-search-toggle-replace", tab_id.0),
                if replace_mode {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let next = !this
                    .http_body_search_replace_mode
                    .get(&tab_id)
                    .copied()
                    .unwrap_or(false);
                this.http_body_search_replace_mode.insert(tab_id, next);
                cx.notify();
            })),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(Input::new(query).small().focus_bordered(false)),
        )
        .child(
            icon_button(("http-body-search-case", tab_id.0), IconName::CaseSensitive)
                .selected(!case_insensitive)
                .toggled(!case_insensitive)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.http_body_search_toggle_case(tab_id, cx);
                })),
        )
        .child(
            icon_button(("http-body-search-prev", tab_id.0), IconName::ChevronLeft)
                .disabled(!has_matches)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(editor) = this.http_body_inputs.get(&tab_id).cloned() {
                        editor.update(cx, |editor, cx| {
                            editor.previous_search_match(cx);
                        });
                    }
                    cx.notify();
                })),
        )
        .child(
            icon_button(("http-body-search-next", tab_id.0), IconName::ChevronRight)
                .disabled(!has_matches)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(editor) = this.http_body_inputs.get(&tab_id).cloned() {
                        editor.update(cx, |editor, cx| {
                            editor.next_search_match(cx);
                        });
                    }
                    cx.notify();
                })),
        )
        .child(
            div()
                .min_w(px(42.))
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .text_center()
                .child(label),
        )
        .child(
            icon_button(("http-body-search-close", tab_id.0), IconName::Close).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.http_body_search_close(tab_id, window, cx);
                }),
            ),
        );
    let replace_row = h_flex()
        .w_full()
        .pl(px(24.))
        .gap_1()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(Input::new(replace_input).small().focus_bordered(false)),
        )
        .child(
            Button::new(("http-body-search-replace", tab_id.0))
                .small()
                .label(tr("app.http.body_replace"))
                .disabled(!has_matches)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.http_body_search_replace(tab_id, false, window, cx);
                })),
        )
        .child(
            Button::new(("http-body-search-replace-all", tab_id.0))
                .debug_selector(move || format!("http-body-search-replace-all:{}", tab_id.0))
                .small()
                .label(tr("app.http.body_replace_all"))
                .disabled(!has_matches)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.http_body_search_replace(tab_id, true, window, cx);
                })),
        );
    div()
        .id(("http-body-search", tab_id.0))
        .debug_selector(move || format!("http-body-search:{}", tab_id.0))
        .absolute()
        .top(px(6.))
        .right(px(8.))
        .w(px(width))
        .occlude()
        .flex()
        .flex_col()
        .gap_1()
        .py_2()
        .pl(px(8.))
        .pr_2()
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_alt)
        .shadow_md()
        .on_key_down(
            cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.http_body_search_close(tab_id, window, cx);
                    cx.stop_propagation();
                }
            }),
        )
        // 左边缘拖拽改宽度，与 VS Code 一致。
        .child(
            div()
                .id(("http-body-search-resize", tab_id.0))
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(5.))
                .cursor_ew_resize()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        let width = this
                            .http_body_search_widths
                            .get(&tab_id)
                            .copied()
                            .unwrap_or(360.);
                        this.http_body_search_resize_start = Some(HttpBodySearchResizeStart {
                            tab_id,
                            x: f32::from(event.position.x),
                            width,
                        });
                        cx.stop_propagation();
                    }),
                )
                .on_drag(HttpBodySearchResizeDrag, |drag, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| drag.clone())
                })
                .on_drag_move(cx.listener(
                    move |this, event: &DragMoveEvent<HttpBodySearchResizeDrag>, _, cx| {
                        if let Some(start) = this.http_body_search_resize_start
                            && start.tab_id == tab_id
                        {
                            let delta = start.x - f32::from(event.event.position.x);
                            this.http_body_search_widths
                                .insert(tab_id, (start.width + delta).clamp(280., 900.));
                            cx.notify();
                        }
                        cx.stop_propagation();
                    },
                ))
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
        )
        .child(find_row)
        .when(replace_mode, |this| this.child(replace_row))
}

fn http_request_content(
    tab_id: TabId,
    request: &HttpRequestState,
    this: &mut NavicatMain,
    window: &mut Window,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let (url_input, headers_input, body_input, tests_input) =
        this.http_request_inputs(tab_id, request, window, cx);
    let section = *this.http_request_section.entry(tab_id).or_default();
    let header_rows = this.http_header_rows(tab_id, &headers_input, window, cx);
    let param_rows = this.http_param_rows(tab_id, window, cx);
    let header_text = headers_input.read(cx).value().to_string();
    let auto_headers = http_auto_headers(&header_text);
    // 计数与 Apifox 一致：用户行 + 自动生成的请求头。
    let header_count = header_rows + auto_headers.len();
    let param_count = param_rows;
    let method_picker = http_method_picker(
        tab_id,
        request.method,
        url_input.clone(),
        headers_input.clone(),
        body_input.clone(),
        cx.entity().downgrade(),
        colors,
    );

    let sending = request.sending;
    let send_label = if sending {
        tr("app.http.cancel")
    } else {
        tr("app.http.send")
    };
    let (send_url, send_headers, send_body) =
        (url_input.clone(), headers_input.clone(), body_input.clone());
    let (save_url, save_headers, save_body) =
        (url_input.clone(), headers_input.clone(), body_input.clone());
    let url_value = url_input.read(cx).value().to_string();
    let full_url = http_url_is_absolute(&url_value);
    // 输入框始终可编辑；失焦时 `{{var}}` 渲染成 chip，悬停显示变量值。
    let url_tokens = this.http_token_values(tab_id, &url_value, cx);
    let url_missing = url_tokens.values().any(|(_, missing)| *missing);
    let url_hover_rows: Vec<(String, String, bool)> = url_tokens
        .iter()
        .map(|(name, (value, missing))| (name.clone(), value.clone(), *missing))
        .collect();
    let host_input = (!full_url).then(|| this.http_host_input(tab_id, request, window, cx));
    let host_picker = host_input.map(|host_input| {
        http_host_picker(
            tab_id,
            host_input,
            this.http_active_environment.clone(),
            this.controller.state().settings.http_environments.clone(),
            cx.entity().downgrade(),
            colors,
        )
    });
    let request_bar = div()
        .flex_none()
        .h(px(50.))
        .px_3()
        .flex()
        .items_center()
        .gap_2p5()
        .child(method_picker)
        .when_some(host_picker, |this, picker| this.child(picker))
        .child(
            div()
                .id(format!("http-url-field:{}", tab_id.0))
                .flex_1()
                .min_w(px(0.))
                .h(px(30.))
                .flex()
                .items_center()
                .px_1()
                .rounded(colors.radius)
                .border_1()
                .border_color(if url_missing {
                    colors.danger
                } else {
                    colors.border
                })
                .bg(colors.input_bg)
                .when(!url_hover_rows.is_empty(), |this| {
                    let rows = url_hover_rows.clone();
                    this.tooltip(move |window, cx| {
                        let rows = rows.clone();
                        Tooltip::element(move |_, _| http_template_card(&rows, colors))
                            .build(window, cx)
                    })
                })
                .child(
                    Input::new(&url_input)
                        .h(px(28.))
                        .border_0()
                        .bg(gpui::transparent_black())
                        .token(http_token_renderer(url_tokens.clone(), colors)),
                ),
        )
        .child(
            Button::new(("http-send", tab_id.0))
                // 无头端到端用例按标签页 id 点击「发送」。
                .debug_selector(move || format!("http-send:{}", tab_id.0))
                .label(send_label)
                .small()
                .primary()
                .on_click(cx.listener(move |this, _, window, cx| {
                    if sending {
                        this.cancel_http_request(tab_id, cx);
                    } else {
                        this.send_http_request(
                            tab_id,
                            &send_url,
                            &send_headers,
                            &send_body,
                            window,
                            cx,
                        );
                    }
                })),
        )
        .child(
            Button::new(("http-save", tab_id.0))
                .debug_selector(move || format!("http-save:{}", tab_id.0))
                .label(tr("app.http.save"))
                .small()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.save_http_request(
                        tab_id,
                        &save_url,
                        &save_headers,
                        &save_body,
                        window,
                        cx,
                    );
                })),
        );

    // 分区标签：同一时刻只显示一个编辑器，避免两块空白输入框并排。
    let reload_headers = headers_input.clone();
    let bulk_reload_headers = headers_input.clone();
    let raw_reload_headers = headers_input.clone();
    let reload_params = url_input.clone();
    let params_tab = div()
        .id(("http-request-section-params", tab_id.0))
        .debug_selector(move || format!("http-request-section:params:{}", tab_id.0))
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpRequestSection::Params, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpRequestSection::Params, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.params"))
        .child(
            div()
                .ml_1()
                .min_w(px(18.))
                .h(px(18.))
                .px_1()
                .rounded_full()
                .bg(colors.panel_alt)
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui_text_size(10.))
                .text_color(colors.muted)
                .child(param_count.to_string()),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.http_reload_param_rows(tab_id, &reload_params, window, cx);
                this.http_request_section
                    .insert(tab_id, HttpRequestSection::Params);
                cx.stop_propagation();
            }),
        );
    let headers_tab = div()
        .id(("http-request-section-headers", tab_id.0))
        .debug_selector(move || format!("http-request-section:headers:{}", tab_id.0))
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        // 批量编辑属于请求头分区，两种编辑方式共用同一个标签高亮。
        .when(
            matches!(
                section,
                HttpRequestSection::Headers | HttpRequestSection::Raw
            ),
            |this| this.border_color(colors.info).text_color(colors.text),
        )
        .when(
            !matches!(
                section,
                HttpRequestSection::Headers | HttpRequestSection::Raw
            ),
            |this| {
                this.border_color(gpui::transparent_black())
                    .text_color(colors.muted)
                    .hover(move |style| style.text_color(colors.text))
            },
        )
        .child(tr("app.http.headers"))
        .child(
            div()
                .ml_1()
                .min_w(px(18.))
                .h(px(18.))
                .px_1()
                .rounded_full()
                .bg(colors.panel_alt)
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui_text_size(10.))
                .text_color(colors.muted)
                .child(header_count.to_string()),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.http_reload_header_rows(tab_id, &reload_headers, window, cx);
                this.http_request_section
                    .insert(tab_id, HttpRequestSection::Headers);
                cx.stop_propagation();
            }),
        );
    let body_tab = div()
        .id(("http-request-section-body", tab_id.0))
        .debug_selector(move || format!("http-request-section:body:{}", tab_id.0))
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpRequestSection::Body, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpRequestSection::Body, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.body"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_request_section
                    .insert(tab_id, HttpRequestSection::Body);
                cx.stop_propagation();
            }),
        );
    let auth_tab = div()
        .id(("http-request-section-auth", tab_id.0))
        .debug_selector(move || format!("http-request-section:auth:{}", tab_id.0))
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpRequestSection::Auth, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpRequestSection::Auth, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.headers_auth"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_request_section
                    .insert(tab_id, HttpRequestSection::Auth);
                cx.stop_propagation();
            }),
        );
    let scripts_tab = div()
        .id(("http-request-section-scripts", tab_id.0))
        .debug_selector(move || format!("http-request-section:scripts:{}", tab_id.0))
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpRequestSection::Scripts, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpRequestSection::Scripts, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.scripts"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_request_section
                    .insert(tab_id, HttpRequestSection::Scripts);
                cx.stop_propagation();
            }),
        );
    let settings_tab = div()
        .id(("http-request-section-settings", tab_id.0))
        .debug_selector(move || format!("http-request-section:settings:{}", tab_id.0))
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpRequestSection::Settings, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpRequestSection::Settings, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.settings"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_request_section
                    .insert(tab_id, HttpRequestSection::Settings);
                cx.stop_propagation();
            }),
        );
    let section_tabs = div()
        .flex_none()
        .h(px(32.))
        .px_2()
        .flex()
        .items_center()
        .gap_1()
        .border_t_1()
        .border_color(colors.border_soft)
        .child(params_tab)
        .child(headers_tab)
        .child(body_tab)
        .child(auth_tab)
        .child(scripts_tab)
        .child(settings_tab);

    let editor = match section {
        HttpRequestSection::Params => {
            let param_scroll = this.http_param_scrolls.entry(tab_id).or_default().clone();
            let mut rows = div().flex().flex_col();
            for index in 0..param_rows {
                let key = this
                    .http_param_name_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("参数 key 输入框必须已创建");
                let value = this
                    .http_param_value_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("参数 value 输入框必须已创建");
                let enabled = this
                    .http_param_enabled
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(true);
                let description = this
                    .http_param_description_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("参数说明输入框必须已创建");
                // 输入框始终可编辑；失焦时 `{{var}}` 渲染成 chip，悬停显示变量值。
                let value_text = value.read(cx).value().to_string();
                let value_tokens = this.http_token_values(tab_id, &value_text, cx);
                let value_missing = value_tokens.values().any(|(_, missing)| *missing);
                let value_hover_rows: Vec<(String, String, bool)> = value_tokens
                    .iter()
                    .map(|(name, (resolved, missing))| (name.clone(), resolved.clone(), *missing))
                    .collect();
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!(
                            "http-param-row-{}-{}",
                            tab_id.0, index
                        )))
                        .debug_selector(move || format!("http-param-row:{}:{}", tab_id.0, index))
                        .h(px(34.))
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(colors.border_soft)
                        .bg(colors.input_bg)
                        .hover(move |style| style.bg(colors.hover))
                        .child(
                            div()
                                .w(px(34.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    Checkbox::new(SharedString::from(format!(
                                        "http-param-enabled-{}-{}",
                                        tab_id.0, index
                                    )))
                                    .checked(enabled)
                                    .on_click(cx.listener(move |this, checked, window, cx| {
                                        this.http_param_enabled.insert((tab_id, index), *checked);
                                        this.http_sync_params_to_url(tab_id, window, cx);
                                        cx.notify();
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .w(px(180.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .debug_selector({
                                            let selector =
                                                format!("http-param-name:{}:{}", tab_id.0, index);
                                            move || selector.clone()
                                        })
                                        .child(
                                            Input::new(&key)
                                                .h(px(28.))
                                                .border_0()
                                                .bg(gpui::transparent_black()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .debug_selector({
                                            let selector =
                                                format!("http-param-value:{}:{}", tab_id.0, index);
                                            move || selector.clone()
                                        })
                                        .child(
                                            div()
                                                .id(format!(
                                                    "http-param-field:{}:{}",
                                                    tab_id.0, index
                                                ))
                                                .w_full()
                                                .h_full()
                                                .flex()
                                                .items_center()
                                                .px_1()
                                                .when(value_missing, |this| {
                                                    this.border_1()
                                                        .border_color(colors.danger)
                                                        .rounded(px(2.))
                                                })
                                                .when(!value_hover_rows.is_empty(), |this| {
                                                    let rows = value_hover_rows.clone();
                                                    this.tooltip(move |window, cx| {
                                                        let rows = rows.clone();
                                                        Tooltip::element(move |_, _| {
                                                            http_template_card(&rows, colors)
                                                        })
                                                        .build(window, cx)
                                                    })
                                                })
                                                .child(
                                                    Input::new(&value)
                                                        .h(px(28.))
                                                        .border_0()
                                                        .bg(gpui::transparent_black())
                                                        .token(http_raw_token_renderer(
                                                            value_tokens.clone(),
                                                            colors,
                                                        )),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .debug_selector({
                                            let selector = format!(
                                                "http-param-description:{}:{}",
                                                tab_id.0, index
                                            );
                                            move || selector.clone()
                                        })
                                        .child(
                                            Input::new(&description)
                                                .h(px(28.))
                                                .border_0()
                                                .bg(gpui::transparent_black()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w(px(74.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "http-param-remove-{}-{}",
                                        tab_id.0, index
                                    )))
                                    .debug_selector(move || {
                                        format!("http-param-remove:{}:{}", tab_id.0, index)
                                    })
                                    .xsmall()
                                    .ghost()
                                    .child(app_icon(AppIcon::Close, 13., colors.muted))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.http_remove_param_row(tab_id, index, window, cx);
                                    })),
                                ),
                        ),
                );
            }
            let head = div()
                .h(px(28.))
                .flex()
                .items_center()
                .bg(colors.panel_alt)
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(colors.muted)
                .child(
                    div()
                        .w(px(34.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child("✓"),
                )
                .child(
                    div()
                        .w(px(180.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .px_2()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(tr("app.http.param_key")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .flex()
                        .items_center()
                        .px_2()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(tr("app.http.param_value")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .flex()
                        .items_center()
                        .px_2()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(tr("app.http.param_description")),
                )
                .child(
                    div()
                        .w(px(74.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .child(
                            div()
                                .debug_selector(move || format!("http-param-bulk:{}", tab_id.0))
                                .size(px(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .rounded(colors.radius)
                                .hover(move |style| style.bg(colors.hover))
                                .child(app_icon(AppIcon::List, 14., colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        this.http_param_bulk_open(tab_id, window, cx);
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(move || {
                                    format!("http-param-ai-disabled:{}", tab_id.0)
                                })
                                .size(px(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(colors.radius)
                                .opacity(0.4)
                                .child(app_icon(AppIcon::Bot, 14., colors.muted)),
                        ),
                );
            div().flex_none().px_3().pb_2().child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        div()
                            .id(("http-param-table", tab_id.0))
                            // 同请求头表格：原生滚动才能在大行数下真正滚动。
                            .max_h(px(320.))
                            .min_h(px(0.))
                            .track_scroll(&param_scroll)
                            .overflow_y_scroll()
                            .rounded(colors.radius_lg)
                            .border_1()
                            .border_color(colors.border_soft)
                            .bg(colors.input_bg)
                            .child(head)
                            .child(rows)
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "http-param-add-row-{}",
                                        tab_id.0
                                    )))
                                    .debug_selector(move || {
                                        format!("http-param-add-row:{}", tab_id.0)
                                    })
                                    .h(px(34.))
                                    .flex()
                                    .items_center()
                                    .border_t_1()
                                    .border_color(colors.border_soft)
                                    .bg(colors.panel_alt)
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(colors.hover))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            this.http_add_param_row(tab_id, cx);
                                            cx.stop_propagation();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(px(34.))
                                            .flex_none()
                                            .h_full()
                                            .border_r_1()
                                            .border_color(colors.border_soft),
                                    )
                                    .child(
                                        div()
                                            .w(px(180.))
                                            .flex_none()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .px_2()
                                            .border_r_1()
                                            .border_color(colors.border_soft)
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(tr("app.http.param_add")),
                                    )
                                    .child(div().flex_1().h_full())
                                    .child(div().w(px(96.)).flex_none().h_full())
                                    .child(div().w(px(160.)).flex_none().h_full())
                                    .child(div().w(px(74.)).flex_none().h_full())
                                    .child(div().w(px(50.)).flex_none().h_full()),
                            ),
                    )
                    .vertical_scrollbar(&param_scroll),
            )
        }
        HttpRequestSection::Headers => {
            let toggle_headers = headers_input.clone();
            let hide_auto = this.http_hide_auto_headers;
            let auto_disabled = this
                .http_auto_header_disabled
                .get(&tab_id)
                .cloned()
                .unwrap_or_default();
            let scroll = this.http_header_scrolls.entry(tab_id).or_default().clone();
            let mut rows = div().flex().flex_col();
            for index in 0..header_rows {
                let key = this
                    .http_header_key_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("请求头 key 输入框必须已创建");
                let value = this
                    .http_header_value_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("请求头 value 输入框必须已创建");
                let enabled = this
                    .http_header_enabled
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(true);
                // 输入框始终可编辑；失焦时 `{{var}}` 渲染成 chip，悬停显示变量值。
                let value_text = value.read(cx).value().to_string();
                let value_tokens = this.http_token_values(tab_id, &value_text, cx);
                let value_missing = value_tokens.values().any(|(_, missing)| *missing);
                let value_hover_rows: Vec<(String, String, bool)> = value_tokens
                    .iter()
                    .map(|(name, (resolved, missing))| (name.clone(), resolved.clone(), *missing))
                    .collect();
                let toggle = toggle_headers.clone();
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!(
                            "http-header-row-{}-{}",
                            tab_id.0, index
                        )))
                        .debug_selector(move || format!("http-header-row:{}:{}", tab_id.0, index))
                        .h(px(34.))
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(colors.border_soft)
                        .hover(move |style| style.bg(colors.panel_alt))
                        .child(
                            div()
                                .w(px(34.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    Checkbox::new(SharedString::from(format!(
                                        "http-header-enabled-{}-{}",
                                        tab_id.0, index
                                    )))
                                    .checked(enabled)
                                    .on_click(cx.listener(move |this, checked, window, cx| {
                                        this.http_set_header_row_enabled(
                                            tab_id, index, *checked, &toggle, window, cx,
                                        );
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .w(px(180.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .debug_selector({
                                            let selector =
                                                format!("http-header-key:{}:{}", tab_id.0, index);
                                            move || selector.clone()
                                        })
                                        .child(
                                            Input::new(&key)
                                                .h(px(28.))
                                                .border_0()
                                                .bg(gpui::transparent_black()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .debug_selector({
                                            let selector =
                                                format!("http-header-value:{}:{}", tab_id.0, index);
                                            move || selector.clone()
                                        })
                                        .child(
                                            div()
                                                .id(format!(
                                                    "http-header-field:{}:{}",
                                                    tab_id.0, index
                                                ))
                                                .w_full()
                                                .h_full()
                                                .flex()
                                                .items_center()
                                                .px_1()
                                                .when(value_missing, |this| {
                                                    this.border_1()
                                                        .border_color(colors.danger)
                                                        .rounded(px(2.))
                                                })
                                                .when(!value_hover_rows.is_empty(), |this| {
                                                    let rows = value_hover_rows.clone();
                                                    this.tooltip(move |window, cx| {
                                                        let rows = rows.clone();
                                                        Tooltip::element(move |_, _| {
                                                            http_template_card(&rows, colors)
                                                        })
                                                        .build(window, cx)
                                                    })
                                                })
                                                .child(
                                                    Input::new(&value)
                                                        .h(px(28.))
                                                        .border_0()
                                                        .bg(gpui::transparent_black())
                                                        .token(http_raw_token_renderer(
                                                            value_tokens.clone(),
                                                            colors,
                                                        )),
                                                ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w(px(74.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "http-header-remove-{}-{}",
                                        tab_id.0, index
                                    )))
                                    .debug_selector(move || {
                                        format!("http-header-remove:{}:{}", tab_id.0, index)
                                    })
                                    .xsmall()
                                    .ghost()
                                    .child(app_icon(AppIcon::Close, 13., colors.muted))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.http_remove_header_row(tab_id, index, window, cx);
                                    })),
                                ),
                        ),
                );
            }
            let mut auto_rows = div().flex().flex_col();
            if !hide_auto {
                for (name, value) in &auto_headers {
                    let row_selector = format!(
                        "http-header-auto:{}:{}",
                        tab_id.0,
                        name.to_ascii_lowercase()
                    );
                    let row_id = format!(
                        "http-header-auto-{}-{}",
                        tab_id.0,
                        name.to_ascii_lowercase()
                    );
                    let value_text: SharedString = match value {
                        Some(text) => SharedString::from(*text),
                        None => tr("app.http.auto_header_computed"),
                    };
                    let locked = fluxdb_app::HTTP_AUTO_HEADERS_LOCKED
                        .iter()
                        .any(|item| item.eq_ignore_ascii_case(*name));
                    let enabled = locked || !auto_disabled.contains(*name);
                    let toggle_name = (*name).to_string();
                    auto_rows = auto_rows.child(
                        div()
                            .id(SharedString::from(row_id))
                            .debug_selector(move || row_selector.clone())
                            .h(px(34.))
                            .flex()
                            .items_center()
                            .border_t_1()
                            .border_color(colors.border_soft)
                            .child(
                                div()
                                    .w(px(34.))
                                    .flex_none()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .border_r_1()
                                    .border_color(colors.border_soft)
                                    .text_color(colors.muted)
                                    .when(locked, |this| this.child("✓"))
                                    .when(!locked, |this| {
                                        this.child(
                                            Checkbox::new(SharedString::from(format!(
                                                "http-header-auto-enabled-{}-{}",
                                                tab_id.0,
                                                name.to_ascii_lowercase()
                                            )))
                                            .debug_selector({
                                                let selector = format!(
                                                    "http-header-auto-enabled:{}:{}",
                                                    tab_id.0,
                                                    name.to_ascii_lowercase()
                                                );
                                                move || selector.clone()
                                            })
                                            .checked(enabled)
                                            .on_click(cx.listener(move |this, checked, _, cx| {
                                                let set = this
                                                    .http_auto_header_disabled
                                                    .entry(tab_id)
                                                    .or_default();
                                                if *checked {
                                                    set.remove(&toggle_name);
                                                } else {
                                                    set.insert(toggle_name.clone());
                                                }
                                                cx.notify();
                                            })),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .w(px(180.))
                                    .flex_none()
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .px_2()
                                    .border_r_1()
                                    .border_color(colors.border_soft)
                                    .text_size(ui_text_size(12.))
                                    .text_color(colors.muted)
                                    .child(*name),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .px_2()
                                    .border_r_1()
                                    .border_color(colors.border_soft)
                                    .text_size(ui_text_size(12.))
                                    .text_color(colors.muted)
                                    .child(value_text),
                            )
                            .child(
                                div()
                                    .w(px(74.))
                                    .flex_none()
                                    .h_full()
                                    .border_l_1()
                                    .border_color(colors.border_soft),
                            ),
                    );
                }
            }
            let head = div()
                .h(px(28.))
                .flex()
                .items_center()
                .bg(colors.panel_alt)
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(colors.muted)
                .child(
                    div()
                        .w(px(34.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child("✓"),
                )
                .child(
                    div()
                        .w(px(180.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .px_2()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(tr("app.http.header_key")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .flex()
                        .items_center()
                        .px_2()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(tr("app.http.header_value")),
                )
                .child(
                    div()
                        .w(px(74.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .pr_2()
                        .border_l_1()
                        .border_color(colors.border_soft)
                        .child(
                            // 与 Postman 的 Bulk Edit 一致：切到纯文本批量编辑请求头。
                            div()
                                .id(("http-header-bulk", tab_id.0))
                                .debug_selector(move || format!("http-header-bulk:{}", tab_id.0))
                                .size(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .rounded(colors.radius)
                                .hover(move |style| style.bg(colors.hover))
                                .child(app_icon(AppIcon::List, 14., colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        this.http_reload_header_rows(
                                            tab_id,
                                            &bulk_reload_headers,
                                            window,
                                            cx,
                                        );
                                        this.http_request_section
                                            .insert(tab_id, HttpRequestSection::Raw);
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .id(("http-auto-headers-toggle", tab_id.0))
                                .debug_selector(move || {
                                    format!("http-auto-headers-toggle:{}", tab_id.0)
                                })
                                .h(px(22.))
                                .px_1()
                                .flex()
                                .items_center()
                                .gap_1()
                                .rounded(colors.radius)
                                .cursor_pointer()
                                .text_size(ui_text_size(10.))
                                .text_color(colors.muted)
                                .hover(move |style| style.bg(colors.hover).text_color(colors.text))
                                .child(app_icon(
                                    if hide_auto {
                                        AppIcon::EyeOff
                                    } else {
                                        AppIcon::Eye
                                    },
                                    14.,
                                    colors.muted,
                                ))
                                .when(hide_auto, |this| this.child(auto_headers.len().to_string()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.http_set_hide_auto_headers(
                                            !this.http_hide_auto_headers,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                ),
                        ),
                );
            div()
                .flex_none()
                .px_3()
                .pb_2()
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            div()
                                .id(("http-header-table", tab_id.0))
                                // 原生滚动：`overflow_y_scrollbar` 的 Scrollable 外壳在自动高度
                                // 容器里会把视口压成内容高，行数一多就滚不动。
                                .max_h(px(320.))
                                .min_h(px(0.))
                                .track_scroll(&scroll)
                                .overflow_y_scroll()
                                .rounded(colors.radius_lg)
                                .border_1()
                                .border_color(colors.border_soft)
                                .bg(colors.input_bg)
                                .child(head)
                                .child(rows)
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "http-header-add-row-{}",
                                            tab_id.0
                                        )))
                                        .debug_selector(move || {
                                            format!("http-header-add-row:{}", tab_id.0)
                                        })
                                        .h(px(34.))
                                        .flex()
                                        .items_center()
                                        .border_t_1()
                                        .border_color(colors.border_soft)
                                        .bg(colors.panel_alt)
                                        .cursor_pointer()
                                        .hover(move |style| style.bg(colors.hover))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, window, cx| {
                                                this.http_add_header_row(tab_id, window, cx);
                                                cx.stop_propagation();
                                            }),
                                        )
                                        .child(
                                            div()
                                                .w(px(34.))
                                                .flex_none()
                                                .h_full()
                                                .border_r_1()
                                                .border_color(colors.border_soft),
                                        )
                                        .child(
                                            div()
                                                .w(px(180.))
                                                .flex_none()
                                                .h_full()
                                                .flex()
                                                .items_center()
                                                .px_2()
                                                .border_r_1()
                                                .border_color(colors.border_soft)
                                                .text_size(ui_text_size(11.))
                                                .text_color(colors.muted)
                                                .child(tr("app.http.header_add")),
                                        )
                                        .child(div().flex_1().h_full()),
                                )
                                // 自动头放在“添加请求头”下面：点添加时新行紧挨按钮出现，
                                // 不会跑到自动头上面。
                                .child(auto_rows),
                        )
                        .vertical_scrollbar(&scroll),
                )
                .child(
                    div()
                        .mt_2()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div()),
                )
        }
        HttpRequestSection::Raw => div()
            .flex_none()
            .px_3()
            .pb_2()
            .child(
                div()
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .child(tr("app.http.raw")),
                    )
                    .child(
                        div()
                            .id(("http-header-table-toggle", tab_id.0))
                            .debug_selector(move || {
                                format!("http-header-table-toggle:{}", tab_id.0)
                            })
                            .h(px(22.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded(colors.radius)
                            .cursor_pointer()
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .hover(move |style| style.bg(colors.hover).text_color(colors.text))
                            .child(tr("app.http.header_table"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    this.http_reload_header_rows(
                                        tab_id,
                                        &raw_reload_headers,
                                        window,
                                        cx,
                                    );
                                    this.http_request_section
                                        .insert(tab_id, HttpRequestSection::Headers);
                                    cx.stop_propagation();
                                }),
                            ),
                    ),
            )
            .child(
                div()
                    .h(px(180.))
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.input_bg)
                    .overflow_y_scrollbar()
                    .p_2()
                    .font_family(crate::PLATFORM_MONOSPACE_FONT)
                    .child(Textarea::new(&headers_input).h_full()),
            ),
        HttpRequestSection::Body => {
            let kind = *this.http_body_kinds.entry(tab_id).or_default();
            let language = *this.http_body_languages.entry(tab_id).or_default();
            // 类型/语言用轻量文字页签：选中态是一枚实心圆角 pill，未选中只 hover 变色。
            let kind_tab = |label: SharedString, value: HttpBodyKind| {
                let selected = kind == value;
                let selector = format!("http-body-kind:{}:{}", value.as_str(), tab_id.0);
                div()
                    .id(SharedString::from(format!(
                        "http-body-kind-tab-{}-{}",
                        value.as_str(),
                        tab_id.0
                    )))
                    .debug_selector(move || selector.clone())
                    .h(px(24.))
                    .px_2p5()
                    .flex()
                    .items_center()
                    .rounded(colors.radius)
                    .cursor_pointer()
                    .text_size(ui_text_size(12.))
                    .when(selected, |this| {
                        this.bg(colors.info)
                            .text_color(colors.panel_bg)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |this| {
                        this.text_color(colors.muted)
                            .hover(move |style| style.bg(colors.hover).text_color(colors.text))
                    })
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.http_body_kinds.insert(tab_id, value);
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
            };
            let language_tab = |value: HttpRawLanguage| {
                let selected = language == value;
                let selector = format!("http-body-language:{}:{}", value.as_str(), tab_id.0);
                div()
                    .id(SharedString::from(format!(
                        "http-body-language-tab-{}-{}",
                        value.as_str(),
                        tab_id.0
                    )))
                    .debug_selector(move || selector.clone())
                    .h(px(22.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(colors.radius)
                    .cursor_pointer()
                    .text_size(ui_text_size(11.))
                    .when(selected, |this| {
                        this.bg(colors.info)
                            .text_color(colors.panel_bg)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |this| {
                        this.text_color(colors.muted)
                            .hover(move |style| style.bg(colors.hover).text_color(colors.text))
                    })
                    .child(tr(value.label()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            let previous = *this.http_body_languages.entry(tab_id).or_default();
                            if previous != value {
                                let editor = this.http_body_inputs.get(&tab_id).cloned();
                                // 各语言各自保留正文：切走前存下当前文本，切回来再取回。
                                let current = editor
                                    .as_ref()
                                    .map(|editor| editor.read(cx).value().to_string())
                                    .unwrap_or_default();
                                let texts =
                                    this.http_body_language_texts.entry(tab_id).or_default();
                                texts.insert(previous, current);
                                let next = texts.remove(&value).unwrap_or_default();
                                this.http_body_languages.insert(tab_id, value);
                                if let Some(editor) = editor {
                                    editor.update(cx, |editor, cx| {
                                        editor.set_highlighter(value.grammar(), cx);
                                        editor.set_value(next, window, cx);
                                    });
                                }
                                // set_value 不触发 Change，切换语言后手动刷新诊断。
                                this.http_validate_body_json(tab_id, cx);
                            }
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
            };
            let format_body = body_input.clone();
            let compact_body = body_input.clone();
            // 右侧预览发送时会自动补的 Content-Type；none 不显示。
            let content_type = match kind {
                HttpBodyKind::None => None,
                HttpBodyKind::Raw => Some(language.content_type()),
                HttpBodyKind::Urlencoded => Some("application/x-www-form-urlencoded"),
                HttpBodyKind::FormData => Some("multipart/form-data"),
            };
            let toolbar = div()
                .h(px(38.))
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .border_b_1()
                .border_color(colors.border_soft)
                .child(kind_tab(tr("app.http.body_none"), HttpBodyKind::None))
                .child(kind_tab(
                    tr("app.http.body_form_data"),
                    HttpBodyKind::FormData,
                ))
                .child(kind_tab(
                    tr("app.http.body_urlencoded"),
                    HttpBodyKind::Urlencoded,
                ))
                .child(kind_tab(tr("app.http.body_raw"), HttpBodyKind::Raw))
                .when(kind == HttpBodyKind::Raw, |this| {
                    this.child(
                        div()
                            .w(px(1.))
                            .h(px(16.))
                            .mx_1()
                            .flex_none()
                            .bg(colors.border_soft),
                    )
                    .children(HttpRawLanguage::ALL.into_iter().map(language_tab))
                })
                .child(div().flex_1())
                .when_some(content_type, |this, content_type| {
                    this.child(
                        div()
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .child(content_type),
                    )
                })
                .when(
                    kind == HttpBodyKind::Raw && language == HttpRawLanguage::Json,
                    |this| {
                        this.child(
                            Button::new(("http-body-format", tab_id.0))
                                .debug_selector(move || format!("http-body-format:{}", tab_id.0))
                                .label(tr("app.http.body_format"))
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.http_format_body(tab_id, &format_body, true, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("http-body-compact", tab_id.0))
                                .debug_selector(move || format!("http-body-compact:{}", tab_id.0))
                                .label(tr("app.http.body_compact"))
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.http_format_body(tab_id, &compact_body, false, window, cx);
                                })),
                        )
                    },
                );
            let body_rows = this.http_body_rows(tab_id, window, cx);
            let mut rows = div().flex().flex_col();
            for index in 0..body_rows {
                let name = this
                    .http_body_name_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("请求体 key 输入框必须已创建");
                let value = this
                    .http_body_value_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("请求体 value 输入框必须已创建");
                let enabled = this
                    .http_body_enabled
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(true);
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!(
                            "http-body-row-{}-{}",
                            tab_id.0, index
                        )))
                        .debug_selector(move || format!("http-body-row:{}:{}", tab_id.0, index))
                        .h(px(34.))
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(colors.border_soft)
                        .bg(colors.input_bg)
                        .hover(move |style| style.bg(colors.hover))
                        .child(
                            div()
                                .w(px(34.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    Checkbox::new(SharedString::from(format!(
                                        "http-body-enabled-{}-{}",
                                        tab_id.0, index
                                    )))
                                    .checked(enabled)
                                    .on_click(cx.listener(move |this, checked, _, cx| {
                                        this.http_body_enabled.insert((tab_id, index), *checked);
                                        cx.notify();
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .w(px(180.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .debug_selector({
                                            let selector =
                                                format!("http-body-name:{}:{}", tab_id.0, index);
                                            move || selector.clone()
                                        })
                                        .child(
                                            Input::new(&name)
                                                .h(px(28.))
                                                .border_0()
                                                .bg(gpui::transparent_black()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .debug_selector({
                                            let selector =
                                                format!("http-body-value:{}:{}", tab_id.0, index);
                                            move || selector.clone()
                                        })
                                        .child(
                                            Input::new(&value)
                                                .h(px(28.))
                                                .border_0()
                                                .bg(gpui::transparent_black()),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w(px(34.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "http-body-remove-{}-{}",
                                            tab_id.0, index
                                        )))
                                        .debug_selector(move || {
                                            format!("http-body-remove:{}:{}", tab_id.0, index)
                                        })
                                        .size(px(20.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(colors.radius * 0.5)
                                        .cursor_pointer()
                                        .hover(move |style| style.bg(colors.hover))
                                        .child(app_icon(AppIcon::Close, 11., colors.muted))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                this.http_remove_body_row(tab_id, index, cx);
                                                cx.stop_propagation();
                                            }),
                                        ),
                                ),
                        ),
                );
            }
            let scroll = this.http_body_scrolls.entry(tab_id).or_default().clone();
            let table = div()
                .relative()
                .flex_none()
                .child(
                    div()
                        .id(("http-body-table", tab_id.0))
                        .max_h(px(260.))
                        .min_h(px(0.))
                        .track_scroll(&scroll)
                        .overflow_y_scroll()
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border_soft)
                        .bg(colors.input_bg)
                        .child(
                            div()
                                .h(px(30.))
                                .flex()
                                .items_center()
                                .bg(colors.panel_alt)
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(div().w(px(34.)).flex_none().h_full())
                                .child(
                                    div()
                                        .w(px(180.))
                                        .flex_none()
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .px_2()
                                        .border_r_1()
                                        .border_color(colors.border_soft)
                                        .child(tr("app.http.param_key")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .px_2()
                                        .child(tr("app.http.param_value")),
                                )
                                .child(div().w(px(34.)).flex_none().h_full()),
                        )
                        .child(rows)
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "http-body-add-row-{}",
                                    tab_id.0
                                )))
                                .debug_selector(move || format!("http-body-add-row:{}", tab_id.0))
                                .h(px(34.))
                                .flex()
                                .items_center()
                                .border_t_1()
                                .border_color(colors.border_soft)
                                .bg(colors.panel_alt)
                                .cursor_pointer()
                                .hover(move |style| style.bg(colors.hover))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.http_add_body_row(tab_id, cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(div().w(px(34.)).flex_none().h_full())
                                .child(
                                    div()
                                        .w(px(180.))
                                        .flex_none()
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .px_2()
                                        .border_r_1()
                                        .border_color(colors.border_soft)
                                        .text_size(ui_text_size(11.))
                                        .text_color(colors.muted)
                                        .child(tr("app.http.body_add_field")),
                                )
                                .child(div().flex_1().h_full()),
                        ),
                )
                .vertical_scrollbar(&scroll);
            div().flex_none().px_3().pb_2().child(
                div()
                    .rounded(colors.radius_lg)
                    .border_1()
                    .border_color(colors.border_soft)
                    .bg(colors.input_bg)
                    .overflow_hidden()
                    .child(toolbar)
                    .child(match kind {
                        HttpBodyKind::None => div()
                            .h(px(140.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(ui_text_size(12.))
                            .text_color(colors.muted)
                            .child(tr("app.http.body_none_hint")),
                        HttpBodyKind::Raw => {
                            let search_open =
                                *this.http_body_search_open.entry(tab_id).or_default();
                            let replace_mode = *this
                                .http_body_search_replace_mode
                                .entry(tab_id)
                                .or_default();
                            let (search_input, replace_input) =
                                this.http_body_search_inputs(tab_id, window, cx);
                            let search_overlay = if search_open {
                                let width = this
                                    .http_body_search_widths
                                    .get(&tab_id)
                                    .copied()
                                    .unwrap_or(360.);
                                Some(http_body_search_overlay(
                                    tab_id,
                                    &search_input,
                                    &replace_input,
                                    replace_mode,
                                    width,
                                    &body_input,
                                    colors,
                                    cx,
                                ))
                            } else {
                                None
                            };
                            div()
                                .relative()
                                .h(px(220.))
                                .px_3()
                                .py_2()
                                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                                .on_action(cx.listener(
                                    move |this, _: &gpui_component::input::Search, window, cx| {
                                        this.http_body_search_show(tab_id, false, window, cx);
                                        cx.stop_propagation();
                                    },
                                ))
                                .on_action(cx.listener(
                                    move |this, _: &gpui_component::input::Replace, window, cx| {
                                        this.http_body_search_show(tab_id, true, window, cx);
                                        cx.stop_propagation();
                                    },
                                ))
                                .child(
                                    // 去掉输入框自带边框/焦点环，避免和容器形成双框。
                                    Editor::new(&body_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .h_full(),
                                )
                                .when_some(search_overlay, |this, overlay| this.child(overlay))
                        }
                        HttpBodyKind::Urlencoded | HttpBodyKind::FormData => {
                            div().p_2().child(table)
                        }
                    }),
            )
        }
        HttpRequestSection::Auth => {
            let kind = *this.http_auth_kind.entry(tab_id).or_default();
            let current_label = http_auth_kinds()
                .iter()
                .find(|(value, _)| *value == kind)
                .map(|(_, label)| tr(label))
                .unwrap_or_default();
            let help = tr(http_auth_help_key(kind));
            let owner = cx.entity();
            let kind_trigger = Button::new(SharedString::from(format!(
                "http-auth-kind-trigger-{}",
                tab_id.0
            )))
            .debug_selector(move || format!("http-auth-kind-trigger:{}", tab_id.0))
            .label(current_label)
            .dropdown_caret(true)
            .small()
            .outline()
            .w_full()
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let mut menu = menu.min_w(px(240.));
                for (value, label) in http_auth_kinds() {
                    let value = *value;
                    let label = tr(label);
                    let owner = owner.clone();
                    let selected = value == kind;
                    let item_selector = format!("http-auth-kind:{}:{}", value.as_str(), tab_id.0);
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .debug_selector({
                                    let selector = item_selector.clone();
                                    move || selector.clone()
                                })
                                .w_full()
                                .px_2()
                                .py_1p5()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(ui_text_size(12.))
                                .child(div().w(px(14.)).flex().items_center().when(
                                    selected,
                                    |this| {
                                        this.child(app_icon_box(
                                            AppIcon::Check,
                                            12.,
                                            10.,
                                            colors.text,
                                        ))
                                    },
                                ))
                                .child(label.clone())
                        })
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.http_auth_kind.insert(tab_id, value);
                                cx.notify();
                            });
                        }),
                    );
                }
                menu
            });
            let body = if matches!(kind, HttpAuthKind::Inherit | HttpAuthKind::None) {
                let title = if kind == HttpAuthKind::Inherit {
                    tr("app.http.auth.inherit")
                } else {
                    tr("app.http.auth.none_title")
                };
                let hint = if kind == HttpAuthKind::Inherit {
                    help.clone()
                } else {
                    tr("app.http.auth.none_hint")
                };
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .w(px(64.))
                            .h(px(64.))
                            .rounded(colors.radius_lg * 1.6)
                            .bg(colors.panel_alt)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(app_icon_box(AppIcon::Minus, 24., 16., colors.muted)),
                    )
                    .child(
                        div()
                            .text_size(ui_text_size(14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .max_w(px(360.))
                            .text_size(ui_text_size(12.))
                            .text_color(colors.muted)
                            .child(hint),
                    )
            } else {
                // 左右结构（Postman 同款）：标签在左，控件在右。
                let mut form = div().flex().flex_col().gap_3().w_full().max_w(px(560.));
                for spec in http_auth_field_specs(kind) {
                    let label = tr(spec.label);
                    let control = if spec.multiline {
                        let state = this.http_auth_textarea(
                            tab_id,
                            spec.key,
                            label.clone(),
                            spec.default,
                            window,
                            cx,
                        );
                        div().child(Textarea::new(&state).h(px(110.)))
                    } else {
                        let input = this.http_auth_input(
                            tab_id,
                            spec.key,
                            label.clone(),
                            spec.default,
                            window,
                            cx,
                        );
                        div().child(Input::new(&input).h(px(32.)))
                    };
                    form = form.child(
                        div()
                            .debug_selector({
                                let selector = format!("http-auth-field:{}:{}", spec.key, tab_id.0);
                                move || selector.clone()
                            })
                            .flex()
                            .gap_3()
                            .when(spec.multiline, |this| this.items_start())
                            .when(!spec.multiline, |this| this.items_center())
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(140.))
                                    .text_size(ui_text_size(11.))
                                    .text_color(colors.muted)
                                    .child(label),
                            )
                            .child(div().flex_1().min_w(px(0.)).child(control)),
                    );
                }
                form
            };
            let auth_scroll = this.http_auth_scrolls.entry(tab_id).or_default().clone();
            let right = div()
                .flex_1()
                .min_w(px(0.))
                .relative()
                .child(
                    div()
                        .id(("http-auth-scroll", tab_id.0))
                        .debug_selector(move || format!("http-auth-scroll:{}", tab_id.0))
                        // 请求面板是自动高度：不封顶的话表单会一直长、滚不动。
                        // 原生滚动 + 显式滚动条，理由同终端候选浮层（Scrollable 封装会丢句柄）。
                        .max_h(px(420.))
                        .min_h(px(0.))
                        .p_6()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .track_scroll(&auth_scroll)
                        .overflow_y_scroll()
                        .when(
                            matches!(kind, HttpAuthKind::Inherit | HttpAuthKind::None),
                            |this| this.items_center().justify_center(),
                        )
                        .child(body),
                )
                .child(
                    div().absolute().inset_0().child(
                        Scrollbar::vertical(&auth_scroll)
                            .mode(gpui_component::scroll::ScrollbarMode::Always),
                    ),
                );
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .child(
                    div()
                        .flex_none()
                        .w(px(280.))
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .text_size(ui_text_size(12.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(tr("app.http.auth.type")),
                        )
                        .child(kind_trigger)
                        .child(
                            div()
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(help),
                        ),
                )
                .child(div().flex_none().w(px(1.)).bg(colors.border))
                .child(right)
        }
        HttpRequestSection::Scripts => {
            let pre_section = this.http_script_section(
                tab_id,
                false,
                tr("app.http.scripts_pre"),
                colors,
                window,
                cx,
            );
            let post_section = this.http_script_section(
                tab_id,
                true,
                tr("app.http.scripts_post"),
                colors,
                window,
                cx,
            );
            div()
                .flex_1()
                .min_h(px(0.))
                .p_4()
                .flex()
                .flex_col()
                .gap_4()
                .child(pre_section)
                .child(post_section)
        }
        HttpRequestSection::Settings => {
            let transport = request.transport;
            let timeout_input = this.http_transport_timeout_input(tab_id, window, cx);
            let switch_row = |id: (&'static str, u64), checked: bool| {
                Switch::new(SharedString::from(format!("{}-{}", id.0, id.1)))
                    .small()
                    .checked(checked)
                    .color(colors.success)
            };
            div()
                .flex_1()
                .min_h(px(0.))
                .p_4()
                .flex()
                .flex_col()
                .gap_4()
                .child(http_settings_row(
                    tr("app.http.settings_timeout"),
                    tr("app.http.settings_timeout_help"),
                    Input::new(&timeout_input)
                        .small()
                        .w(px(120.))
                        .into_any_element(),
                    colors,
                ))
                .child(http_settings_row(
                    tr("app.http.settings_follow_redirects"),
                    tr("app.http.settings_follow_redirects_help"),
                    switch_row(
                        ("http-transport-follow-redirects", tab_id.0),
                        transport.follow_redirects,
                    )
                    .on_click(cx.listener(move |this, checked, _, cx| {
                        this.http_set_transport(
                            tab_id,
                            move |transport| transport.follow_redirects = *checked,
                            cx,
                        );
                    }))
                    .into_any_element(),
                    colors,
                ))
                .child(http_settings_row(
                    tr("app.http.settings_verify_tls"),
                    tr("app.http.settings_verify_tls_help"),
                    switch_row(
                        ("http-transport-verify-tls", tab_id.0),
                        transport.verify_tls,
                    )
                    .on_click(cx.listener(move |this, checked, _, cx| {
                        this.http_set_transport(
                            tab_id,
                            move |transport| transport.verify_tls = *checked,
                            cx,
                        );
                    }))
                    .into_any_element(),
                    colors,
                ))
                .child(http_settings_row(
                    tr("app.http.settings_cookie_jar"),
                    tr("app.http.settings_cookie_jar_help"),
                    switch_row(
                        ("http-transport-cookie-jar", tab_id.0),
                        transport.use_cookie_jar,
                    )
                    .on_click(cx.listener(move |this, checked, _, cx| {
                        this.http_set_transport(
                            tab_id,
                            move |transport| transport.use_cookie_jar = *checked,
                            cx,
                        );
                    }))
                    .into_any_element(),
                    colors,
                ))
        }
    };

    // `{{` 变量补全：候选来自当前作用域（环境 + 全局 + 集合 + 脚本 + 本地）。
    let completion_popup = this
        .http_var_completion
        .clone()
        .filter(|completion| completion.tab_id == tab_id)
        .and_then(|completion| {
            let input = match completion.target {
                HttpCompletionTarget::Url => Some(url_input.clone()),
                HttpCompletionTarget::Param(index) => {
                    this.http_param_value_inputs.get(&(tab_id, index)).cloned()
                }
                HttpCompletionTarget::Header(index) => {
                    this.http_header_value_inputs.get(&(tab_id, index)).cloned()
                }
            }?;
            let query = completion.query.to_lowercase();
            let vars = this.http_template_vars(tab_id);
            let mut names: Vec<String> = vars
                .keys()
                .filter(|name| name.to_lowercase().contains(&query))
                .cloned()
                .collect();
            names.sort();
            if names.is_empty() {
                return None;
            }
            let bounds = input.read(cx).input_bounds();
            let mut list = div()
                .id(format!("http-var-completion:{}", tab_id.0))
                .w(px(380.))
                .max_h(px(240.))
                .overflow_y_scroll()
                .p_1()
                .flex()
                .flex_col()
                .gap_0p5()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow_md()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            for (row, name) in names.into_iter().enumerate() {
                let label = name.clone();
                // 和 Apifox 一致：右侧显示解析值。
                let value = vars.get(&name).cloned().unwrap_or_default();
                let option_selector = format!("http-var-option:{}", name);
                list = list.child(
                    div()
                        .id(("http-var-option", row))
                        .debug_selector({
                            let selector = option_selector;
                            move || selector.clone()
                        })
                        .h(px(28.))
                        .px_2()
                        .rounded(colors.radius * 0.5)
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .text_size(ui_text_size(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(200.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(value),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.http_accept_var_completion(name.clone(), window, cx);
                            }),
                        ),
                );
            }
            Some(
                deferred(
                    anchored()
                        .anchor(Anchor::TopLeft)
                        .position(point(bounds.left(), bounds.bottom() + px(4.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(list),
                )
                .with_priority(2),
            )
        });

    // 请求面板高度由分隔条拖拽控制；内容超出时在面板内部滚动。
    let request_panel_height = this
        .http_request_panel_heights
        .get(&tab_id)
        .copied()
        .unwrap_or(360.);
    let request_panel = div()
        .flex_none()
        .flex()
        .flex_col()
        .h(px(request_panel_height))
        .overflow_hidden()
        .bg(colors.panel_bg)
        .border_b_1()
        .border_color(colors.border)
        .child(request_bar)
        .child(section_tabs)
        .child(
            div()
                .id(("http-request-editor-scroll", tab_id.0))
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .child(editor),
        )
        .when_some(completion_popup, |panel, popup| panel.child(popup));

    let response_section = *this
        .http_response_section
        .entry(tab_id)
        .or_insert(HttpResponseSection::Body);
    let test_results = this
        .http_response_test_results
        .get(&tab_id)
        .cloned()
        .unwrap_or_default();
    let response_panel = match (&request.response, &request.error) {
        (_, Some(error)) => div()
            .flex_1()
            .min_h(px(0.))
            .p_4()
            .text_size(ui_text_size(13.))
            .text_color(colors.danger)
            .child(error.message.clone()),
        (Some(response), None) => {
            // 用户手动选过格式才用选择值；否则每份响应各自探测。
            let format_selection = this.http_response_body_formats.get(&tab_id).copied();
            let (body_input, effective_format) =
                this.http_response_body_input(tab_id, response, format_selection, window, cx);
            let cookie_rows = this
                .http_response_cookie_rows
                .get(&tab_id)
                .cloned()
                .unwrap_or_default();
            let search_bar = this.http_response_search_ui(tab_id, window, cx);
            http_response_panel(
                tab_id,
                response,
                &request.url,
                response_section,
                effective_format,
                &body_input,
                search_bar.as_ref(),
                &cookie_rows,
                &tests_input,
                &test_results,
                colors,
                cx,
            )
        }
        (None, None) if sending => div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_size(ui_text_size(13.))
            .text_color(colors.muted)
            .child(tr("app.http.sending")),
        _ => div().flex_1().flex().items_center().justify_center().child(
            div()
                .max_w(px(520.))
                .px_4()
                .py_3()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(tr("app.http.empty")),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.http.empty_hint")),
                ),
        ),
    };

    let resize_handle = div()
        .id(("http-request-panel-resize", tab_id.0))
        .debug_selector(move || format!("http-request-panel-resize:{}", tab_id.0))
        .flex_none()
        .h(px(6.))
        .cursor_ns_resize()
        .bg(colors.border)
        .hover(move |style| style.bg(colors.info))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                let height = this
                    .http_request_panel_heights
                    .get(&tab_id)
                    .copied()
                    .unwrap_or(360.);
                this.http_request_panel_resize_start = Some(HttpRequestPanelResizeStart {
                    tab_id,
                    y: f32::from(event.position.y),
                    height,
                });
                cx.stop_propagation();
            }),
        )
        .on_drag(HttpRequestPanelResizeDrag, |drag, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| drag.clone())
        })
        .on_drag_move(cx.listener(
            move |this, event: &DragMoveEvent<HttpRequestPanelResizeDrag>, window, cx| {
                if let Some(start) = this.http_request_panel_resize_start
                    && start.tab_id == tab_id
                {
                    let delta = f32::from(event.event.position.y) - start.y;
                    // 上限按窗口高度留出响应区，避免把响应面板拖出可视范围。
                    let max = (f32::from(window.viewport_size().height) * 0.75).max(160.);
                    this.http_request_panel_heights
                        .insert(tab_id, (start.height + delta).clamp(160., max));
                    cx.notify();
                }
                cx.stop_propagation();
            },
        ))
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    let saved_id = this.http_tab_saved_id.get(&tab_id).cloned();
    let current_folder = saved_id
        .as_ref()
        .and_then(|id| {
            this.http_saved_requests
                .iter()
                .find(|request| &request.id == id)
        })
        .and_then(|request| request.folder_id.clone())
        .or_else(|| this.http_pending_folders.get(&tab_id).cloned().flatten());
    let folder_chain = http_folder_chain(&this.http_folders, current_folder.as_deref());
    let request_title = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| tr("app.http.untitled_request").to_string());
    let editing_title = this.http_title_edit == Some(tab_id);
    let title_input = this.http_title_input.clone();
    let mut breadcrumb = div()
        .flex_none()
        .h(px(30.))
        .px_3()
        .flex()
        .items_center()
        .gap_1()
        .border_b_1()
        .border_color(colors.border_soft)
        .text_size(ui_text_size(11.5))
        .child(
            div()
                .px_1()
                .rounded(colors.radius)
                .cursor_pointer()
                .text_color(colors.muted)
                .hover(move |style| style.bg(colors.hover))
                .child(tr("app.http.collections"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.http_focus_folder = None;
                        this.http_collections_open = true;
                        this.show_connection_browser = true;
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ),
        );
    for (index, (folder_id, folder_name)) in folder_chain.iter().enumerate() {
        breadcrumb = breadcrumb.child(app_icon(AppIcon::ChevronRight, 10., colors.muted));
        let target = folder_id.clone();
        let reveal = folder_chain
            .iter()
            .take(index + 1)
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        breadcrumb = breadcrumb.child(
            div()
                .px_1()
                .rounded(colors.radius)
                .cursor_pointer()
                .text_color(colors.muted)
                .hover(move |style| style.bg(colors.hover))
                .child(folder_name.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        for id in &reveal {
                            this.http_folder_collapsed.remove(id);
                        }
                        this.http_focus_folder = Some(target.clone());
                        this.http_collections_open = true;
                        this.show_connection_browser = true;
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ),
        );
    }
    breadcrumb = breadcrumb.child(app_icon(AppIcon::ChevronRight, 10., colors.muted));
    if editing_title {
        breadcrumb = breadcrumb.child(
            div()
                .w(px(240.))
                .h(px(22.))
                .px_1()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.info)
                .bg(colors.input_bg)
                .flex()
                .items_center()
                .child(Input::new(&title_input).xsmall().appearance(false)),
        );
    } else {
        breadcrumb = breadcrumb.child(
            div()
                .id(format!("http-request-title:{}", tab_id.0))
                .debug_selector({
                    let selector = format!("http-request-title:{}", tab_id.0);
                    move || selector.clone()
                })
                .flex_1()
                .min_w(px(0.))
                .px_1()
                .rounded(colors.radius)
                .cursor_text()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .hover(move |style| style.bg(colors.hover))
                .tooltip(|window, cx| {
                    Tooltip::new(tr("app.http.rename_item")).build(window, cx)
                })
                .child(request_title)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.begin_http_title_rename(tab_id, window, cx);
                        cx.stop_propagation();
                    }),
                ),
        );
    }

    div()
        .flex_1()
        .min_h(px(0.))
        .bg(colors.panel_bg)
        .flex()
        .flex_col()
        .child(breadcrumb)
        .child(request_panel)
        .child(resize_handle)
        .child(
            div()
                .flex_1()
                .min_h(px(140.))
                .flex()
                .flex_col()
                .child(response_panel),
        )
}

fn http_response_panel(
    tab_id: TabId,
    response: &HttpResponseState,
    request_url: &str,
    section: HttpResponseSection,
    effective_format: HttpResponseBodyFormat,
    body_input: &Entity<EditorState>,
    search_bar: Option<&HttpResponseSearchBar>,
    cookie_rows: &[HttpResponseCookieRow],
    tests_input: &Entity<TextareaState>,
    test_results: &[(String, bool)],
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let status_color = if (200..300).contains(&response.status) {
        colors.success
    } else if (300..400).contains(&response.status) {
        colors.warning
    } else {
        colors.danger
    };
    let body_for_copy = response.body.clone();
    let status_label = format!("{} {}", response.status, response.reason);
    let status_display = if status_label.len() > 28 {
        format!("{}…", &status_label[..27])
    } else {
        status_label.clone()
    };

    let body_tab = div()
        .id(("http-response-section-body", tab_id.0))
        .debug_selector(move || format!("http-response-section:body:{}", tab_id.0))
        .h_full()
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpResponseSection::Body, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpResponseSection::Body, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.response_body"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_response_section
                    .insert(tab_id, HttpResponseSection::Body);
                cx.stop_propagation();
            }),
        );
    let cookies_tab = div()
        .id(("http-response-section-cookies", tab_id.0))
        .debug_selector(move || format!("http-response-section:cookies:{}", tab_id.0))
        .h_full()
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpResponseSection::Cookies, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpResponseSection::Cookies, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(if cookie_rows.is_empty() {
            tr("app.http.cookies").to_string()
        } else {
            format!("{} {}", tr("app.http.cookies"), cookie_rows.len())
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_response_section
                    .insert(tab_id, HttpResponseSection::Cookies);
                cx.stop_propagation();
            }),
        );
    let headers_tab = div()
        .id(("http-response-section-headers", tab_id.0))
        .debug_selector(move || format!("http-response-section:headers:{}", tab_id.0))
        .h_full()
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpResponseSection::Headers, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpResponseSection::Headers, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.response_headers"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_response_section
                    .insert(tab_id, HttpResponseSection::Headers);
                cx.stop_propagation();
            }),
        );
    let tests_tab = div()
        .id(("http-response-section-tests", tab_id.0))
        .debug_selector(move || format!("http-response-section:tests:{}", tab_id.0))
        .h_full()
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(section == HttpResponseSection::Tests, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(section != HttpResponseSection::Tests, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(tr("app.http.tests"))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_response_section
                    .insert(tab_id, HttpResponseSection::Tests);
                cx.stop_propagation();
            }),
        );

    // 状态、耗时、大小放在分区标签行右侧，不再单独占一行。
    let status_summary = div()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .size(px(8.))
                        .rounded_full()
                        .bg(status_color)
                        .border_1()
                        .border_color(status_color.opacity(0.35)),
                )
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(status_color)
                        .child(status_display),
                ),
        )
        .child({
            let tip = response.clone();
            div()
                .id(("http-response-time", tab_id.0))
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(http_elapsed_label(response.elapsed_ms))
                .tooltip(move |window, cx| {
                    let tip = tip.clone();
                    Tooltip::element(move |_, _| http_timing_card(&tip, colors)).build(window, cx)
                })
        })
        .child({
            let tip = response.clone();
            div()
                .id(("http-response-size", tab_id.0))
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(http_size_label(
                    response.response_header_bytes + response.body_bytes,
                ))
                .tooltip(move |window, cx| {
                    let tip = tip.clone();
                    Tooltip::element(move |_, _| http_size_card(&tip, colors)).build(window, cx)
                })
        })
        .child({
            let tip = response.clone();
            let request_url = request_url.to_string();
            div()
                .id(("http-response-network", tab_id.0))
                .debug_selector(move || format!("http-response-network:{}", tab_id.0))
                .flex()
                .items_center()
                .justify_center()
                .size(px(20.))
                .child(app_icon_box(AppIcon::Globe, 16., 13., colors.muted))
                .tooltip(move |window, cx| {
                    let tip = tip.clone();
                    let request_url = request_url.clone();
                    Tooltip::element(move |_, _| http_network_card(&request_url, &tip, colors))
                        .build(window, cx)
                })
        })
        .when(response.truncated, |this| {
            this.child(
                div()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.warning)
                    .child(tr("app.http.truncated")),
            )
        });

    let section_bar = div()
        .h(px(36.))
        .flex_none()
        .px_2()
        .flex()
        .items_center()
        .border_b_1()
        .border_color(colors.border_soft)
        .child(body_tab)
        .child(cookies_tab)
        .child(headers_tab)
        .child(tests_tab)
        .child(div().flex_1())
        .child(status_summary)
        .child(
            Button::new(("http-response-copy", tab_id.0))
                .debug_selector(move || format!("http-response-copy:{}", tab_id.0))
                .label(tr("app.http.copy_response"))
                .xsmall()
                .ghost()
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(body_for_copy.clone()));
                }),
        );

    let content = match section {
        HttpResponseSection::Cookies => {
            let header_row = div()
                .h(px(30.))
                .flex_none()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.muted)
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .px_2()
                        .child(tr("app.http.cookie_name")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .px_2()
                        .child(tr("app.http.cookie_value")),
                )
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .px_2()
                        .child(tr("app.http.cookie_domain")),
                )
                .child(
                    div()
                        .w(px(70.))
                        .flex_none()
                        .px_2()
                        .child(tr("app.http.cookie_path")),
                )
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .px_2()
                        .child(tr("app.http.cookie_expires")),
                )
                .child(
                    div()
                        .w(px(70.))
                        .flex_none()
                        .px_2()
                        .child(tr("app.http.cookie_http_only")),
                )
                .child(
                    div()
                        .w(px(60.))
                        .flex_none()
                        .px_2()
                        .child(tr("app.http.cookie_secure")),
                );
            let mut table = div()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .p_3()
                .flex()
                .flex_col()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .child(header_row);
            if cookie_rows.is_empty() {
                table = table.child(
                    div()
                        .p_3()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(tr("app.http.cookies_empty")),
                );
            } else {
                for row in cookie_rows {
                    let expires = if row.expires.is_empty() {
                        tr("app.http.cookie_session").to_string()
                    } else {
                        row.expires.clone()
                    };
                    table = table.child(
                        div()
                            .min_h(px(30.))
                            .flex()
                            .items_center()
                            .border_b_1()
                            .border_color(colors.border_soft)
                            .text_size(ui_text_size(12.))
                            .child(
                                div()
                                    .w(px(150.))
                                    .flex_none()
                                    .px_2()
                                    .py_1()
                                    .text_color(colors.info)
                                    .child(row.name.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .px_2()
                                    .py_1()
                                    .text_color(colors.muted)
                                    .child(row.value.clone()),
                            )
                            .child(
                                div()
                                    .w(px(150.))
                                    .flex_none()
                                    .px_2()
                                    .py_1()
                                    .text_color(colors.muted)
                                    .child(row.domain.clone()),
                            )
                            .child(
                                div()
                                    .w(px(70.))
                                    .flex_none()
                                    .px_2()
                                    .py_1()
                                    .text_color(colors.muted)
                                    .child(row.path.clone()),
                            )
                            .child(
                                div()
                                    .w(px(150.))
                                    .flex_none()
                                    .px_2()
                                    .py_1()
                                    .text_color(colors.muted)
                                    .child(expires),
                            )
                            .child(
                                div()
                                    .w(px(70.))
                                    .flex_none()
                                    .px_2()
                                    .py_1()
                                    .text_color(colors.muted)
                                    .child(row.http_only.to_string()),
                            )
                            .child(
                                div()
                                    .w(px(60.))
                                    .flex_none()
                                    .px_2()
                                    .py_1()
                                    .text_color(colors.muted)
                                    .child(row.secure.to_string()),
                            ),
                    );
                }
            }
            table.into_any_element()
        }
        HttpResponseSection::Headers => div()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scrollbar()
            .p_3()
            .flex()
            .flex_col()
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border_soft)
            .child(
                div()
                    .h(px(30.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(colors.border_soft)
                    .bg(colors.panel_alt)
                    .text_size(ui_text_size(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(colors.muted)
                    .child(
                        div()
                            .w(px(180.))
                            .flex_none()
                            .px_2()
                            .child(tr("app.http.header_key")),
                    )
                    .child(div().px_2().child(tr("app.http.header_value"))),
            )
            .children(response.headers.iter().map(|(name, value)| {
                div()
                    .min_h(px(30.))
                    .flex()
                    .items_start()
                    .border_b_1()
                    .border_color(colors.border_soft)
                    .text_size(ui_text_size(12.))
                    .child(
                        div()
                            .w(px(180.))
                            .flex_none()
                            .px_2()
                            .py_1()
                            .text_color(colors.info)
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .px_2()
                            .py_1()
                            .text_color(colors.muted)
                            .child(value.clone()),
                    )
            }))
            .into_any_element(),
        HttpResponseSection::Body => {
            let owner = cx.entity();
            let format_trigger = Button::new(("http-response-format", tab_id.0))
                .debug_selector(move || format!("http-response-format:{}", tab_id.0))
                .label(effective_format.label())
                .dropdown_caret(true)
                .xsmall()
                .ghost()
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                    let mut menu = menu.min_w(px(180.));
                    for value in HttpResponseBodyFormat::all() {
                        let owner = owner.clone();
                        let selected = value == effective_format;
                        let label = value.label();
                        let item_selector =
                            format!("http-response-format-item:{}:{}", value.label(), tab_id.0);
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                div()
                                    .debug_selector({
                                        let selector = item_selector.clone();
                                        move || selector.clone()
                                    })
                                    .w_full()
                                    .px_2()
                                    .py_1p5()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(ui_text_size(12.))
                                    .child(div().w(px(14.)).flex().items_center().when(
                                        selected,
                                        |this| {
                                            this.child(app_icon_box(
                                                AppIcon::Check,
                                                12.,
                                                10.,
                                                colors.text,
                                            ))
                                        },
                                    ))
                                    .child(label)
                            })
                            .on_click(move |_, _, cx| {
                                owner.update(cx, |this, cx| {
                                    this.http_response_body_formats.insert(tab_id, value);
                                    cx.notify();
                                });
                            }),
                        );
                    }
                    menu
                });
            let search_controls = search_bar.map(|bar| {
                h_flex()
                    .debug_selector(move || format!("http-response-search:{}", tab_id.0))
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .w(px(180.))
                            .child(Input::new(&bar.input).small().focus_bordered(false)),
                    )
                    .child(
                        Button::new(("http-response-search-case", tab_id.0))
                            .debug_selector(move || {
                                format!("http-response-search-case:{}", tab_id.0)
                            })
                            .xsmall()
                            .ghost()
                            .icon(IconName::CaseSensitive)
                            .selected(bar.case_sensitive)
                            .toggled(bar.case_sensitive)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.http_response_search_toggle_case(tab_id, cx);
                            })),
                    )
                    .child(
                        Button::new(("http-response-search-prev", tab_id.0))
                            .debug_selector(move || {
                                format!("http-response-search-prev:{}", tab_id.0)
                            })
                            .xsmall()
                            .ghost()
                            .icon(IconName::ChevronLeft)
                            .disabled(!bar.has_matches)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(editor) =
                                    this.http_response_body_inputs.get(&tab_id).cloned()
                                {
                                    editor.update(cx, |editor, cx| {
                                        editor.previous_search_match(cx);
                                    });
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("http-response-search-next", tab_id.0))
                            .debug_selector(move || {
                                format!("http-response-search-next:{}", tab_id.0)
                            })
                            .xsmall()
                            .ghost()
                            .icon(IconName::ChevronRight)
                            .disabled(!bar.has_matches)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(editor) =
                                    this.http_response_body_inputs.get(&tab_id).cloned()
                                {
                                    editor.update(cx, |editor, cx| {
                                        editor.next_search_match(cx);
                                    });
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(42.))
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .text_center()
                            .child(bar.label.clone()),
                    )
                    .child(
                        Button::new(("http-response-search-close", tab_id.0))
                            .debug_selector(move || {
                                format!("http-response-search-close:{}", tab_id.0)
                            })
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.http_response_search_close(tab_id, window, cx);
                            })),
                    )
            });
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .bg(colors.input_bg)
                .child(
                    div()
                        .h(px(34.))
                        .flex_none()
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .border_b_1()
                        .border_color(colors.border_soft)
                        .on_key_down(cx.listener(
                            move |this, event: &gpui::KeyDownEvent, window, cx| {
                                if event.keystroke.key == "escape"
                                    && this.http_response_search_open.contains(&tab_id)
                                {
                                    this.http_response_search_close(tab_id, window, cx);
                                    cx.stop_propagation();
                                }
                            },
                        ))
                        .child(format_trigger)
                        .child(div().flex_1())
                        .when_some(search_controls, |this, controls| this.child(controls))
                        .child(
                            Button::new(("http-response-search-toggle", tab_id.0))
                                .debug_selector(move || {
                                    format!("http-response-search-toggle:{}", tab_id.0)
                                })
                                .xsmall()
                                .ghost()
                                .icon(IconName::Search)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.http_response_search_show(tab_id, window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_hidden()
                        .on_action(cx.listener(
                            move |this, _: &gpui_component::input::Search, window, cx| {
                                this.http_response_search_show(tab_id, window, cx);
                                cx.stop_propagation();
                            },
                        ))
                        .child(
                            Editor::new(body_input)
                                .readonly(true)
                                .appearance(false)
                                .bordered(false)
                                .h_full(),
                        ),
                )
                .into_any_element()
        }
        HttpResponseSection::Tests => {
            let editor_input = tests_input.clone();
            let mut rows = div().flex().flex_col().gap_1();
            for (label, passed) in test_results {
                let icon = if *passed { "✓" } else { "✕" };
                let color = if *passed {
                    colors.success
                } else {
                    colors.danger
                };
                rows = rows.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(ui_text_size(12.))
                        .child(div().w(px(16.)).text_color(color).child(icon))
                        .child(div().text_color(color).child(label.clone())),
                );
            }
            if test_results.is_empty() {
                rows = rows.child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.http.tests_empty")),
                );
            }
            div()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .h(px(140.))
                        .flex_none()
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.input_bg)
                        .p_2()
                        .font_family(crate::PLATFORM_MONOSPACE_FONT)
                        .child(Textarea::new(&editor_input).h_full()),
                )
                .child(
                    div().flex().child(
                        Button::new(("http-tests-run", tab_id.0))
                            .debug_selector(move || format!("http-tests-run:{}", tab_id.0))
                            .label(tr("app.http.tests_run"))
                            .small()
                            .primary()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.run_http_tests(tab_id, cx);
                            })),
                    ),
                )
                .child(
                    div()
                        .border_t_1()
                        .border_color(colors.border_soft)
                        .pt_2()
                        .child(rows),
                )
                .into_any_element()
        }
    };

    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .bg(colors.panel_bg)
        .child(section_bar)
        .child(content)
}

fn parse_http_param_bulk(
    text: &str,
    mode: HttpParamBulkMode,
) -> Vec<(bool, String, String, String)> {
    // 查询串模式：整段按 URL query 解析，支持 & 与换行分隔，并做百分号解码。
    if mode == HttpParamBulkMode::Equals {
        let query = text.replace('\n', "&");
        return url::form_urlencoded::parse(query.as_bytes())
            .filter(|(name, _)| !name.trim().is_empty())
            .map(|(name, value)| {
                (
                    true,
                    name.trim().to_string(),
                    value.to_string(),
                    String::new(),
                )
            })
            .collect();
    }
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            match mode {
                HttpParamBulkMode::Comma => {
                    let fields: Vec<&str> = line.split(',').collect();
                    if fields.len() < 2 {
                        return None;
                    }
                    let name = fields[1].trim();
                    if name.is_empty() {
                        return None;
                    }
                    let enabled = matches!(fields[0].trim(), "true" | "1" | "yes");
                    let value = fields.get(2).unwrap_or(&"").trim().to_string();
                    let description = fields.get(3).unwrap_or(&"").trim().to_string();
                    Some((enabled, name.to_string(), value, description))
                }
                HttpParamBulkMode::Colon => {
                    let (name, value) = line.split_once(':')?;
                    let name = name.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some((
                        true,
                        name.to_string(),
                        value.trim().to_string(),
                        String::new(),
                    ))
                }
                // 上面已提前返回。
                HttpParamBulkMode::Equals => None,
            }
        })
        .collect()
}

impl NavicatMain {
    /// 从「原始」文本解析请求头行；`# Key: Value` 表示表格里未启用的行。
    fn http_parse_header_rows(text: &str) -> Vec<(String, String, bool)> {
        text.lines()
            .filter_map(|line| {
                let enabled = !line.trim_start().starts_with('#');
                let line = if enabled {
                    line
                } else {
                    line.trim_start().trim_start_matches('#')
                };
                let (key, value) = line.split_once(':')?;
                Some((
                    key.trim().to_string(),
                    value.trim_start().to_string(),
                    enabled,
                ))
            })
            .filter(|(key, _, _)| !key.is_empty())
            .collect()
    }

    /// 按请求头文本初始化表格行；输入变化反向写回文本域，发送链路无需改动。
    fn http_header_rows(
        &mut self,
        tab_id: TabId,
        headers: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let header_text = headers.read(cx).value().to_string();
        let parsed = Self::http_parse_header_rows(&header_text);
        let count = *self
            .http_header_row_counts
            .entry(tab_id)
            .or_insert(parsed.len());

        for index in 0..count {
            let default = parsed.get(index).cloned().unwrap_or_default();
            // 手动新增、尚未写进原始文本的行默认启用；只有从原始文本解析出的行沿用其勾选状态。
            self.http_header_enabled
                .entry((tab_id, index))
                .or_insert(parsed.get(index).is_none_or(|row| row.2));
            let key = self
                .http_header_key_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(tr("app.http.header_key_placeholder"))
                            .default_value(default.0.clone())
                    })
                });
            let value = self
                .http_header_value_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(tr("app.http.header_value_placeholder"))
                            .default_value(default.1.clone())
                    })
                });
            let (key, value) = (key.clone(), value.clone());
            // 未聚焦时惰性装 chip，覆盖载入历史 / 程序化改值等没有 Blur 事件的路径。
            if !value.read(cx).focus_handle(cx).is_focused(window) {
                http_tokenize_input(&value, window, cx);
            }
            for (is_key, input) in [(true, key.clone()), (false, value.clone())] {
                if self
                    .http_header_row_subscriptions
                    .contains_key(&(tab_id, index, is_key))
                {
                    continue;
                }
                let headers = headers.clone();
                let sub = cx.subscribe_in(
                    &input,
                    window,
                    move |this, input, event: &InputEvent, window, cx| match event {
                        // 聚焦还原纯文本继续编辑；失焦把 `{{var}}` 装成 chip。
                        InputEvent::Focus => {
                            if !is_key {
                                this.http_var_completion = None;
                                http_plain_input(input, window, cx);
                            }
                            cx.notify();
                        }
                        InputEvent::Blur => {
                            if !is_key {
                                this.http_var_completion = None;
                                http_tokenize_input(input, window, cx);
                            }
                            cx.notify();
                        }
                        InputEvent::Change => {
                            if !is_key {
                                this.http_update_var_completion(
                                    tab_id,
                                    HttpCompletionTarget::Header(index),
                                    input,
                                    cx,
                                );
                            }
                            this.http_sync_header_rows(tab_id, &headers, window, cx);
                            cx.notify();
                        }
                        _ => {}
                    },
                );
                self.http_header_row_subscriptions
                    .insert((tab_id, index, is_key), sub);
            }
        }
        count
    }

    /// 从「原始」文本回填表格，保证两个编辑入口一致。
    fn http_reload_header_rows(
        &mut self,
        tab_id: TabId,
        headers: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = headers.read(cx).value().to_string();
        let parsed = Self::http_parse_header_rows(&text);
        let current = self
            .http_header_row_counts
            .get(&tab_id)
            .copied()
            .unwrap_or(0);
        let count = parsed.len().max(current);
        for (index, (key, value, enabled)) in parsed.iter().enumerate() {
            self.http_header_enabled.insert((tab_id, index), *enabled);
            if let Some(input) = self.http_header_key_inputs.get(&(tab_id, index)) {
                input.update(cx, |input, cx| input.set_value(key.clone(), window, cx));
            }
            if let Some(input) = self.http_header_value_inputs.get(&(tab_id, index)) {
                input.update(cx, |input, cx| input.set_value(value.clone(), window, cx));
            }
        }
        for index in parsed.len()..current {
            if let Some(input) = self.http_header_key_inputs.get(&(tab_id, index)) {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            if let Some(input) = self.http_header_value_inputs.get(&(tab_id, index)) {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
        self.http_header_row_counts.insert(tab_id, count);
    }

    fn http_sync_header_rows(
        &mut self,
        tab_id: TabId,
        headers: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self
            .http_header_row_counts
            .get(&tab_id)
            .copied()
            .unwrap_or(0);
        let mut lines = Vec::new();
        for index in 0..count {
            let Some(key) = self.http_header_key_inputs.get(&(tab_id, index)) else {
                continue;
            };
            let key = key.read(cx).value().trim().to_string();
            if key.is_empty() {
                continue;
            }
            let value = self
                .http_header_value_inputs
                .get(&(tab_id, index))
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default();
            let enabled = self
                .http_header_enabled
                .get(&(tab_id, index))
                .copied()
                .unwrap_or(true);
            lines.push(if enabled {
                format!("{key}: {value}")
            } else {
                format!("# {key}: {value}")
            });
        }
        headers.update(cx, |headers, cx| {
            headers.set_value(lines.join("\n"), window, cx)
        });
    }

    /// 切换「隐藏自动生成的请求头」；纯展示开关，不影响发送内容，每次启动默认折叠。
    fn http_set_hide_auto_headers(&mut self, hide: bool, cx: &mut Context<Self>) {
        self.http_hide_auto_headers = hide;
        cx.notify();
    }

    fn http_set_header_row_enabled(
        &mut self,
        tab_id: TabId,
        index: usize,
        enabled: bool,
        headers: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_header_enabled.insert((tab_id, index), enabled);
        self.http_sync_header_rows(tab_id, headers, window, cx);
        cx.notify();
    }

    /// 按当前 raw 语言刷新请求体诊断；目前只有 JSON 有校验。
    fn http_validate_body_json(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() else {
            return;
        };
        let is_json = self
            .http_body_languages
            .get(&tab_id)
            .copied()
            .unwrap_or_default()
            == HttpRawLanguage::Json;
        editor.update(cx, |editor, cx| {
            http_apply_body_diagnostics(editor, is_json, cx);
        });
    }

    fn http_format_body(
        &mut self,
        tab_id: TabId,
        body: &Entity<EditorState>,
        pretty: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = body.read(cx).value().to_string();
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&value) else {
            return;
        };
        let formatted = if pretty {
            serde_json::to_string_pretty(&json)
        } else {
            serde_json::to_string(&json)
        };
        if let Ok(formatted) = formatted {
            body.update(cx, |body, cx| body.set_value(formatted, window, cx));
            self.http_validate_body_json(tab_id, cx);
        }
    }

    /// 惰性创建表单行输入框，返回行数。
    fn http_body_rows(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let count = *self.http_body_row_counts.entry(tab_id).or_insert(0);
        for index in 0..count {
            self.http_body_enabled
                .entry((tab_id, index))
                .or_insert(true);
            self.http_body_name_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| InputState::new(window, cx).placeholder(tr("app.http.param_key")))
                });
            self.http_body_value_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| InputState::new(window, cx).placeholder(tr("app.http.param_value")))
                });
        }
        count
    }

    /// 惰性创建右上角查找/替换浮层的输入框，并接上实时搜索。
    fn http_body_search_inputs(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Entity<InputState>) {
        let query = self
            .http_body_search_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .submit_on_enter(true)
                        .placeholder(tr("app.http.body_search_placeholder"))
                })
            })
            .clone();
        let replace = self
            .http_body_search_replace_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .submit_on_enter(true)
                        .placeholder(tr("app.http.body_replace_placeholder"))
                })
            })
            .clone();
        if !self.http_body_search_subscriptions.contains_key(&tab_id) {
            let query_subscription = cx.subscribe_in(
                &query,
                window,
                move |this: &mut NavicatMain, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.http_body_search_apply(tab_id, cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        if let Some(editor) = this.http_body_inputs.get(&tab_id).cloned() {
                            editor.update(cx, |editor, cx| {
                                if *shift {
                                    editor.previous_search_match(cx);
                                } else {
                                    editor.next_search_match(cx);
                                }
                            });
                        }
                        input.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    }
                    _ => {}
                },
            );
            let replace_subscription = cx.subscribe_in(
                &replace,
                window,
                move |this: &mut NavicatMain, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.http_body_search_replace(tab_id, false, window, cx);
                        input.update(cx, |input, cx| input.focus(window, cx));
                    }
                },
            );
            self.http_body_search_subscriptions
                .insert(tab_id, (query_subscription, replace_subscription));
        }
        (query, replace)
    }

    /// 把查找框内容同步到编辑器高亮；替换框内容暂不参与匹配。
    fn http_body_search_apply(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() else {
            return;
        };
        let Some(query) = self.http_body_search_inputs.get(&tab_id).cloned() else {
            return;
        };
        let value = query.read(cx).value().to_string();
        let case_insensitive = editor.read(cx).search_session().case_insensitive;
        editor.update(cx, |editor, cx| {
            editor.set_search_query(value, case_insensitive, cx);
        });
    }

    /// 显示查找浮层；`replace` 为 true 时同时展开替换行。
    fn http_body_search_show(
        &mut self,
        tab_id: TabId,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() else {
            return;
        };
        let (query, _) = self.http_body_search_inputs(tab_id, window, cx);
        self.http_body_search_open.insert(tab_id, true);
        self.http_body_search_replace_mode.insert(tab_id, replace);
        // 与 VS Code 一致：用当前选中的单行文本预填查找框。
        let selected = editor.read(cx).selected_value().to_string();
        if !selected.is_empty() && !selected.contains('\n') {
            query.update(cx, |query, cx| {
                query.set_value(selected.clone(), window, cx);
                query.select_all(window, cx);
            });
        }
        query.update(cx, |query, cx| query.focus(window, cx));
        self.http_body_search_apply(tab_id, cx);
        cx.notify();
    }

    /// 关闭浮层、清掉高亮并把焦点还给正文。
    fn http_body_search_close(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_body_search_open.insert(tab_id, false);
        self.http_body_search_replace_mode.insert(tab_id, false);
        if let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() {
            editor.update(cx, |editor, cx| {
                editor.close_search(cx);
                editor.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn http_body_search_toggle_case(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() else {
            return;
        };
        let case_insensitive = !editor.read(cx).search_session().case_insensitive;
        let value = self
            .http_body_search_inputs
            .get(&tab_id)
            .map(|query| query.read(cx).value().to_string())
            .unwrap_or_default();
        editor.update(cx, |editor, cx| {
            editor.set_search_query(value, case_insensitive, cx);
        });
        cx.notify();
    }

    fn http_body_search_replace(
        &mut self,
        tab_id: TabId,
        all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() else {
            return;
        };
        let replacement = self
            .http_body_search_replace_inputs
            .get(&tab_id)
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        editor.update(cx, |editor, cx| {
            if all {
                editor.replace_all_search_matches(&replacement, window, cx);
            } else {
                editor.replace_current_search_match(&replacement, window, cx);
            }
        });
        // 替换走 silent 路径，不触发 Change，手动刷新诊断。
        self.http_validate_body_json(tab_id, cx);
        cx.notify();
    }

    /// 启用且名字非空的表单行；发送时据此生成正文。
    fn http_body_field_values(&self, tab_id: TabId, cx: &App) -> Vec<(String, String)> {
        let count = self.http_body_row_counts.get(&tab_id).copied().unwrap_or(0);
        (0..count)
            .filter_map(|index| {
                if !self
                    .http_body_enabled
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(true)
                {
                    return None;
                }
                let name = self
                    .http_body_name_inputs
                    .get(&(tab_id, index))?
                    .read(cx)
                    .value()
                    .to_string();
                if name.trim().is_empty() {
                    return None;
                }
                let value = self
                    .http_body_value_inputs
                    .get(&(tab_id, index))
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default();
                Some((name, value))
            })
            .collect()
    }

    /// 保存时保留禁用行，只丢弃空名字行。
    fn http_body_all_fields(&self, tab_id: TabId, cx: &App) -> Vec<fluxdb_core::HttpBodyField> {
        let count = self.http_body_row_counts.get(&tab_id).copied().unwrap_or(0);
        (0..count)
            .filter_map(|index| {
                let name = self
                    .http_body_name_inputs
                    .get(&(tab_id, index))?
                    .read(cx)
                    .value()
                    .to_string();
                if name.trim().is_empty() {
                    return None;
                }
                let value = self
                    .http_body_value_inputs
                    .get(&(tab_id, index))
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_default();
                let enabled = self
                    .http_body_enabled
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(true);
                Some(fluxdb_core::HttpBodyField {
                    name,
                    value,
                    enabled,
                })
            })
            .collect()
    }

    fn http_add_body_row(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        *self.http_body_row_counts.entry(tab_id).or_insert(0) += 1;
        cx.notify();
    }

    fn http_remove_body_row(&mut self, tab_id: TabId, index: usize, cx: &mut Context<Self>) {
        let Some(count) = self.http_body_row_counts.get(&tab_id).copied() else {
            return;
        };
        if count == 0 || index >= count {
            return;
        }
        for position in index..count - 1 {
            let next = position + 1;
            if let Some(input) = self.http_body_name_inputs.remove(&(tab_id, next)) {
                self.http_body_name_inputs.insert((tab_id, position), input);
            }
            if let Some(input) = self.http_body_value_inputs.remove(&(tab_id, next)) {
                self.http_body_value_inputs
                    .insert((tab_id, position), input);
            }
            let enabled = self
                .http_body_enabled
                .remove(&(tab_id, next))
                .unwrap_or(true);
            self.http_body_enabled.insert((tab_id, position), enabled);
        }
        let last = count - 1;
        self.http_body_name_inputs.remove(&(tab_id, last));
        self.http_body_value_inputs.remove(&(tab_id, last));
        self.http_body_enabled.remove(&(tab_id, last));
        self.http_body_row_counts.insert(tab_id, last);
        cx.notify();
    }

    /// 打开已保存请求时整体替换表单行。
    fn http_replace_body_rows(
        &mut self,
        tab_id: TabId,
        fields: &[fluxdb_core::HttpBodyField],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_body_row_counts.insert(tab_id, fields.len());
        for (index, field) in fields.iter().enumerate() {
            self.http_body_enabled
                .insert((tab_id, index), field.enabled);
            let name = self
                .http_body_name_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
                .clone();
            let value = self
                .http_body_value_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
                .clone();
            name.update(cx, |input, cx| {
                input.set_value(field.name.clone(), window, cx)
            });
            value.update(cx, |input, cx| {
                input.set_value(field.value.clone(), window, cx)
            });
        }
    }

    fn http_add_header_row(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.http_header_row_counts.entry(tab_id).or_insert(0);
        *count += 1;
        let _ = window;
        cx.notify();
    }

    fn http_remove_header_row(
        &mut self,
        tab_id: TabId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(count) = self.http_header_row_counts.get_mut(&tab_id) else {
            return;
        };
        if *count == 0 {
            return;
        }
        for i in index + 1..*count {
            if let (Some(key), Some(value)) = (
                self.http_header_key_inputs.get(&(tab_id, i)).cloned(),
                self.http_header_value_inputs.get(&(tab_id, i)).cloned(),
            ) {
                let next_key = key.read(cx).value().to_string();
                let next_value = value.read(cx).value().to_string();
                let next_enabled = self
                    .http_header_enabled
                    .get(&(tab_id, i))
                    .copied()
                    .unwrap_or(true);
                if let (Some(prev_key), Some(prev_value)) = (
                    self.http_header_key_inputs.get(&(tab_id, i - 1)).cloned(),
                    self.http_header_value_inputs.get(&(tab_id, i - 1)).cloned(),
                ) {
                    prev_key.update(cx, |input, cx| input.set_value(next_key, window, cx));
                    prev_value.update(cx, |input, cx| input.set_value(next_value, window, cx));
                    self.http_header_enabled
                        .insert((tab_id, i - 1), next_enabled);
                }
            }
        }
        *count -= 1;
        self.http_header_key_inputs.remove(&(tab_id, *count));
        self.http_header_value_inputs.remove(&(tab_id, *count));
        self.http_header_enabled.remove(&(tab_id, *count));
        self.http_header_row_subscriptions
            .remove(&(tab_id, *count, true));
        self.http_header_row_subscriptions
            .remove(&(tab_id, *count, false));
        if let Some(headers) = self.http_headers_inputs.get(&tab_id).cloned() {
            self.http_sync_header_rows(tab_id, &headers, window, cx);
        }
        cx.notify();
    }

    fn http_script_selections(
        &self,
        tab_id: TabId,
        is_post: bool,
    ) -> &[fluxdb_core::HttpScriptSelection] {
        let map = if is_post {
            &self.http_post_script_selections
        } else {
            &self.http_pre_script_selections
        };
        map.get(&tab_id).map(Vec::as_slice).unwrap_or(&[])
    }

    fn http_script_selections_mut(
        &mut self,
        tab_id: TabId,
        is_post: bool,
    ) -> &mut Vec<fluxdb_core::HttpScriptSelection> {
        let map = if is_post {
            &mut self.http_post_script_selections
        } else {
            &mut self.http_pre_script_selections
        };
        map.entry(tab_id).or_default()
    }

    fn http_script_add(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        script_id: String,
        cx: &mut Context<Self>,
    ) {
        let selections = self.http_script_selections_mut(tab_id, is_post);
        if selections
            .iter()
            .any(|selection| selection.script_id == script_id)
        {
            return;
        }
        selections.push(fluxdb_core::HttpScriptSelection {
            script_id,
            enabled: true,
        });
        cx.notify();
    }

    fn http_script_set_enabled(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        index: usize,
        enabled: bool,
    ) {
        if let Some(selection) = self
            .http_script_selections_mut(tab_id, is_post)
            .get_mut(index)
        {
            selection.enabled = enabled;
        }
    }

    fn http_script_remove(&mut self, tab_id: TabId, is_post: bool, index: usize) {
        let selections = self.http_script_selections_mut(tab_id, is_post);
        if index < selections.len() {
            selections.remove(index);
        }
    }

    /// 折叠/展开整个前置或后置区块。
    fn http_script_toggle_section(&mut self, tab_id: TabId, is_post: bool, cx: &mut Context<Self>) {
        let key = (tab_id, is_post);
        if !self.http_script_section_collapsed.remove(&key) {
            self.http_script_section_collapsed.insert(key);
        }
        cx.notify();
    }

    /// 折叠/展开一条脚本行。
    fn http_script_toggle_expanded(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        script_id: String,
        cx: &mut Context<Self>,
    ) {
        let key = (tab_id, is_post, script_id);
        if !self.http_script_row_expanded.remove(&key) {
            self.http_script_row_expanded.insert(key);
        }
        cx.notify();
    }

    /// 把某条已选脚本换成另一条；目标已在本阶段选中时不重复添加。
    fn http_script_replace(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        index: usize,
        script_id: String,
        cx: &mut Context<Self>,
    ) {
        let selections = self.http_script_selections_mut(tab_id, is_post);
        if selections
            .iter()
            .enumerate()
            .any(|(other, selection)| other != index && selection.script_id == script_id)
        {
            return;
        }
        if let Some(selection) = selections.get_mut(index) {
            selection.script_id = script_id;
            cx.notify();
        }
    }

    /// 请求内联脚本编辑器 + 选中脚本库条目的行列表；脚本库正文在弹框里编辑。
    fn http_script_section(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        title: gpui::SharedString,
        colors: UiColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let phase = if is_post { "post" } else { "pre" };
        let inline_editor = self.http_script_editor(tab_id, is_post, window, cx);
        let collapsed = self
            .http_script_section_collapsed
            .contains(&(tab_id, is_post));
        let selections = self.http_script_selections(tab_id, is_post).to_vec();
        let all_scripts: Vec<(String, String)> = self
            .http_scripts
            .iter()
            .map(|script| (script.id.clone(), script.name.clone()))
            .collect();
        let mut cards = div().flex().flex_col().gap_2();
        for (index, selection) in selections.iter().enumerate() {
            let script_id = selection.script_id.clone();
            let missing = all_scripts.iter().all(|(id, _)| *id != selection.script_id);
            let name = all_scripts
                .iter()
                .find(|(id, _)| *id == selection.script_id)
                .map(|(_, name)| name.clone())
                .unwrap_or_else(|| tr("app.http.script_library_missing").to_string());
            let enabled = selection.enabled;
            let expanded =
                self.http_script_row_expanded
                    .contains(&(tab_id, is_post, script_id.clone()));
            let enabled_selector =
                format!("http-script-row-enabled:{phase}:{}:{script_id}", tab_id.0);
            let toggle_selector =
                format!("http-script-row-toggle:{phase}:{}:{script_id}", tab_id.0);
            let more_selector = format!("http-script-row-more:{phase}:{}:{script_id}", tab_id.0);
            let row_selector = format!("http-script-row:{phase}:{}:{script_id}", tab_id.0);

            // 头部：拖柄 | 状态圆点 | 脚本库 | 名称 …… 开关  更多  折叠
            let header = div()
                .id(SharedString::from(format!(
                    "http-script-row-{phase}-{}-{script_id}",
                    tab_id.0
                )))
                .debug_selector(move || row_selector)
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .child(app_icon_box(AppIcon::GripVertical, 16., 12., colors.muted))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "http-script-row-check-{phase}-{}-{script_id}",
                            tab_id.0
                        )))
                        .flex_none()
                        .rounded_full()
                        .cursor_pointer()
                        .debug_selector(move || enabled_selector)
                        .child(app_icon_box(
                            if enabled {
                                AppIcon::CircleCheck
                            } else {
                                AppIcon::Circle
                            },
                            16.,
                            12.,
                            if enabled {
                                colors.success
                            } else {
                                colors.muted
                            },
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.http_script_set_enabled(tab_id, is_post, index, !enabled);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.http.script_library_button")),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.border_soft)
                        .child("|"),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(ui_text_size(12.))
                        .when(missing, |this| this.text_color(colors.danger))
                        .when(!enabled, |this| this.text_color(colors.muted))
                        .child(name.clone()),
                )
                .child(
                    div().flex_none().child(
                        Switch::new(SharedString::from(format!(
                            "http-script-row-switch-{phase}-{}-{script_id}",
                            tab_id.0
                        )))
                        .small()
                        .checked(enabled)
                        .color(colors.success)
                        .on_click(cx.listener(
                            move |this, checked, _, cx| {
                                this.http_script_set_enabled(tab_id, is_post, index, *checked);
                                cx.notify();
                            },
                        )),
                    ),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "http-script-row-more-{phase}-{}-{script_id}",
                        tab_id.0
                    )))
                    .debug_selector(move || more_selector)
                    .label("···")
                    .small()
                    .ghost()
                    .dropdown_menu_with_anchor(Anchor::BottomRight, {
                        let owner = cx.entity();
                        move |menu, _, _| {
                            let owner = owner.clone();
                            menu.item(PopupMenuItem::new(tr("app.http.script_remove")).on_click(
                                move |_, _, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.http_script_remove(tab_id, is_post, index);
                                        cx.notify();
                                    });
                                },
                            ))
                        }
                    }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "http-script-row-toggle-{phase}-{}-{script_id}",
                            tab_id.0
                        )))
                        .debug_selector(move || toggle_selector)
                        .rounded(colors.radius)
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .child(app_icon_box(
                            if expanded {
                                AppIcon::ChevronUp
                            } else {
                                AppIcon::ChevronDown
                            },
                            16.,
                            12.,
                            colors.muted,
                        ))
                        .on_click(cx.listener({
                            let script_id = script_id.clone();
                            move |this, _, _, cx| {
                                this.http_script_toggle_expanded(
                                    tab_id,
                                    is_post,
                                    script_id.clone(),
                                    cx,
                                );
                            }
                        })),
                );

            // 展开区：当前脚本下拉（可换一条）+ 管理脚本库。
            let expanded_panel = expanded.then(|| {
                let swap_selector = format!("http-script-swap:{phase}:{}:{script_id}", tab_id.0);
                let swap_entries = all_scripts.clone();
                let owner = cx.entity();
                let swap_button = Button::new(SharedString::from(format!(
                    "http-script-swap-{phase}-{}-{script_id}",
                    tab_id.0
                )))
                .debug_selector(move || swap_selector)
                .label(name.clone())
                .small()
                .outline()
                .w(px(220.))
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                    let mut menu = menu.min_w(px(240.));
                    for (id, script_name) in &swap_entries {
                        let owner = owner.clone();
                        let id = id.clone();
                        let script_name = script_name.clone();
                        let item_selector =
                            format!("http-script-swap-item:{phase}:{}:{id}", tab_id.0);
                        menu = menu.item(
                            PopupMenuItem::element(move |_, _| {
                                div()
                                    .debug_selector({
                                        let selector = item_selector.clone();
                                        move || selector.clone()
                                    })
                                    .px_2()
                                    .py_1()
                                    .text_size(ui_text_size(12.))
                                    .child(script_name.clone())
                            })
                            .on_click(move |_, _, cx| {
                                let id = id.clone();
                                let _ = owner.update(cx, |this, cx| {
                                    this.http_script_replace(tab_id, is_post, index, id, cx);
                                });
                            }),
                        );
                    }
                    menu
                });
                div()
                    .px_3()
                    .pb_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(swap_button)
                    .child(
                        Button::new(SharedString::from(format!(
                            "http-script-manage-{phase}-{}",
                            tab_id.0
                        )))
                        .debug_selector({
                            let selector = format!("http-script-manage:{phase}:{}", tab_id.0);
                            move || selector.clone()
                        })
                        .label(tr("app.http.script_library_manage"))
                        .small()
                        .ghost()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.http_script_library_open_modal(window, cx);
                        })),
                    )
            });

            cards = cards.child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_alt)
                    .child(header)
                    .when_some(expanded_panel, |this, panel| this.child(panel)),
            );
        }
        let selected_ids: Vec<&str> = selections
            .iter()
            .map(|selection| selection.script_id.as_str())
            .collect();
        let entries: Vec<(String, String)> = self
            .http_scripts
            .iter()
            .filter(|script| !selected_ids.contains(&script.id.as_str()))
            .map(|script| (script.id.clone(), script.name.clone()))
            .collect();
        let has_entries = !entries.is_empty();
        let owner = cx.entity();
        let add_selector = format!("http-script-add:{phase}:{}", tab_id.0);
        // 紧凑虚线「添加」按钮；下拉里列脚本，末尾固定「管理脚本库」入口。
        let add_button = Button::new(SharedString::from(format!(
            "http-script-add-{phase}-{}",
            tab_id.0
        )))
        .debug_selector({
            let selector = add_selector;
            move || selector.clone()
        })
        .label(format!(
            "+ {}",
            tr(if is_post {
                "app.http.scripts_add_post"
            } else {
                "app.http.scripts_add_pre"
            })
        ))
        .small()
        .ghost()
        .border_1()
        .border_dashed()
        .border_color(colors.border)
        .rounded(colors.radius)
        .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
            let mut menu = menu.min_w(px(240.));
            for (script_id, name) in &entries {
                let owner = owner.clone();
                let script_id = script_id.clone();
                let name = name.clone();
                let item_selector =
                    format!("http-script-add-item:{phase}:{}:{script_id}", tab_id.0);
                menu = menu.item(
                    PopupMenuItem::element(move |_, _| {
                        div()
                            .debug_selector({
                                let selector = item_selector.clone();
                                move || selector.clone()
                            })
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_2()
                            .child(app_icon_box(AppIcon::FileSql, 14., 11., colors.muted))
                            .child(div().text_size(ui_text_size(12.)).child(name.clone()))
                    })
                    .on_click(move |_, _, cx| {
                        let script_id = script_id.clone();
                        let _ = owner.update(cx, |this, cx| {
                            this.http_script_add(tab_id, is_post, script_id, cx);
                        });
                    }),
                );
            }
            if !has_entries {
                // 空库提示不可点，只占一行；建脚本走下方管理入口。
                menu = menu.item(PopupMenuItem::element(move |_, _| {
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_2()
                        .child(app_icon_box(AppIcon::FileSql, 14., 11., colors.muted))
                        .child(
                            div()
                                .text_size(ui_text_size(12.))
                                .text_color(colors.muted)
                                .child(tr("app.http.script_library_none")),
                        )
                }));
            }
            menu.separator().item(
                PopupMenuItem::element(move |_, _| {
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_2()
                        .child(app_icon_box(AppIcon::List, 14., 11., colors.muted))
                        .child(
                            div()
                                .text_size(ui_text_size(12.))
                                .child(tr("app.http.script_library_manage")),
                        )
                })
                .on_click({
                    let owner = owner.clone();
                    move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            this.http_script_library_open_modal(window, cx);
                        });
                    }
                }),
            )
        });
        // 分组卡片：标题栏 + 内容区；空态给一行浅提示，避免只剩按钮悬空。
        let add_row = div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().flex().child(add_button))
            .when(selections.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.http.scripts_none")),
                )
            });
        let inline_block = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(tr("app.http.script_inline_label")),
            )
            .child(
                div()
                    .debug_selector({
                        let selector = format!("http-script-inline:{phase}:{}", tab_id.0);
                        move || selector.clone()
                    })
                    .h(px(200.))
                    .flex_none()
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.input_bg)
                    .p_2()
                    .font_family(crate::PLATFORM_MONOSPACE_FONT)
                    .child(Editor::new(&inline_editor).h_full()),
            );
        div()
            .flex_none()
            .flex()
            .flex_col()
            .rounded(colors.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.panel_bg)
            .child(
                div()
                    .id(SharedString::from(format!(
                        "http-script-section-header-{phase}-{}",
                        tab_id.0
                    )))
                    .debug_selector({
                        let selector = format!("http-script-section-header:{phase}:{}", tab_id.0);
                        move || selector.clone()
                    })
                    .px_3()
                    .py_2p5()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(colors.border)
                    .justify_between()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.http_script_toggle_section(tab_id, is_post, cx);
                    }))
                    .child(
                        div()
                            .text_size(ui_text_size(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "http-script-library-open-{phase}-{}",
                                        tab_id.0
                                    )))
                                    .debug_selector({
                                        let selector = if is_post {
                                            format!("http-script-library-open:post:{}", tab_id.0)
                                        } else {
                                            "http-script-library-open".to_string()
                                        };
                                        move || selector.clone()
                                    })
                                    .px_1p5()
                                    .rounded(colors.radius)
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(colors.hover))
                                    .text_size(ui_text_size(11.))
                                    .text_color(colors.muted)
                                    .child(tr("app.http.script_library_button"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.http_script_library_open_modal(window, cx);
                                    })),
                            )
                            .child(
                                // 只是折叠状态指示；点击整条标题栏都会切换。
                                div()
                                    .debug_selector({
                                        let selector = format!(
                                            "http-script-section-toggle:{phase}:{}",
                                            tab_id.0
                                        );
                                        move || selector.clone()
                                    })
                                    .child(app_icon_box(
                                        if collapsed {
                                            AppIcon::ChevronRight
                                        } else {
                                            AppIcon::ChevronDown
                                        },
                                        16.,
                                        12.,
                                        colors.muted,
                                    )),
                            ),
                    ),
            )
            .when(!collapsed, |this| {
                this.child(
                    div()
                        .p_3()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(!selections.is_empty(), |this| this.child(cards))
                        .child(add_row)
                        .child(inline_block),
                )
            })
    }

    /// 当前环境的前置 URL；未选环境或未填写时为空串。
    fn http_env_base_url(&self, id: Option<&str>) -> String {
        id.and_then(|id| {
            self.controller
                .state()
                .settings
                .http_environments
                .iter()
                .find(|env| env.id == id)
                .map(|env| env.base_url.trim().to_string())
        })
        .unwrap_or_default()
    }

    /// 拆分模式 Host 输入；初始值优先请求自定义 Host，否则跟随环境。
    fn http_host_input(
        &mut self,
        tab_id: TabId,
        request: &HttpRequestState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = self.http_host_inputs.get(&tab_id) {
            return input.clone();
        }
        let initial = request
            .host_override
            .clone()
            .unwrap_or_else(|| self.http_env_base_url(self.http_active_environment.as_deref()));
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("app.http.host_placeholder"))
                .default_value(initial)
        });
        let subscription = cx.subscribe(
            &input,
            move |this: &mut NavicatMain, input, event: &InputEvent, cx| {
                if !matches!(event, InputEvent::Change) {
                    return;
                }
                let value = input.read(cx).value().trim().to_string();
                let env_base = this.http_env_base_url(this.http_active_environment.as_deref());
                let normalized = if value.is_empty() || value == env_base {
                    None
                } else {
                    Some(value)
                };
                let current = this
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(|tab| match &tab.kind {
                        TabKind::HttpRequest(request) => request.host_override.clone(),
                        _ => None,
                    });
                if current != normalized {
                    let event = this.dispatch(
                        AppCommand::SetHttpRequestHost {
                            tab_id,
                            host_override: normalized,
                        },
                        cx,
                    );
                    this.apply_app_event(&event, cx);
                }
                cx.notify();
            },
        );
        self.http_host_inputs.insert(tab_id, input.clone());
        self.http_host_subscriptions.insert(tab_id, subscription);
        input
    }

    /// 从 Host 下拉选环境：同步全局当前环境，并让 Host 跟随该环境。
    fn http_select_env_for_host(
        &mut self,
        tab_id: TabId,
        env_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_http_active_environment(Some(env_id.clone()), window, cx);
        let base = self.http_env_base_url(Some(&env_id));
        if let Some(input) = self.http_host_inputs.get(&tab_id).cloned() {
            input.update(cx, |input, cx| input.set_value(base, window, cx));
        }
        let event = self.dispatch(
            AppCommand::SetHttpRequestHost {
                tab_id,
                host_override: None,
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        cx.notify();
    }

    /// 按当前格式把响应正文同步进只读代码编辑器；正文或格式没变时不重复设置。
    fn http_response_body_input(
        &mut self,
        tab_id: TabId,
        response: &HttpResponseState,
        format_selection: Option<HttpResponseBodyFormat>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<EditorState>, HttpResponseBodyFormat) {
        let mut hasher = DefaultHasher::new();
        response.body.hash(&mut hasher);
        let body_hash = hasher.finish();
        let cached = self.http_response_body_sync.get(&tab_id).copied();
        // 正文与用户选择都没变时复用上次探测结果，避免每帧解析正文。
        let effective = match cached {
            Some((hash, effective, selection))
                if hash == body_hash && selection == format_selection =>
            {
                effective
            }
            _ => format_selection.unwrap_or_else(|| {
                HttpResponseBodyFormat::detect(&response.headers, &response.body)
            }),
        };
        let sync_key = (body_hash, effective, format_selection);
        let input = self
            .http_response_body_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("text")
                        .searchable(false)
                })
            })
            .clone();
        if cached != Some(sync_key) {
            let text = http_response_body_text(effective, &response.body);
            input.update(cx, |state, cx| {
                state.set_highlighter(effective.highlight_language(), cx);
                state.set_value(text, window, cx);
            });
            self.http_response_body_sync.insert(tab_id, sync_key);
            // 正文换新后搜索匹配会自动失效，按当前查找词重新匹配。
            if self.http_response_search_open.contains(&tab_id) {
                self.http_response_search_apply(tab_id, cx);
            }
        }
        (input, effective)
    }

    /// 响应体查找条渲染快照；未展开时返回 None。
    fn http_response_search_ui(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<HttpResponseSearchBar> {
        if !self.http_response_search_open.contains(&tab_id) {
            return None;
        }
        let input = self.http_response_search_input(tab_id, window, cx);
        let editor = self.http_response_body_inputs.get(&tab_id)?.clone();
        let session = editor.read(cx).search_session();
        Some(HttpResponseSearchBar {
            input,
            case_sensitive: !session.case_insensitive,
            label: session.matcher.label(),
            has_matches: !session.matcher.is_empty(),
        })
    }

    /// 惰性创建响应体查找框，并接上实时搜索。
    fn http_response_search_input(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let query = self
            .http_response_search_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .submit_on_enter(true)
                        .placeholder(tr("app.http.body_search_placeholder"))
                })
            })
            .clone();
        if !self
            .http_response_search_subscriptions
            .contains_key(&tab_id)
        {
            let subscription = cx.subscribe_in(
                &query,
                window,
                move |this: &mut NavicatMain, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.http_response_search_apply(tab_id, cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter { shift, .. } => {
                        if let Some(editor) = this.http_response_body_inputs.get(&tab_id).cloned() {
                            editor.update(cx, |editor, cx| {
                                if *shift {
                                    editor.previous_search_match(cx);
                                } else {
                                    editor.next_search_match(cx);
                                }
                            });
                        }
                        input.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    }
                    _ => {}
                },
            );
            self.http_response_search_subscriptions
                .insert(tab_id, subscription);
        }
        query
    }

    /// 把查找框内容同步到响应体编辑器高亮。
    fn http_response_search_apply(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let (Some(editor), Some(query)) = (
            self.http_response_body_inputs.get(&tab_id).cloned(),
            self.http_response_search_inputs.get(&tab_id).cloned(),
        ) else {
            return;
        };
        let value = query.read(cx).value().to_string();
        let case_insensitive = editor.read(cx).search_session().case_insensitive;
        editor.update(cx, |editor, cx| {
            editor.set_search_query(value, case_insensitive, cx);
        });
    }

    /// 展开查找条并把焦点交给查找框。
    fn http_response_search_show(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.http_response_body_inputs.contains_key(&tab_id) {
            return;
        }
        let query = self.http_response_search_input(tab_id, window, cx);
        self.http_response_search_open.insert(tab_id);
        // 与 VS Code 一致：用当前选中的单行文本预填查找框。
        let selected = self
            .http_response_body_inputs
            .get(&tab_id)
            .map(|editor| editor.read(cx).selected_value().to_string())
            .unwrap_or_default();
        if !selected.is_empty() && !selected.contains('\n') {
            query.update(cx, |query, cx| {
                query.set_value(selected, window, cx);
                query.select_all(window, cx);
            });
        }
        query.update(cx, |query, cx| query.focus(window, cx));
        self.http_response_search_apply(tab_id, cx);
        cx.notify();
    }

    /// 收起查找条并清掉高亮。
    fn http_response_search_close(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_response_search_open.remove(&tab_id);
        if let Some(editor) = self.http_response_body_inputs.get(&tab_id).cloned() {
            editor.update(cx, |editor, cx| {
                editor.close_search(cx);
                editor.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn http_response_search_toggle_case(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some(editor) = self.http_response_body_inputs.get(&tab_id).cloned() else {
            return;
        };
        let case_insensitive = !editor.read(cx).search_session().case_insensitive;
        let value = self
            .http_response_search_inputs
            .get(&tab_id)
            .map(|query| query.read(cx).value().to_string())
            .unwrap_or_default();
        editor.update(cx, |editor, cx| {
            editor.set_search_query(value, case_insensitive, cx);
        });
        cx.notify();
    }

    fn http_request_inputs(
        &mut self,
        tab_id: TabId,
        request: &HttpRequestState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (
        Entity<InputState>,
        Entity<TextareaState>,
        Entity<EditorState>,
        Entity<TextareaState>,
    ) {
        let url = self
            .http_url_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(tr("app.http.url_path_placeholder"))
                        .default_value(request.url.clone())
                })
            })
            .clone();
        // 未聚焦时惰性装 chip，覆盖载入历史 / 程序化改值等没有 Blur 事件的路径。
        if !url.read(cx).focus_handle(cx).is_focused(window) {
            http_tokenize_input(&url, window, cx);
        }
        // 参数是默认分区：首次渲染就从 URL 建行，不能等用户点一次 tab。
        if !self.http_param_row_counts.contains_key(&tab_id) {
            self.http_reload_param_rows(tab_id, &url, window, cx);
        }
        if !self.http_url_subscriptions.contains_key(&tab_id) {
            let subscription = cx.subscribe_in(
                &url,
                window,
                move |this: &mut NavicatMain, input, event: &InputEvent, window, cx| match event {
                    // 聚焦还原纯文本继续编辑；失焦把 `{{var}}` 装成 chip。
                    InputEvent::Focus => {
                        this.http_var_completion = None;
                        http_plain_input(input, window, cx);
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        this.http_var_completion = None;
                        http_tokenize_input(input, window, cx);
                        cx.notify();
                    }
                    InputEvent::Change => {
                        this.http_update_var_completion(
                            tab_id,
                            HttpCompletionTarget::Url,
                            input,
                            cx,
                        );
                        cx.notify();
                    }
                    _ => {}
                },
            );
            self.http_url_subscriptions.insert(tab_id, subscription);
        }
        let headers = self
            .http_headers_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(6)
                        .placeholder(tr("app.http.headers_placeholder"))
                        .default_value(request.headers.clone())
                })
            })
            .clone();
        // 请求体用代码编辑器：JSON/HTML/JS 有语法高亮和行号。
        let body_language = *self.http_body_languages.entry(tab_id).or_default();
        let body = self
            .http_body_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language(body_language.grammar())
                        // 关掉内置整行查找面板，快捷键改由右上角浮层接管。
                        .searchable(false)
                        .placeholder(tr("app.http.body_placeholder"))
                        .default_value(request.body.clone())
                })
            })
            .clone();
        // 实时校验 raw JSON：正文一变就把 serde_json 的错误挂成编辑器诊断。
        if !self
            .http_body_validation_subscriptions
            .contains_key(&tab_id)
        {
            let subscription = cx.subscribe_in(
                &body,
                window,
                move |this: &mut NavicatMain, _editor, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.http_validate_body_json(tab_id, cx);
                    }
                },
            );
            self.http_body_validation_subscriptions
                .insert(tab_id, subscription);
            // default_value 不触发 Change，首次挂载要主动校验一次。
            self.http_validate_body_json(tab_id, cx);
        }
        let tests = self
            .http_response_test_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(6)
                        .placeholder(tr("app.http.tests_placeholder"))
                })
            })
            .clone();
        // 内联脚本与请求一起渲染/保存；提前建实体，避免用户没打开脚本分区时保存丢源码。
        self.http_script_editor(tab_id, false, window, cx);
        self.http_script_editor(tab_id, true, window, cx);
        (url, headers, body, tests)
    }

    fn run_http_tests(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let source = self
            .http_response_test_inputs
            .get(&tab_id)
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let response = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => request.response.clone(),
                _ => None,
            });
        let results = response
            .map(|response| {
                crate::evaluate_http_tests(
                    &source,
                    response.status,
                    &response.headers,
                    &response.body,
                )
            })
            .unwrap_or_default();
        self.http_response_test_results.insert(tab_id, results);
        cx.notify();
    }

    fn http_draft(
        &self,
        _tab_id: TabId,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        body: &Entity<EditorState>,
        cx: &App,
    ) -> (String, String, String) {
        (
            url.read(cx).value().to_string(),
            headers.read(cx).value().to_string(),
            body.read(cx).value().to_string(),
        )
    }

    fn http_update_request(
        &mut self,
        tab_id: TabId,
        method: HttpMethod,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        body: &Entity<EditorState>,
        cx: &mut Context<Self>,
    ) {
        let (url, headers, body) = self.http_draft(tab_id, url, headers, body, cx);
        let event = self.dispatch(
            AppCommand::UpdateHttpRequest {
                tab_id,
                method,
                url,
                headers,
                body,
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        cx.notify();
    }

    fn http_variable_values_for_send(
        &self,
        tab_id: TabId,
        env_vars: BTreeMap<String, String>,
        script_vars: &std::collections::BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let mut vars = env_vars;
        vars.extend(
            self.http_script_variables
                .get(&tab_id)
                .cloned()
                .unwrap_or_default(),
        );
        vars.extend(script_vars.clone());
        vars
    }

    fn resolve_http_env_for_send(
        &mut self,
        tab_id: TabId,
        url: &str,
        headers: &str,
        body: &str,
        script_vars: &std::collections::BTreeMap<String, String>,
    ) -> ResolvedHttpSend {
        let env_vars = match self.http_active_environment.clone() {
            Some(id) => self.http_env_values_for_send(&id),
            None => BTreeMap::new(),
        };
        let vars = self.http_variable_values_for_send(tab_id, env_vars, script_vars);
        // 未定义变量保留 `{{name}}` 字面量继续发送，界面已用红色提示。
        let resolve = |text: &str| resolve_http_env_template_lossy(text, &vars);
        (resolve(url), resolve(headers), resolve(body), vars)
    }

    /// 解析 URL 查询串为参数行；不解析 URL 主体，模板 URL 也能工作。
    fn http_parse_url_params(url: &str) -> Vec<(String, String)> {
        let without_fragment = url.split_once('#').map(|(head, _)| head).unwrap_or(url);
        let Some((_, query)) = without_fragment.split_once('?') else {
            return Vec::new();
        };
        url::form_urlencoded::parse(query.as_bytes())
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect()
    }

    /// 惰性创建参数表格输入框；不覆盖用户尚未应用的编辑。
    fn http_param_rows(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let count = *self.http_param_row_counts.entry(tab_id).or_insert(0);
        for index in 0..count {
            self.http_param_enabled
                .entry((tab_id, index))
                .or_insert(true);
            let key = self
                .http_param_name_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(tr("app.http.param_key_placeholder"))
                    })
                })
                .clone();
            let value = self
                .http_param_value_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(tr("app.http.param_value_placeholder"))
                    })
                })
                .clone();
            if !value.read(cx).focus_handle(cx).is_focused(window) {
                http_tokenize_input(&value, window, cx);
            }
            for (is_value, input) in [(false, key), (true, value)] {
                if self
                    .http_param_input_subscriptions
                    .contains_key(&(tab_id, index, is_value))
                {
                    continue;
                }
                let subscription = cx.subscribe_in(
                    &input,
                    window,
                    move |this: &mut NavicatMain, input, event: &InputEvent, window, cx| match event
                    {
                        InputEvent::Focus => {
                            if is_value {
                                this.http_var_completion = None;
                                http_plain_input(input, window, cx);
                            }
                            cx.notify();
                        }
                        InputEvent::Blur => {
                            if is_value {
                                this.http_var_completion = None;
                                http_tokenize_input(input, window, cx);
                            }
                            cx.notify();
                        }
                        InputEvent::Change if is_value => {
                            this.http_update_var_completion(
                                tab_id,
                                HttpCompletionTarget::Param(index),
                                input,
                                cx,
                            );
                            this.http_sync_params_to_url(tab_id, window, cx);
                            cx.notify();
                        }
                        InputEvent::Change => {
                            this.http_sync_params_to_url(tab_id, window, cx);
                            cx.notify();
                        }
                        _ => {}
                    },
                );
                self.http_param_input_subscriptions
                    .insert((tab_id, index, is_value), subscription);
            }
            self.http_param_description_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| {
                        InputState::new(window, cx).placeholder(tr("app.http.param_description"))
                    })
                });
        }
        count
    }

    /// 从当前 URL 重新加载参数行；覆盖尚未应用的编辑。
    fn http_reload_param_rows(
        &mut self,
        tab_id: TabId,
        url_input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let url = url_input.read(cx).value().to_string();
        let parsed = Self::http_parse_url_params(&url);
        let count = parsed.len();
        self.http_param_row_counts.insert(tab_id, count);
        for index in 0..count {
            let default = parsed.get(index).cloned().unwrap_or_default();
            self.http_param_enabled.insert((tab_id, index), true);
            let key = self
                .http_param_name_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
            let value = self
                .http_param_value_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
            self.http_param_description_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)));
            key.update(cx, |input, cx| {
                input.set_value(default.0.clone(), window, cx)
            });
            value.update(cx, |input, cx| {
                input.set_value(default.1.clone(), window, cx)
            });
        }
        cx.notify();
        count
    }

    /// 当前参数表格里启用的行；空参数名跳过。
    fn http_param_rows_values(&self, tab_id: TabId, cx: &App) -> Vec<(String, String)> {
        let count = *self.http_param_row_counts.get(&tab_id).unwrap_or(&0);
        (0..count)
            .filter_map(|index| {
                if !self
                    .http_param_enabled
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(true)
                {
                    return None;
                }
                let key = self
                    .http_param_name_inputs
                    .get(&(tab_id, index))?
                    .read(cx)
                    .value()
                    .to_string();
                if key.trim().is_empty() {
                    return None;
                }
                let value = self
                    .http_param_value_inputs
                    .get(&(tab_id, index))?
                    .read(cx)
                    .value()
                    .to_string();
                Some((key, value))
            })
            .collect()
    }

    /// 当前标签页可用于模板展开的变量表（环境 / 脚本）。
    fn http_template_vars(&mut self, tab_id: TabId) -> BTreeMap<String, String> {
        let env_vars = match self.http_active_environment.clone() {
            Some(id) => self.http_env_values_for_send(&id),
            None => BTreeMap::new(),
        };
        self.http_variable_values_for_send(tab_id, env_vars, &BTreeMap::new())
    }

    /// 把单个模板解析成展示分段。
    fn http_template_segments(
        &mut self,
        tab_id: TabId,
        template: &str,
        _cx: &App,
    ) -> Vec<HttpTemplateSegment> {
        resolve_http_env_template_segments(template, &self.http_template_vars(tab_id))
    }

    /// 光标在 `{{` 之后时刷新补全候选；离开该位置则关闭。
    fn http_update_var_completion(
        &mut self,
        tab_id: TabId,
        target: HttpCompletionTarget,
        input: &Entity<InputState>,
        cx: &App,
    ) {
        let state = input.read(cx);
        let text = state.value().to_string();
        let selection = state.selected_range();
        let detected = (selection.start == selection.end)
            .then(|| http_var_query_at(&text, selection.end))
            .flatten();
        match detected {
            Some((range, query)) => {
                let selected = self
                    .http_var_completion
                    .as_ref()
                    .filter(|completion| completion.tab_id == tab_id && completion.target == target)
                    .map(|completion| completion.selected)
                    .unwrap_or(0);
                self.http_var_completion = Some(HttpVarCompletion {
                    tab_id,
                    target,
                    range,
                    query,
                    selected,
                });
            }
            None => {
                if self.http_var_completion.as_ref().is_some_and(|completion| {
                    completion.tab_id == tab_id && completion.target == target
                }) {
                    self.http_var_completion = None;
                }
            }
        }
    }

    /// 选中候选：把 `{{prefix` 补成 `{{name}}`，光标停在 `}}` 之后。
    fn http_accept_var_completion(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(completion) = self.http_var_completion.take() else {
            return;
        };
        let input = match completion.target {
            HttpCompletionTarget::Url => self.http_url_inputs.get(&completion.tab_id).cloned(),
            HttpCompletionTarget::Param(index) => self
                .http_param_value_inputs
                .get(&(completion.tab_id, index))
                .cloned(),
            HttpCompletionTarget::Header(index) => self
                .http_header_value_inputs
                .get(&(completion.tab_id, index))
                .cloned(),
        };
        let Some(input) = input else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let (Some(before), Some(after)) = (
            text.get(..completion.range.start),
            text.get(completion.range.end..),
        ) else {
            return;
        };
        let mut inserted = String::from("{{");
        inserted.push_str(&name);
        inserted.push_str("}}");
        let caret = before.len() + inserted.len();
        let updated = format!("{before}{inserted}{after}");
        input.update(cx, |input, cx| {
            input.set_value(updated, window, cx);
            input.set_selected_range(caret..caret, cx);
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        match completion.target {
            HttpCompletionTarget::Param(_) => {
                self.http_sync_params_to_url(completion.tab_id, window, cx);
            }
            HttpCompletionTarget::Header(_) => {
                if let Some(headers) = self.http_headers_inputs.get(&completion.tab_id).cloned() {
                    self.http_sync_header_rows(completion.tab_id, &headers, window, cx);
                }
            }
            HttpCompletionTarget::Url => {}
        }
        cx.notify();
    }

    /// 字段内每个变量的展示值：chip 着色与悬停卡片共用。
    fn http_token_values(
        &mut self,
        tab_id: TabId,
        template: &str,
        cx: &App,
    ) -> BTreeMap<String, (String, bool)> {
        self.http_template_segments(tab_id, template, cx)
            .into_iter()
            .filter_map(|segment| {
                let name = segment.name?;
                Some((name, (segment.text, segment.missing)))
            })
            .collect()
    }

    /// 把参数表格写回 URL 查询串（保留 fragment 与模板占位符）。
    fn http_apply_params(
        &mut self,
        tab_id: TabId,
        url_input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url = url_input.read(cx).value().to_string();
        let rows = self.http_param_rows_values(tab_id, cx);
        let updated = http_merge_params_into_url(&url, rows);
        url_input.update(cx, |input, cx| input.set_value(updated, window, cx));
        cx.notify();
    }

    /// 参数表格改动后立即写回 URL，和 Postman 一样两个视图实时同步。
    fn http_sync_params_to_url(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = self.http_url_inputs.get(&tab_id).cloned() {
            self.http_apply_params(tab_id, &url, window, cx);
        }
    }

    fn http_param_bulk_text(
        &self,
        tab_id: TabId,
        mode: HttpParamBulkMode,
        cx: &Context<Self>,
    ) -> String {
        let count = self
            .http_param_row_counts
            .get(&tab_id)
            .copied()
            .unwrap_or(0);
        let mut lines = Vec::new();
        for index in 0..count {
            let name = self
                .http_param_name_inputs
                .get(&(tab_id, index))
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default();
            let value = self
                .http_param_value_inputs
                .get(&(tab_id, index))
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default();
            if name.trim().is_empty() && value.trim().is_empty() {
                continue;
            }
            let enabled = self
                .http_param_enabled
                .get(&(tab_id, index))
                .copied()
                .unwrap_or(true);
            let description = self
                .http_param_description_inputs
                .get(&(tab_id, index))
                .map(|input| input.read(cx).value().to_string())
                .unwrap_or_default();
            match mode {
                HttpParamBulkMode::Comma => lines.push(format!(
                    "{},{},{},{}",
                    if enabled { "true" } else { "false" },
                    name,
                    value,
                    description
                )),
                HttpParamBulkMode::Colon => lines.push(format!("{name}:{value}")),
                HttpParamBulkMode::Equals => {
                    // 查询串只能表达启用的参数；未启用行不写进文本。
                    if enabled {
                        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
                        serializer.append_pair(&name, &value);
                        let pair = serializer.finish();
                        lines.push(pair.replace("%7B%7B", "{{").replace("%7D%7D", "}}"));
                    }
                }
            }
        }
        lines.join(if mode == HttpParamBulkMode::Equals {
            "&"
        } else {
            "\n"
        })
    }

    fn http_param_bulk_open(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.http_param_bulk_text(tab_id, HttpParamBulkMode::Comma, cx);
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(12)
                .default_value(text)
                .placeholder(tr("app.http.param_bulk_comma_format"))
        });
        self.http_param_bulk_modal = Some(HttpParamBulkModal {
            tab_id,
            mode: HttpParamBulkMode::Comma,
            input,
        });
        cx.notify();
    }

    /// 切换批量编辑模式：重算当前模式的文本，并同步输入框占位提示。
    fn http_param_bulk_switch_mode(
        &mut self,
        mode: HttpParamBulkMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(modal) = self.http_param_bulk_modal.clone() else {
            return;
        };
        let text = self.http_param_bulk_text(modal.tab_id, mode, cx);
        if let Some(current) = self.http_param_bulk_modal.as_mut() {
            current.mode = mode;
        }
        modal.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.set_placeholder(tr(mode.format_key()), window, cx);
        });
        cx.notify();
    }

    fn http_param_bulk_cancel(&mut self, cx: &mut Context<Self>) {
        self.http_param_bulk_modal = None;
        cx.notify();
    }

    fn http_param_bulk_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = self.http_param_bulk_modal.clone() else {
            return;
        };
        let text = modal.input.read(cx).value().to_string();
        let parsed = parse_http_param_bulk(&text, modal.mode);
        let tab_id = modal.tab_id;
        self.http_param_row_counts.insert(tab_id, parsed.len());
        for (index, (enabled, name, value, description)) in parsed.into_iter().enumerate() {
            self.http_param_enabled.insert((tab_id, index), enabled);
            let key = self
                .http_param_name_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
                .clone();
            let value_input = self
                .http_param_value_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
                .clone();
            key.update(cx, |input, cx| input.set_value(name, window, cx));
            value_input.update(cx, |input, cx| input.set_value(value, window, cx));
            let description_input = self
                .http_param_description_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
                .clone();
            description_input.update(cx, |input, cx| input.set_value(description, window, cx));
        }
        self.http_param_bulk_modal = None;
        if let Some(url) = self.http_url_inputs.get(&tab_id).cloned() {
            self.http_apply_params(tab_id, &url, window, cx);
        }
        cx.notify();
    }

    fn http_param_bulk_modal(
        &self,
        colors: UiColors,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(modal) = self.http_param_bulk_modal.clone() else {
            return div();
        };
        let input = modal.input.clone();
        let mode_chip = |label: SharedString, mode: HttpParamBulkMode, active: bool| {
            let selector = match mode {
                HttpParamBulkMode::Comma => "http-param-bulk-comma",
                HttpParamBulkMode::Colon => "http-param-bulk-colon",
                HttpParamBulkMode::Equals => "http-param-bulk-equals",
            };
            div()
                .debug_selector(move || selector.to_string())
                .h(px(30.))
                .px_3()
                .rounded(colors.radius)
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(ui_text_size(12.))
                .when(active, |this| {
                    this.bg(colors.info)
                        .text_color(colors.panel_bg)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .when(!active, |this| {
                    this.text_color(colors.muted)
                        .hover(move |style| style.bg(colors.hover).text_color(colors.text))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this: &mut NavicatMain, _, window, cx| {
                        this.http_param_bulk_switch_mode(mode, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(label)
        };

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(if colors.is_dark {
                hsla(220. / 360., 0.12, 0.08, 0.54)
            } else {
                hsla(210. / 360., 0.20, 0.20, 0.16)
            })
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(760.))
                    .max_w(px(920.))
                    .rounded(colors.radius_lg)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_bg)
                    .shadow(vec![box_shadow(
                        px(0.),
                        px(18.),
                        px(42.),
                        px(0.),
                        hsla(0., 0., 0., if colors.is_dark { 0.42 } else { 0.18 }),
                    )])
                    .overflow_hidden()
                    .text_color(colors.text)
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(52.))
                            .flex_none()
                            .px_4()
                            .border_b_1()
                            .border_color(colors.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(ui_text_size(14.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(tr("app.http.param_bulk")),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "http-param-bulk-close".to_string())
                                    .size(px(24.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .rounded(colors.radius)
                                    .hover(move |style| style.bg(colors.hover))
                                    .child(app_icon(AppIcon::Close, 14., colors.muted))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.http_param_bulk_cancel(cx)
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px_4()
                            .pt_4()
                            .flex()
                            .items_center()
                            .gap_3()
                            // 分段控件：选中态实心高亮，比纯文字按钮更容易分辨。
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .p(px(3.))
                                    .rounded(colors.radius)
                                    .border_1()
                                    .border_color(colors.border_soft)
                                    .bg(colors.panel_alt)
                                    .child(mode_chip(
                                        tr("app.http.param_bulk_comma"),
                                        HttpParamBulkMode::Comma,
                                        modal.mode == HttpParamBulkMode::Comma,
                                    ))
                                    .child(mode_chip(
                                        tr("app.http.param_bulk_colon"),
                                        HttpParamBulkMode::Colon,
                                        modal.mode == HttpParamBulkMode::Colon,
                                    ))
                                    .child(mode_chip(
                                        tr("app.http.param_bulk_equals"),
                                        HttpParamBulkMode::Equals,
                                        modal.mode == HttpParamBulkMode::Equals,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(ui_text_size(11.))
                                    .text_color(colors.muted)
                                    .child(match modal.mode {
                                        HttpParamBulkMode::Comma => {
                                            tr("app.http.param_bulk_comma_format")
                                        }
                                        HttpParamBulkMode::Colon => {
                                            tr("app.http.param_bulk_colon_format")
                                        }
                                        HttpParamBulkMode::Equals => {
                                            tr("app.http.param_bulk_equals_format")
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div().px_4().py_3().flex_1().child(
                            div()
                                .h(px(300.))
                                .rounded(colors.radius)
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.input_bg)
                                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                                .child(Textarea::new(&input).h_full()),
                        ),
                    )
                    .child(
                        div()
                            .px_4()
                            .pb_2()
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .child(match modal.mode {
                                HttpParamBulkMode::Comma => tr("app.http.param_bulk_comma_hint"),
                                HttpParamBulkMode::Colon => tr("app.http.param_bulk_colon_hint"),
                                HttpParamBulkMode::Equals => tr("app.http.param_bulk_equals_hint"),
                            }),
                    )
                    .child(
                        div()
                            .h(px(64.))
                            .flex_none()
                            .px_4()
                            .border_t_1()
                            .border_color(colors.border)
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("http-param-bulk-cancel")
                                    .debug_selector(|| "http-param-bulk-cancel".to_string())
                                    .label(tr("app.common.cancel"))
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.http_param_bulk_cancel(cx)
                                    })),
                            )
                            .child(
                                Button::new("http-param-bulk-confirm")
                                    .debug_selector(|| "http-param-bulk-confirm".to_string())
                                    .label(tr("app.http.param_bulk_confirm"))
                                    .small()
                                    .primary()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.http_param_bulk_apply(window, cx)
                                    })),
                            ),
                    ),
            )
    }

    fn http_add_param_row(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let count = self.http_param_row_counts.entry(tab_id).or_insert(0);
        *count += 1;
        cx.notify();
    }

    fn http_remove_param_row(
        &mut self,
        tab_id: TabId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(&count) = self.http_param_row_counts.get(&tab_id) else {
            return;
        };
        if count == 0 || index >= count {
            return;
        }
        for position in index..count - 1 {
            let next = position + 1;
            if let Some(key) = self.http_param_name_inputs.remove(&(tab_id, next)) {
                self.http_param_name_inputs.insert((tab_id, position), key);
            }
            if let Some(value) = self.http_param_value_inputs.remove(&(tab_id, next)) {
                self.http_param_value_inputs
                    .insert((tab_id, position), value);
            }
            if let Some(description) = self.http_param_description_inputs.remove(&(tab_id, next)) {
                self.http_param_description_inputs
                    .insert((tab_id, position), description);
            }
            let enabled = self
                .http_param_enabled
                .remove(&(tab_id, next))
                .unwrap_or(true);
            self.http_param_enabled.insert((tab_id, position), enabled);
            for is_value in [false, true] {
                if let Some(subscription) = self
                    .http_param_input_subscriptions
                    .remove(&(tab_id, next, is_value))
                {
                    self.http_param_input_subscriptions
                        .insert((tab_id, position, is_value), subscription);
                }
            }
        }
        let last = count - 1;
        for is_value in [false, true] {
            self.http_param_input_subscriptions
                .remove(&(tab_id, last, is_value));
        }
        self.http_param_name_inputs.remove(&(tab_id, last));
        self.http_param_value_inputs.remove(&(tab_id, last));
        self.http_param_description_inputs.remove(&(tab_id, last));
        self.http_param_enabled.remove(&(tab_id, last));
        self.http_param_row_counts.insert(tab_id, last);
        self.http_sync_params_to_url(tab_id, window, cx);
        cx.notify();
    }

    fn http_auth_input(
        &mut self,
        tab_id: TabId,
        field: HttpAuthField,
        label: SharedString,
        default: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        self.http_auth_inputs
            .entry((tab_id, field))
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(label)
                        .default_value(default.to_string())
                })
            })
            .clone()
    }

    fn http_auth_textarea(
        &mut self,
        tab_id: TabId,
        field: HttpAuthField,
        label: SharedString,
        default: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<gpui_component::input::TextareaState> {
        self.http_auth_textareas
            .entry((tab_id, field))
            .or_insert_with(|| {
                cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(4)
                        .placeholder(label)
                        .default_value(default.to_string())
                })
            })
            .clone()
    }

    fn http_auth_value(&self, tab_id: TabId, field: HttpAuthField, cx: &App) -> String {
        if let Some(input) = self.http_auth_inputs.get(&(tab_id, field)) {
            return input.read(cx).value().to_string();
        }
        if let Some(input) = self.http_auth_textareas.get(&(tab_id, field)) {
            return input.read(cx).value().to_string();
        }
        String::new()
    }

    /// 当前标签页的鉴权配置；发送时交给后台线程换算成请求头。
    fn http_auth_config(&self, tab_id: TabId, cx: &App) -> HttpAuthConfig {
        let kind = self
            .http_auth_kind
            .get(&tab_id)
            .copied()
            .unwrap_or_default();
        let mut config = HttpAuthConfig::new(kind);
        for spec in http_auth_field_specs(kind) {
            config.fields.insert(
                spec.key.to_string(),
                self.http_auth_value(tab_id, spec.key, cx),
            );
        }
        config
    }

    /// 保存当前请求：整条记录（含请求头/体）加密落 SQLite，TOML 不落明文。
    /// 同级末尾序号：文件夹与请求共用一个递增序列。
    fn http_next_sibling_order(&self, parent: Option<&str>) -> i64 {
        self.http_folders
            .iter()
            .filter(|folder| folder.parent_id.as_deref() == parent)
            .map(|folder| folder.sort_order)
            .chain(
                self.http_saved_requests
                    .iter()
                    .filter(|request| request.folder_id.as_deref() == parent)
                    .map(|request| request.sort_order),
            )
            .max()
            .map(|value| value + 1)
            .unwrap_or(0)
    }

    /// 按给定顺序重写同一父级内所有节点的 `sort_order`；只写变化的记录。
    fn http_apply_sibling_order(
        &mut self,
        order: &[HttpTreeEntry],
    ) -> fluxdb_core::Result<()> {
        for (index, entry) in order.iter().enumerate() {
            let order = index as i64;
            match entry {
                HttpTreeEntry::Folder(id) => {
                    let Some(folder) = self
                        .http_folders
                        .iter_mut()
                        .find(|folder| folder.id == *id)
                    else {
                        continue;
                    };
                    if folder.sort_order == order {
                        continue;
                    }
                    folder.sort_order = order;
                    self.storage.save_http_folder(folder)?;
                }
                HttpTreeEntry::Request(id) => {
                    let Some(request) = self
                        .http_saved_requests
                        .iter_mut()
                        .find(|request| request.id == *id)
                    else {
                        continue;
                    };
                    if request.sort_order == order {
                        continue;
                    }
                    request.sort_order = order;
                    self.storage.save_http_saved_request(request)?;
                }
            }
        }
        Ok(())
    }

    fn save_http_request(
        &mut self,
        tab_id: TabId,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        body: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (url_text, headers_text, body_text) = self.http_draft(tab_id, url, headers, body, cx);
        let host_override = if http_url_is_absolute(&url_text) {
            None
        } else {
            self.http_host_inputs
                .get(&tab_id)
                .map(|input| input.read(cx).value().trim().to_string())
                .filter(|host| {
                    !host.is_empty()
                        && host != &self.http_env_base_url(self.http_active_environment.as_deref())
                })
        };
        let method = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.method.as_str().to_string()),
                _ => None,
            })
            .unwrap_or_else(|| HttpMethod::Get.as_str().to_string());
        let existing = self
            .http_saved_requests
            .iter()
            .find(|item| item.id == self.http_tab_saved_id.get(&tab_id).cloned().unwrap_or_default())
            .cloned();
        let id = existing
            .as_ref()
            .map(|item| item.id.clone())
            .unwrap_or_else(|| http_new_id("http-saved"));
        // 首次保存写入创建时选定的文件夹；覆盖保存保留原文件夹与顺序。
        let (folder_id, sort_order) = match &existing {
            Some(previous) => (previous.folder_id.clone(), previous.sort_order),
            None => {
                let folder = self.http_pending_folders.get(&tab_id).cloned().flatten();
                let order = self.http_next_sibling_order(folder.as_deref());
                (folder, order)
            }
        };
        let collection = http_folder_path(&self.http_folders, folder_id.as_deref());
        let draft_name = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => request.name.clone(),
                _ => None,
            })
            .filter(|name| !name.trim().is_empty());
        // 覆盖保存不改用户已重命名的请求；草稿名优先，其次 URL，最后「未命名请求」。
        let name = existing
            .as_ref()
            .map(|item| item.name.clone())
            .or(draft_name)
            .unwrap_or_else(|| {
                if url_text.trim().is_empty() {
                    tr("app.http.untitled_request").to_string()
                } else {
                    let mut short = url_text.trim().to_string();
                    if short.chars().count() > 80 {
                        short = short.chars().take(80).collect();
                    }
                    short
                }
            });
        let pre_scripts = self.http_script_selections(tab_id, false).to_vec();
        let post_scripts = self.http_script_selections(tab_id, true).to_vec();
        let pre_source = self.http_script_source(tab_id, false, cx);
        let post_source = self.http_script_source(tab_id, true, cx);
        let body_kind = *self.http_body_kinds.entry(tab_id).or_default();
        let body_language = *self.http_body_languages.entry(tab_id).or_default();
        let body_fields = self.http_body_all_fields(tab_id, cx);
        let auth = self.http_auth_config(tab_id, cx);
        let transport = self.http_request_transport(tab_id);
        let saved = fluxdb_core::SavedHttpRequest {
            id: id.clone(),
            name,
            collection,
            folder_id: folder_id.clone(),
            sort_order,
            method,
            url: url_text,
            host_override,
            headers: headers_text,
            body: body_text,
            body_kind: body_kind.as_str().to_string(),
            body_language: body_language.as_str().to_string(),
            body_fields,
            environment_id: self.http_active_environment.clone(),
            pre_request_scripts: pre_scripts,
            post_response_scripts: post_scripts,
            pre_request_source: pre_source,
            post_response_source: post_source,
            auth_kind: auth.kind.as_str().to_string(),
            auth_fields: auth.fields,
            transport,
        };
        if let Err(error) = self.storage.save_http_saved_request(&saved) {
            self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
            tracing::warn!(error = %error, "保存 API 请求失败");
            return;
        }
        if let Some(position) = self
            .http_saved_requests
            .iter()
            .position(|item| item.id == id)
        {
            self.http_saved_requests[position] = saved;
        } else {
            self.http_saved_requests.push(saved);
        }
        let saved_name = self
            .http_saved_requests
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.name.clone())
            .unwrap_or_default();
        self.http_tab_saved_id.insert(tab_id, id);
        let event = self.dispatch(
            AppCommand::SetHttpRequestName {
                tab_id,
                name: Some(saved_name),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        self.http_pending_folders.remove(&tab_id);
        self.http_collections_open = true;
        if let Some(folder) = folder_id {
            self.http_folder_collapsed.remove(&folder);
            let name = http_folder_by_id(&self.http_folders, &folder)
                .map(|folder| folder.name.clone())
                .unwrap_or_default();
            self.http_focus_folder = Some(folder);
            self.show_message(
                format!("{} {}", tr("app.http.saved_to"), name),
                AppMessageKind::Info,
                cx,
            );
        } else {
            self.http_focus_folder = None;
            self.show_message(tr("app.http.saved_root"), AppMessageKind::Info, cx);
        }
        // 同步头部表格状态：请求头文本可能来自 Raw 分区的编辑。
        self.http_reload_header_rows(tab_id, headers, window, cx);
        cx.notify();
    }

    /// 打开「集合」区的新建文件夹输入行；`parent = None` 表示最外层。
    fn begin_http_new_folder(
        &mut self,
        parent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.http_sidebar_filter.read(cx).value().trim().is_empty() {
            self.http_sidebar_filter.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        if let Some(folder) = &parent {
            self.http_folder_collapsed.remove(folder);
            self.http_collections_open = true;
        }
        self.http_focus_folder = parent.clone();
        self.http_new_folder_parent = parent;
        self.http_collection_input_open = true;
        self.http_collection_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// 提交新建文件夹：写 SQLite；空名回落默认名。
    fn commit_http_collection(&mut self, cx: &mut Context<Self>) {
        if !self.http_collection_input_open {
            return;
        }
        let mut name = self
            .http_collection_input
            .read(cx)
            .value()
            .trim()
            .trim_matches('/')
            .to_string();
        if name.is_empty() {
            name = tr("app.http.new_folder_default").to_string();
        }
        let parent = self.http_new_folder_parent.clone();
        let folder = fluxdb_core::HttpFolder {
            id: http_new_id("http-folder"),
            parent_id: parent.clone(),
            name: name.clone(),
            sort_order: self.http_next_sibling_order(parent.as_deref()),
        };
        if let Err(error) = self.storage.save_http_folder(&folder) {
            self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
            tracing::warn!(error = %error, "保存 API 文件夹失败");
            return;
        }
        self.http_folders.push(folder.clone());
        self.http_folder_collapsed.remove(&folder.id);
        self.http_focus_folder = Some(folder.id.clone());
        self.http_collection_input_open = false;
        self.http_new_folder_parent = None;
        self.http_collections_open = true;
        self.show_message(
            format!("{}「{}」", tr("app.http.folder_created"), name),
            AppMessageKind::Info,
            cx,
        );
        cx.notify();
    }

    /// 在指定文件夹（`None` = 最外层）新建请求草稿；树里不新增行，保存后才落树。
    fn open_http_request_in_folder(
        &mut self,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.http_sidebar_filter.read(cx).value().trim().is_empty() {
            self.http_sidebar_filter.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        let event = self.dispatch(AppCommand::OpenHttpRequest, cx);
        let AppEvent::TabOpened(tab_id) = event else {
            return;
        };
        self.http_pending_folders.insert(tab_id, folder.clone());
        if let Some(folder) = &folder {
            self.http_folder_collapsed.remove(folder);
            self.http_collections_open = true;
        }
        self.http_focus_folder = folder;
        let event = self.dispatch(
            AppCommand::UpdateHttpRequest {
                tab_id,
                method: HttpMethod::Get,
                url: String::new(),
                headers: String::new(),
                body: String::new(),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        self.show_connection_browser = true;
        cx.notify();
    }

    /// 从加密存储里打开一条已保存请求：已有标签则激活，否则新建并回填。
    fn open_http_saved_request(
        &mut self,
        saved_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = self
            .http_saved_requests
            .iter()
            .find(|item| item.id == saved_id)
            .cloned()
        else {
            return;
        };
        if let Some(tab_id) = self
            .http_tab_saved_id
            .iter()
            .find(|(_, id)| id.as_str() == saved_id)
            .map(|(tab_id, _)| *tab_id)
        {
            self.dispatch(AppCommand::ActivateTab(tab_id), cx);
            self.http_focus_folder = saved.folder_id.clone();
            self.show_connection_browser = true;
            cx.notify();
            return;
        }
        let event = self.dispatch(AppCommand::OpenHttpRequest, cx);
        self.apply_app_event(&event, cx);
        let AppEvent::TabOpened(tab_id) = event else {
            return;
        };
        let method = HttpMethod::parse(&saved.method).unwrap_or(HttpMethod::Get);
        let update = AppCommand::UpdateHttpRequest {
            tab_id,
            method,
            url: saved.url.clone(),
            headers: saved.headers.clone(),
            body: saved.body.clone(),
        };
        let event = self.dispatch(update, cx);
        self.apply_app_event(&event, cx);
        let event = self.dispatch(
            AppCommand::SetHttpRequestName {
                tab_id,
                name: Some(saved.name.clone()),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        let event = self.dispatch(
            AppCommand::SetHttpTransportSettings {
                tab_id,
                transport: saved.transport,
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        self.http_tab_saved_id.insert(tab_id, saved.id.clone());
        self.http_focus_folder = saved.folder_id.clone();
        self.set_http_active_environment(saved.environment_id.clone(), window, cx);
        let pre_scripts = saved.pre_request_scripts.clone();
        let post_scripts = saved.post_response_scripts.clone();
        // 预建输入实体，回填保存时的文本，确保首次渲染即显示请求内容。
        let request = HttpRequestState {
            method,
            url: saved.url,
            host_override: saved.host_override,
            headers: saved.headers,
            body: saved.body.clone(),
            ..HttpRequestState::new()
        };
        let (url_input, headers_input, body_input, _) =
            self.http_request_inputs(tab_id, &request, window, cx);
        url_input.update(cx, |input, cx| {
            input.set_value(request.url.clone(), window, cx)
        });
        if !http_url_is_absolute(&request.url) {
            let host_input = self.http_host_input(tab_id, &request, window, cx);
            let host = request
                .host_override
                .clone()
                .unwrap_or_else(|| self.http_env_base_url(self.http_active_environment.as_deref()));
            host_input.update(cx, |input, cx| input.set_value(host, window, cx));
        }
        headers_input.update(cx, |input, cx| {
            input.set_value(request.headers.clone(), window, cx)
        });
        body_input.update(cx, |input, cx| {
            input.set_value(request.body.clone(), window, cx)
        });
        let body_kind = HttpBodyKind::parse(&saved.body_kind);
        let body_language = HttpRawLanguage::parse(&saved.body_language);
        self.http_body_kinds.insert(tab_id, body_kind);
        self.http_body_languages.insert(tab_id, body_language);
        if let Some(editor) = self.http_body_inputs.get(&tab_id).cloned() {
            editor.update(cx, |editor, cx| {
                editor.set_highlighter(body_language.grammar(), cx);
            });
        }
        self.http_validate_body_json(tab_id, cx);
        // 旧数据没有 `body_fields`：urlencoded 正文可以直接解析回表格。
        let mut body_fields = saved.body_fields.clone();
        if body_fields.is_empty()
            && body_kind == HttpBodyKind::Urlencoded
            && !saved.body.trim().is_empty()
        {
            body_fields = url::form_urlencoded::parse(saved.body.as_bytes())
                .map(|(name, value)| fluxdb_core::HttpBodyField {
                    name: name.into_owned(),
                    value: value.into_owned(),
                    enabled: true,
                })
                .collect();
        }
        self.http_replace_body_rows(tab_id, &body_fields, window, cx);
        // 鉴权配置随记录加密保存；打开时回填类型与表单值。
        let auth_kind = HttpAuthKind::from_str(&saved.auth_kind);
        self.http_auth_kind.insert(tab_id, auth_kind);
        for spec in http_auth_field_specs(auth_kind) {
            let value = saved
                .auth_fields
                .get(spec.key)
                .cloned()
                .unwrap_or_else(|| spec.default.to_string());
            let label = tr(spec.label);
            if spec.multiline {
                let state =
                    self.http_auth_textarea(tab_id, spec.key, label, spec.default, window, cx);
                state.update(cx, |state, cx| state.set_value(value, window, cx));
            } else {
                let input = self.http_auth_input(tab_id, spec.key, label, spec.default, window, cx);
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
        self.http_pre_script_selections.insert(tab_id, pre_scripts);
        self.http_post_script_selections
            .insert(tab_id, post_scripts);
        let pre_editor = self.http_script_editor(tab_id, false, window, cx);
        pre_editor.update(cx, |editor, cx| {
            editor.set_value(saved.pre_request_source.clone(), window, cx);
        });
        let post_editor = self.http_script_editor(tab_id, true, window, cx);
        post_editor.update(cx, |editor, cx| {
            editor.set_value(saved.post_response_source.clone(), window, cx);
        });
        self.http_reload_header_rows(tab_id, &headers_input, window, cx);
        self.show_connection_browser = true;
        cx.notify();
    }

    /// 删除一条已保存请求，并关闭引用它的标签页。
    fn delete_http_saved_request(&mut self, saved_id: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.storage.delete_http_saved_request(saved_id) {
            self.show_message(tr("app.http.delete_failed"), AppMessageKind::Error, cx);
            tracing::warn!(error = %error, "删除 API 请求失败");
            return;
        }
        self.http_saved_requests.retain(|item| item.id != saved_id);
        let tab_ids: Vec<TabId> = self
            .http_tab_saved_id
            .iter()
            .filter(|(_, id)| id.as_str() == saved_id)
            .map(|(tab_id, _)| *tab_id)
            .collect();
        self.http_tab_saved_id.retain(|_, id| id != saved_id);
        if !tab_ids.is_empty() {
            self.dispatch(AppCommand::CloseTabs(tab_ids), cx);
        }
        self.show_message(tr("app.http.deleted"), AppMessageKind::Info, cx);
        cx.notify();
    }

    /// 删除文件夹及其全部子孙；其中请求的标签一并关闭。
    fn delete_http_folder_tree(&mut self, folder_id: &str, cx: &mut Context<Self>) {
        let mut folder_ids = vec![folder_id.to_string()];
        let mut index = 0;
        while index < folder_ids.len() {
            let parent = folder_ids[index].clone();
            for child in self
                .http_folders
                .iter()
                .filter(|folder| folder.parent_id.as_deref() == Some(parent.as_str()))
            {
                if !folder_ids.contains(&child.id) {
                    folder_ids.push(child.id.clone());
                }
            }
            index += 1;
        }
        let request_ids: Vec<String> = self
            .http_saved_requests
            .iter()
            .filter(|request| {
                request
                    .folder_id
                    .as_deref()
                    .is_some_and(|folder| folder_ids.iter().any(|id| id == folder))
            })
            .map(|request| request.id.clone())
            .collect();
        for id in &request_ids {
            if let Err(error) = self.storage.delete_http_saved_request(id) {
                tracing::warn!(error = %error, "删除文件夹内 API 请求失败");
            }
        }
        for id in &folder_ids {
            if let Err(error) = self.storage.delete_http_folder(id) {
                tracing::warn!(error = %error, "删除 API 文件夹失败");
            }
            self.http_folder_collapsed.remove(id);
        }
        self.http_saved_requests
            .retain(|request| !request_ids.contains(&request.id));
        self.http_folders
            .retain(|folder| !folder_ids.contains(&folder.id));
        if self
            .http_focus_folder
            .as_ref()
            .is_some_and(|focus| folder_ids.contains(focus))
        {
            self.http_focus_folder = None;
        }
        if self
            .http_new_folder_parent
            .as_ref()
            .is_some_and(|parent| folder_ids.contains(parent))
        {
            self.http_new_folder_parent = None;
            self.http_collection_input_open = false;
        }
        let tab_ids: Vec<TabId> = self
            .http_tab_saved_id
            .iter()
            .filter(|(_, id)| request_ids.iter().any(|request| request == *id))
            .map(|(tab_id, _)| *tab_id)
            .collect();
        self.http_tab_saved_id
            .retain(|_, id| !request_ids.iter().any(|request| request == id));
        if !tab_ids.is_empty() {
            self.dispatch(AppCommand::CloseTabs(tab_ids), cx);
        }
        self.show_message(tr("app.http.deleted"), AppMessageKind::Info, cx);
        cx.notify();
    }

    /// 复制请求：插到原请求之后并打开新标签。
    fn duplicate_http_saved_request(
        &mut self,
        saved_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(original) = self
            .http_saved_requests
            .iter()
            .find(|request| request.id == saved_id)
            .cloned()
        else {
            return;
        };
        let parent = original.folder_id.clone();
        let mut order = http_sibling_entries(
            &self.http_folders,
            &self.http_saved_requests,
            parent.as_deref(),
        );
        let insert_at = order
            .iter()
            .position(|entry| entry.id() == original.id)
            .map(|position| position + 1)
            .unwrap_or(order.len());
        let copy = fluxdb_core::SavedHttpRequest {
            id: http_new_id("http-saved"),
            sort_order: insert_at as i64,
            ..original
        };
        if let Err(error) = self.storage.save_http_saved_request(&copy) {
            self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
            tracing::warn!(error = %error, "复制 API 请求失败");
            return;
        }
        let copy_id = copy.id.clone();
        self.http_saved_requests.push(copy);
        order.insert(insert_at, HttpTreeEntry::Request(copy_id.clone()));
        if let Err(error) = self.http_apply_sibling_order(&order) {
            tracing::warn!(error = %error, "复制后重排 API 请求失败");
        }
        self.http_focus_folder = parent;
        self.show_message(tr("app.http.duplicated"), AppMessageKind::Info, cx);
        self.open_http_saved_request(&copy_id, window, cx);
    }

    /// 递归复制文件夹；新文件夹插到原文件夹之后，沿用原展开状态。
    fn duplicate_http_folder(&mut self, folder_id: &str, cx: &mut Context<Self>) {
        let Some(original) = http_folder_by_id(&self.http_folders, folder_id).cloned() else {
            return;
        };
        let parent = original.parent_id.clone();
        // 先收集整棵子树，避免复制过程中借用冲突。
        let mut subtree = vec![original.clone()];
        let mut index = 0;
        while index < subtree.len() {
            let current = subtree[index].id.clone();
            for child in self.http_folders.iter().filter(|folder| {
                folder.parent_id.as_deref() == Some(current.as_str())
            }) {
                subtree.push(child.clone());
            }
            index += 1;
        }
        let mut id_map = BTreeMap::new();
        for folder in &subtree {
            id_map.insert(folder.id.clone(), http_new_id("http-folder"));
        }
        let new_root = id_map
            .get(folder_id)
            .cloned()
            .unwrap_or_else(|| http_new_id("http-folder"));
        let mut new_folders = Vec::new();
        for folder in &subtree {
            let new_parent = if folder.id == *folder_id {
                parent.clone()
            } else {
                folder
                    .parent_id
                    .as_ref()
                    .and_then(|old| id_map.get(old).cloned())
            };
            new_folders.push(fluxdb_core::HttpFolder {
                id: id_map.get(&folder.id).cloned().unwrap_or_default(),
                parent_id: new_parent,
                name: folder.name.clone(),
                sort_order: folder.sort_order,
            });
        }
        let mut new_requests = Vec::new();
        for request in &self.http_saved_requests {
            let Some(folder) = request.folder_id.as_ref() else {
                continue;
            };
            let Some(new_folder) = id_map.get(folder).cloned() else {
                continue;
            };
            new_requests.push(fluxdb_core::SavedHttpRequest {
                id: http_new_id("http-saved"),
                folder_id: Some(new_folder),
                ..request.clone()
            });
        }
        for folder in &new_folders {
            if let Err(error) = self.storage.save_http_folder(folder) {
                self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
                tracing::warn!(error = %error, "复制 API 文件夹失败");
                return;
            }
        }
        for request in &new_requests {
            if let Err(error) = self.storage.save_http_saved_request(request) {
                self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
                tracing::warn!(error = %error, "复制 API 文件夹内请求失败");
                return;
            }
        }
        let mut order = http_sibling_entries(
            &self.http_folders,
            &self.http_saved_requests,
            parent.as_deref(),
        );
        let insert_at = order
            .iter()
            .position(|entry| entry.id() == original.id)
            .map(|position| position + 1)
            .unwrap_or(order.len());
        order.insert(insert_at, HttpTreeEntry::Folder(new_root.clone()));
        self.http_folders.extend(new_folders);
        self.http_saved_requests.extend(new_requests);
        if let Err(error) = self.http_apply_sibling_order(&order) {
            tracing::warn!(error = %error, "复制后重排 API 文件夹失败");
        }
        if self.http_folder_collapsed.contains(folder_id) {
            self.http_folder_collapsed.insert(new_root.clone());
        }
        if let Some(parent) = &parent {
            self.http_folder_collapsed.remove(parent);
            self.http_collections_open = true;
        }
        self.http_focus_folder = Some(new_root);
        self.show_message(tr("app.http.duplicated"), AppMessageKind::Info, cx);
        cx.notify();
    }

    /// 拖拽移动：`pos` 决定插到目标前 / 内 / 后；非法落点直接忽略。
    fn move_http_node(
        &mut self,
        drag: &DraggedHttpNode,
        target_id: &str,
        pos: HttpDropPos,
        cx: &mut Context<Self>,
    ) {
        if drag.id == target_id {
            return;
        }
        let target_folder = http_folder_by_id(&self.http_folders, target_id);
        let target_request = self
            .http_saved_requests
            .iter()
            .find(|request| request.id == target_id);
        let (target_parent, inside_ok) = match (target_folder, target_request) {
            (Some(folder), _) => (folder.parent_id.clone(), true),
            (None, Some(request)) => (request.folder_id.clone(), false),
            (None, None) => return,
        };
        let new_parent = if pos == HttpDropPos::Inside {
            if !inside_ok {
                return;
            }
            Some(target_id.to_string())
        } else {
            target_parent
        };
        if drag.kind == HttpNodeKind::Folder
            && new_parent
                .as_deref()
                .is_some_and(|parent| http_folder_in_subtree(&self.http_folders, &drag.id, parent))
        {
            return;
        }
        let old_parent = match drag.kind {
            HttpNodeKind::Folder => http_folder_by_id(&self.http_folders, &drag.id)
                .and_then(|folder| folder.parent_id.clone()),
            HttpNodeKind::Request => self
                .http_saved_requests
                .iter()
                .find(|request| request.id == drag.id)
                .and_then(|request| request.folder_id.clone()),
        };
        let mut order = http_sibling_entries(
            &self.http_folders,
            &self.http_saved_requests,
            new_parent.as_deref(),
        );
        order.retain(|entry| entry.id() != drag.id);
        let insert_at = match pos {
            HttpDropPos::Before => order
                .iter()
                .position(|entry| entry.id() == target_id)
                .unwrap_or(order.len()),
            HttpDropPos::After => order
                .iter()
                .position(|entry| entry.id() == target_id)
                .map(|position| position + 1)
                .unwrap_or(order.len()),
            HttpDropPos::Inside => order.len(),
        };
        let entry = match drag.kind {
            HttpNodeKind::Folder => HttpTreeEntry::Folder(drag.id.clone()),
            HttpNodeKind::Request => HttpTreeEntry::Request(drag.id.clone()),
        };
        order.insert(insert_at, entry);
        let saved = match drag.kind {
            HttpNodeKind::Folder => {
                let Some(folder) = self
                    .http_folders
                    .iter_mut()
                    .find(|folder| folder.id == drag.id)
                else {
                    return;
                };
                folder.parent_id = new_parent.clone();
                match self.storage.save_http_folder(folder) {
                    Ok(()) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            HttpNodeKind::Request => {
                let collection = http_folder_path(&self.http_folders, new_parent.as_deref());
                let Some(request) = self
                    .http_saved_requests
                    .iter_mut()
                    .find(|request| request.id == drag.id)
                else {
                    return;
                };
                request.folder_id = new_parent.clone();
                request.collection = collection;
                match self.storage.save_http_saved_request(request) {
                    Ok(()) => Ok(()),
                    Err(error) => Err(error),
                }
            }
        };
        if let Err(error) = saved {
            tracing::warn!(error = %error, "移动 API 节点失败");
            self.show_message(tr("app.http.move_failed"), AppMessageKind::Error, cx);
            return;
        }
        if let Err(error) = self.http_apply_sibling_order(&order) {
            tracing::warn!(error = %error, "移动后重排 API 节点失败");
        }
        if old_parent != new_parent {
            let old_order = http_sibling_entries(
                &self.http_folders,
                &self.http_saved_requests,
                old_parent.as_deref(),
            );
            if let Err(error) = self.http_apply_sibling_order(&old_order) {
                tracing::warn!(error = %error, "移动后重排原父级失败");
            }
        }
        self.http_folder_collapsed.remove(target_id);
        if let Some(parent) = &new_parent {
            self.http_folder_collapsed.remove(parent);
        }
        self.http_focus_folder = new_parent.clone();
        self.http_collections_open = true;
        self.show_message(
            if new_parent.is_some() {
                tr("app.http.moved")
            } else {
                tr("app.http.moved_root")
            },
            AppMessageKind::Info,
            cx,
        );
        cx.notify();
    }

    /// 拖到树空白处：移到集合最外层末尾。
    fn move_http_node_to_root(&mut self, drag: &DraggedHttpNode, cx: &mut Context<Self>) {
        let old_parent = match drag.kind {
            HttpNodeKind::Folder => http_folder_by_id(&self.http_folders, &drag.id)
                .and_then(|folder| folder.parent_id.clone()),
            HttpNodeKind::Request => self
                .http_saved_requests
                .iter()
                .find(|request| request.id == drag.id)
                .and_then(|request| request.folder_id.clone()),
        };
        let mut order = http_sibling_entries(&self.http_folders, &self.http_saved_requests, None);
        order.retain(|entry| entry.id() != drag.id);
        let entry = match drag.kind {
            HttpNodeKind::Folder => HttpTreeEntry::Folder(drag.id.clone()),
            HttpNodeKind::Request => HttpTreeEntry::Request(drag.id.clone()),
        };
        order.push(entry);
        let saved = match drag.kind {
            HttpNodeKind::Folder => {
                let Some(folder) = self
                    .http_folders
                    .iter_mut()
                    .find(|folder| folder.id == drag.id)
                else {
                    return;
                };
                folder.parent_id = None;
                self.storage.save_http_folder(folder)
            }
            HttpNodeKind::Request => {
                let Some(request) = self
                    .http_saved_requests
                    .iter_mut()
                    .find(|request| request.id == drag.id)
                else {
                    return;
                };
                request.folder_id = None;
                request.collection = String::new();
                self.storage.save_http_saved_request(request)
            }
        };
        if let Err(error) = saved {
            tracing::warn!(error = %error, "移动到最外层失败");
            self.show_message(tr("app.http.move_failed"), AppMessageKind::Error, cx);
            return;
        }
        if let Err(error) = self.http_apply_sibling_order(&order) {
            tracing::warn!(error = %error, "移动到最外层后重排失败");
        }
        if let Some(old_parent) = old_parent {
            let old_order = http_sibling_entries(
                &self.http_folders,
                &self.http_saved_requests,
                Some(old_parent.as_str()),
            );
            if let Err(error) = self.http_apply_sibling_order(&old_order) {
                tracing::warn!(error = %error, "移动到最外层后重排原父级失败");
            }
        }
        self.http_focus_folder = None;
        self.show_message(tr("app.http.moved_root"), AppMessageKind::Info, cx);
        cx.notify();
    }

    fn delete_http_history(&mut self, history_id: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.storage.delete_http_history(history_id) {
            self.show_message(
                tr("app.http.history_delete_failed"),
                AppMessageKind::Error,
                cx,
            );
            tracing::warn!(error = %error, "删除 HTTP 历史失败");
            return;
        }
        self.http_history.retain(|item| item.id != history_id);
        cx.notify();
    }

    /// 第一次点「清空」进入确认态，第二次点才真的清库。
    fn arm_or_clear_http_history(&mut self, cx: &mut Context<Self>) {
        if !self.http_history_clear_armed {
            self.http_history_clear_armed = true;
            cx.notify();
            return;
        }
        if let Err(error) = self.storage.clear_http_history() {
            self.show_message(
                tr("app.http.history_clear_failed"),
                AppMessageKind::Error,
                cx,
            );
            tracing::warn!(error = %error, "清空 HTTP 历史失败");
            return;
        }
        self.http_history.clear();
        self.http_history_clear_armed = false;
        self.show_message(tr("app.http.history_cleared"), AppMessageKind::Info, cx);
        cx.notify();
    }

    fn delete_http_cookie(&mut self, cookie_id: &str, cx: &mut Context<Self>) {
        if let Err(error) = self.storage.delete_http_cookie(cookie_id) {
            tracing::warn!(error = %error, "删除 HTTP Cookie 失败");
            return;
        }
        self.http_cookies.retain(|cookie| cookie.id != cookie_id);
        cx.notify();
    }

    fn http_export_requests(&mut self, cx: &mut Context<Self>) {
        // 递归导出全部文件夹路径；请求只带名称与脱敏后的头名。
        let mut folders = Vec::new();
        for folder in &self.http_folders {
            folders.push(HttpRedactedFolder {
                path: http_folder_path(&self.http_folders, Some(folder.id.as_str()))
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect(),
                order: folder.sort_order,
            });
        }
        let requests = self
            .http_saved_requests
            .iter()
            .map(|saved| HttpRedactedRequest {
                name: saved.name.clone(),
                method: saved.method.clone(),
                url: saved.url.clone(),
                host_override: saved.host_override.clone(),
                folder: http_folder_path(&self.http_folders, saved.folder_id.as_deref())
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect(),
                order: saved.sort_order,
                collection: saved.collection.clone(),
                headers: saved
                    .headers
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .filter_map(|line| line.split_once(':'))
                    .map(|(name, _)| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .collect(),
                body_redacted: !saved.body.trim().is_empty(),
            })
            .collect();
        let payload = HttpRedactedExport {
            kind: HTTP_EXPORT_KIND.to_string(),
            version: 1,
            exported_at: chrono::Utc::now().to_rfc3339(),
            folders,
            requests,
            scopes: Vec::new(),
        };
        let json = serde_json::to_string_pretty(&payload).unwrap_or_default();
        cx.write_to_clipboard(ClipboardItem::new_string(json));
        self.show_message(tr("app.http.exported"), AppMessageKind::Info, cx);
    }

    /// 导入落在新顶层文件夹下；请求头脱敏占位、正文清空，绝不覆盖已有数据。
    fn http_import_requests(&mut self, cx: &mut Context<Self>) {
        let Some(text) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| !text.trim().is_empty())
        else {
            self.show_message(tr("app.http.import_empty"), AppMessageKind::Warning, cx);
            return;
        };
        let export: HttpRedactedExport = match serde_json::from_str(&text) {
            Ok(export) => export,
            Err(_) => {
                self.show_message(tr("app.http.import_invalid"), AppMessageKind::Error, cx);
                return;
            }
        };
        if export.kind != HTTP_EXPORT_KIND || export.version != 1 {
            self.show_message(tr("app.http.import_invalid"), AppMessageKind::Error, cx);
            return;
        }
        let mut folder_paths: Vec<Vec<String>> = Vec::new();
        for folder in &export.folders {
            for end in 1..=folder.path.len() {
                folder_paths.push(folder.path[..end].to_vec());
            }
        }
        for request in &export.requests {
            for end in 1..=request.folder.len() {
                folder_paths.push(request.folder[..end].to_vec());
            }
        }
        folder_paths.sort();
        folder_paths.dedup();
        let mut top_names: Vec<String> = Vec::new();
        for path in &folder_paths {
            if let Some(name) = path.first()
                && !top_names.contains(name)
            {
                top_names.push(name.clone());
            }
        }
        if top_names.is_empty() {
            top_names.push(tr("app.http.import_untitled_folder").to_string());
        }
        let mut created_folders: Vec<fluxdb_core::HttpFolder> = Vec::new();
        let mut created_requests: Vec<fluxdb_core::SavedHttpRequest> = Vec::new();
        let mut path_ids: BTreeMap<String, String> = BTreeMap::new();
        let mut roots: BTreeMap<String, String> = BTreeMap::new();
        for top in &top_names {
            let name = self.http_unique_folder_name(top);
            let root = fluxdb_core::HttpFolder {
                id: http_new_id("http-folder"),
                parent_id: None,
                name,
                sort_order: self.http_next_sibling_order(None)
                    + created_folders
                        .iter()
                        .filter(|folder| folder.parent_id.is_none())
                        .count() as i64,
            };
            roots.insert(top.clone(), root.id.clone());
            created_folders.push(root);
        }
        for path in &folder_paths {
            let Some(top) = path.first() else {
                continue;
            };
            let Some(root_id) = roots.get(top).cloned() else {
                continue;
            };
            let mut parent = root_id;
            for end in 2..=path.len() {
                let key = path[..end].join("/");
                if let Some(existing) = path_ids.get(&key) {
                    parent = existing.clone();
                    continue;
                }
                let folder = fluxdb_core::HttpFolder {
                    id: http_new_id("http-folder"),
                    parent_id: Some(parent.clone()),
                    name: path[end - 1].clone(),
                    sort_order: created_folders
                        .iter()
                        .filter(|folder| folder.parent_id.as_deref() == Some(parent.as_str()))
                        .count() as i64,
                };
                path_ids.insert(key, folder.id.clone());
                parent = folder.id.clone();
                created_folders.push(folder);
            }
        }
        let untitled_root = roots
            .values()
            .next()
            .cloned()
            .unwrap_or_else(|| http_new_id("http-folder"));
        let mut request_orders: BTreeMap<String, i64> = BTreeMap::new();
        let mut requests = export.requests;
        requests.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.name.cmp(&b.name)));
        for request in requests {
            let folder_id = if request.folder.is_empty() {
                untitled_root.clone()
            } else {
                let key = request.folder.join("/");
                path_ids
                    .get(&key)
                    .cloned()
                    .or_else(|| {
                        request
                            .folder
                            .first()
                            .and_then(|top| roots.get(top).cloned())
                    })
                    .unwrap_or_else(|| untitled_root.clone())
            };
            let order = request_orders.entry(folder_id.clone()).or_insert(0);
            let sort_order = *order;
            *order += 1;
            created_requests.push(fluxdb_core::SavedHttpRequest {
                id: http_new_id("http-saved"),
                name: if request.name.trim().is_empty() {
                    tr("app.http.untitled_request").to_string()
                } else {
                    request.name
                },
                method: request.method,
                url: request.url,
                host_override: request.host_override,
                headers: request
                    .headers
                    .iter()
                    .map(|name| format!("# {name}: <redacted>"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                body: String::new(),
                body_kind: String::new(),
                body_language: String::new(),
                body_fields: Vec::new(),
                collection: http_folder_path(&created_folders, Some(folder_id.as_str())),
                folder_id: Some(folder_id),
                sort_order,
                environment_id: None,
                auth_kind: String::new(),
                auth_fields: BTreeMap::new(),
                transport: Default::default(),
                pre_request_scripts: Vec::new(),
                post_response_scripts: Vec::new(),
                pre_request_source: String::new(),
                post_response_source: String::new(),
            });
        }
        // 失败时补偿删除已写入的记录，避免留下半套数据。
        let rollback = || {
            for request in &created_requests {
                let _ = self.storage.delete_http_saved_request(&request.id);
            }
            for folder in &created_folders {
                let _ = self.storage.delete_http_folder(&folder.id);
            }
        };
        for folder in &created_folders {
            if let Err(error) = self.storage.save_http_folder(folder) {
                tracing::warn!(error = %error, "导入 API 文件夹失败");
                rollback();
                self.show_message(tr("app.http.import_failed"), AppMessageKind::Error, cx);
                return;
            }
        }
        for request in &created_requests {
            if let Err(error) = self.storage.save_http_saved_request(request) {
                tracing::warn!(error = %error, "导入 API 请求失败");
                rollback();
                self.show_message(tr("app.http.import_failed"), AppMessageKind::Error, cx);
                return;
            }
        }
        self.http_folders.extend(created_folders);
        self.http_saved_requests.extend(created_requests);
        self.http_collections_open = true;
        self.show_message(tr("app.http.imported"), AppMessageKind::Info, cx);
        cx.notify();
    }

    /// 导入顶层文件夹重名时追加后缀，不覆盖、不合并。
    fn http_unique_folder_name(&self, base: &str) -> String {
        let taken = |name: &str| {
            self.http_folders
                .iter()
                .any(|folder| folder.parent_id.is_none() && folder.name == name)
        };
        let base = if base.trim().is_empty() {
            tr("app.http.import_untitled_folder").to_string()
        } else {
            base.to_string()
        };
        if !taken(&base) {
            return base;
        }
        for index in 2.. {
            let candidate = tr("app.http.import_folder_suffix")
                .replace("%{n}", &index.to_string())
                .replacen("%{name}", &base, 1);
            if !taken(&candidate) {
                return candidate;
            }
        }
        base
    }

    fn clear_http_cookies(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.storage.clear_http_cookies() {
            tracing::warn!(error = %error, "清空 HTTP Cookie 失败");
            return;
        }
        self.http_cookies.clear();
        cx.notify();
    }

    /// 从历史记录打开请求：已有标签则激活，否则回填请求与响应快照。
    fn open_http_history_record(
        &mut self,
        history_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self
            .http_history
            .iter()
            .find(|item| item.id == history_id)
            .cloned()
        else {
            return;
        };
        if let Some(tab_id) = self
            .http_tab_history_id
            .iter()
            .find(|(_, id)| id.as_str() == history_id)
            .map(|(tab_id, _)| *tab_id)
        {
            self.dispatch(AppCommand::ActivateTab(tab_id), cx);
            self.show_connection_browser = true;
            cx.notify();
            return;
        }
        let event = self.dispatch(AppCommand::OpenHttpRequest, cx);
        self.apply_app_event(&event, cx);
        let AppEvent::TabOpened(tab_id) = event else {
            return;
        };
        let method = HttpMethod::parse(&record.method).unwrap_or(HttpMethod::Get);
        let update = AppCommand::UpdateHttpRequest {
            tab_id,
            method,
            url: record.url.clone(),
            headers: record.headers.clone(),
            body: record.body.clone(),
        };
        let event = self.dispatch(update, cx);
        self.apply_app_event(&event, cx);
        self.http_tab_history_id.insert(tab_id, record.id.clone());
        self.set_http_active_environment(record.environment_id.clone(), window, cx);
        let request = HttpRequestState {
            method,
            url: record.url.clone(),
            headers: record.headers.clone(),
            body: record.body.clone(),
            ..HttpRequestState::new()
        };
        let (url_input, headers_input, body_input, _) =
            self.http_request_inputs(tab_id, &request, window, cx);
        url_input.update(cx, |input, cx| {
            input.set_value(request.url.clone(), window, cx)
        });
        headers_input.update(cx, |input, cx| {
            input.set_value(request.headers.clone(), window, cx)
        });
        body_input.update(cx, |input, cx| {
            input.set_value(request.body.clone(), window, cx)
        });
        self.http_reload_header_rows(tab_id, &headers_input, window, cx);
        let outcome = if record.error.is_empty() {
            Ok(HttpResponseState {
                status: record.status,
                reason: record.reason.clone(),
                headers: record.response_headers.clone(),
                body: record.response_body.clone(),
                body_bytes: record.body_bytes,
                truncated: record.truncated,
                elapsed_ms: record.elapsed_ms,
                ..HttpResponseState::default()
            })
        } else {
            Err(fluxdb_core::UserFacingError {
                title: record.reason.clone(),
                message: record.error.clone(),
                detail: None,
                retryable: false,
            })
        };
        let event = self.dispatch(AppCommand::FinishHttpRequest { tab_id, outcome }, cx);
        self.apply_app_event(&event, cx);
        self.show_connection_browser = true;
        cx.notify();
    }

    /// 进入侧边栏内联重命名：把当前名称填入共享输入框。
    /// 进入请求编辑区顶部面包屑的请求名编辑态，并回填当前名称。
    fn begin_http_title_rename(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => request.name.clone(),
                _ => None,
            })
            .unwrap_or_default();
        self.http_title_edit = Some(tab_id);
        self.http_title_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// 提交面包屑请求名；空名对草稿表示回到未命名，对已保存请求表示放弃修改。
    fn commit_http_title_rename(&mut self, cx: &mut Context<Self>) {
        let Some(tab_id) = self.http_title_edit.take() else {
            return;
        };
        let raw = self.http_title_input.read(cx).value().trim().to_string();
        let current = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => request.name.clone(),
                _ => None,
            });
        let mut name = (!raw.is_empty()).then_some(raw);
        if let Some(saved_id) = self.http_tab_saved_id.get(&tab_id).cloned() {
            // 已保存请求必须保留名称：空输入视为取消本次修改。
            let Some(request) = self
                .http_saved_requests
                .iter_mut()
                .find(|request| request.id == saved_id)
            else {
                cx.notify();
                return;
            };
            if name.is_none() {
                name = Some(request.name.clone());
            }
            if request.name != name.clone().unwrap_or_default() {
                let previous = request.name.clone();
                request.name = name.clone().unwrap_or_default();
                if let Err(error) = self.storage.save_http_saved_request(request) {
                    request.name = previous;
                    self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
                    tracing::warn!(error = %error, "重命名 API 请求失败");
                    cx.notify();
                    return;
                }
            }
        }
        if name != current {
            let event = self.dispatch(
                AppCommand::SetHttpRequestName {
                    tab_id,
                    name: name.clone(),
                },
                cx,
            );
            self.apply_app_event(&event, cx);
        }
        cx.notify();
    }

    fn begin_http_rename(
        &mut self,
        id: String,
        kind: HttpNodeKind,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.http_sidebar_filter.read(cx).value().trim().is_empty() {
            self.http_sidebar_filter.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        self.http_rename_target = Some(HttpRenameTarget { id, kind });
        self.http_saved_rename_input.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn cancel_http_rename(&mut self, cx: &mut Context<Self>) {
        self.http_rename_target = None;
        cx.notify();
    }

    /// 提交重命名；空名视为取消，不改原名称。
    fn commit_http_rename(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.http_rename_target.clone() else {
            return;
        };
        let name = self
            .http_saved_rename_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if name.is_empty() {
            self.http_rename_target = None;
            cx.notify();
            return;
        }
        match target.kind {
            HttpNodeKind::Folder => {
                let Some(folder) = self
                    .http_folders
                    .iter_mut()
                    .find(|folder| folder.id == target.id)
                else {
                    self.http_rename_target = None;
                    return;
                };
                folder.name = name.clone();
                if let Err(error) = self.storage.save_http_folder(folder) {
                    self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
                    tracing::warn!(error = %error, "重命名 API 文件夹失败");
                    return;
                }
            }
            HttpNodeKind::Request => {
                let Some(request) = self
                    .http_saved_requests
                    .iter_mut()
                    .find(|request| request.id == target.id)
                else {
                    self.http_rename_target = None;
                    return;
                };
                request.name = name.clone();
                if let Err(error) = self.storage.save_http_saved_request(request) {
                    self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
                    tracing::warn!(error = %error, "重命名 API 请求失败");
                    return;
                }
                if let Some(tab_id) = self
                    .http_tab_saved_id
                    .iter()
                    .find(|(_, id)| id.as_str() == target.id)
                    .map(|(tab_id, _)| *tab_id)
                {
                    let event = self.dispatch(
                        AppCommand::SetHttpRequestName {
                            tab_id,
                            name: Some(name),
                        },
                        cx,
                    );
                    self.apply_app_event(&event, cx);
                }
            }
        }
        self.http_rename_target = None;
        cx.notify();
    }

    fn cancel_http_request(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if self.http_send_tasks.remove(&tab_id).is_none() {
            return;
        }
        self.http_cancelled_requests.insert(tab_id);
        self.http_pending_history.remove(&tab_id);
        let outcome = Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Cancelled,
            tr("app.http.cancelled"),
        )
        .into());
        let event = self.dispatch(AppCommand::FinishHttpRequest { tab_id, outcome }, cx);
        self.apply_app_event(&event, cx);
        self.show_message(tr("app.http.cancelled"), AppMessageKind::Info, cx);
        cx.notify();
    }

    /// 解析本次发送目标：返回（草稿 URL、Host override、最终完整 URL）。
    ///
    /// 完整 URL / 模板 URL 原样使用；接口路径与 Host 拼接。Host 为空时提示并返回 None。
    fn http_resolve_request_target(
        &mut self,
        tab_id: TabId,
        url: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(String, Option<String>, String)> {
        let raw = url.read(cx).value().to_string();
        if http_url_is_absolute(&raw) {
            return Some((raw.clone(), None, raw));
        }
        let request = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.clone()),
                _ => None,
            })
            .unwrap_or_else(HttpRequestState::new);
        let host_input = self.http_host_input(tab_id, &request, window, cx);
        let host = host_input.read(cx).value().trim().to_string();
        if host.is_empty() {
            self.show_message(tr("app.http.host_missing"), AppMessageKind::Warning, cx);
            return None;
        }
        let env_base = self.http_env_base_url(self.http_active_environment.as_deref());
        let host_override = if host == env_base {
            None
        } else {
            Some(host.clone())
        };
        Some((raw.clone(), host_override, http_join_host_path(&host, &raw)))
    }

    /// 读取标签页当前的传输设置；标签不存在时用默认值。
    fn http_request_transport(&self, tab_id: TabId) -> fluxdb_core::HttpTransportSettings {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some(request.transport),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// 修改当前标签页的传输设置并写回控制器状态。
    fn http_set_transport(
        &mut self,
        tab_id: TabId,
        update: impl FnOnce(&mut fluxdb_core::HttpTransportSettings),
        cx: &mut Context<Self>,
    ) {
        let mut transport = self.http_request_transport(tab_id);
        update(&mut transport);
        let event = self.dispatch(
            AppCommand::SetHttpTransportSettings { tab_id, transport },
            cx,
        );
        self.apply_app_event(&event, cx);
    }

    /// Settings 分区的超时输入框：输入秒数，失焦/回车时写入传输设置。
    fn http_transport_timeout_input(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let seconds = (self.http_request_transport(tab_id).timeout_ms / 1000).to_string();
        let input = self
            .http_transport_timeout_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .submit_on_enter(true)
                        .placeholder("60")
                        .default_value(seconds)
                })
            })
            .clone();
        if !self
            .http_transport_timeout_subscriptions
            .contains_key(&tab_id)
        {
            let subscription = cx.subscribe_in(
                &input,
                window,
                move |this: &mut NavicatMain, input, event: &InputEvent, window, cx| {
                    if !matches!(
                        event,
                        InputEvent::Change | InputEvent::PressEnter { .. } | InputEvent::Blur
                    ) {
                        return;
                    }
                    let Ok(seconds) = input.read(cx).value().trim().parse::<u64>() else {
                        return;
                    };
                    let seconds = seconds.min(86_400);
                    this.http_set_transport(
                        tab_id,
                        move |transport| transport.timeout_ms = seconds * 1000,
                        cx,
                    );
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        input.update(cx, |input, cx| input.focus(window, cx));
                    }
                },
            );
            self.http_transport_timeout_subscriptions
                .insert(tab_id, subscription);
        }
        input
    }

    fn send_http_request(
        &mut self,
        tab_id: TabId,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        body: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_cancelled_requests.remove(&tab_id);
        // 参数表格没有显式「应用」按钮：发送时始终以表格为准重建查询串。
        self.http_apply_params(tab_id, url, window, cx);
        let Some((draft_url, host_override, target_url)) =
            self.http_resolve_request_target(tab_id, url, window, cx)
        else {
            return;
        };
        let (_url, mut headers, body_text) = self.http_draft(tab_id, url, headers, body, cx);
        let url = target_url;
        let (method, transport) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some((request.method, request.transport)),
                _ => None,
            })
            .unwrap_or((
                HttpMethod::Get,
                fluxdb_core::HttpTransportSettings::default(),
            ));
        // 请求体类型决定真正上线的正文与 Content-Type；GET/HEAD 等不发送正文。
        let body_kind = *self.http_body_kinds.entry(tab_id).or_default();
        let body_language = *self.http_body_languages.entry(tab_id).or_default();
        let body_fields = self.http_body_field_values(tab_id, cx);
        let (body, content_type) =
            http_body_payload(body_kind, body_language, &body_text, &body_fields);
        if let Some(content_type) = content_type
            && matches!(
                method,
                HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch
            )
            && !headers.lines().any(|line| {
                line.split_once(':')
                    .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("content-type"))
            })
        {
            headers = if headers.trim().is_empty() {
                format!("Content-Type: {content_type}")
            } else {
                format!("{headers}\nContent-Type: {content_type}")
            };
        }
        let event = self.dispatch(
            AppCommand::UpdateHttpRequest {
                tab_id,
                method,
                url: draft_url,
                headers: headers.clone(),
                body: body.clone(),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        let event = self.dispatch(
            AppCommand::SetHttpRequestHost {
                tab_id,
                host_override,
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        // 预请求脚本：模板替换后运行，脚本看到真实值（加密正文时不能把 `{{var}}` 一起加密）。
        // 后台线程执行：超时上限 2s 时不再卡住 UI。
        let mut pre_sources: Vec<String> = Vec::new();
        // 内联脚本先执行，脚本库条目按选择顺序跟在后面。
        let inline_source = self.http_script_source(tab_id, false, cx);
        if !inline_source.trim().is_empty() {
            pre_sources.push(inline_source);
        }
        pre_sources.extend(
            self.http_script_selections(tab_id, false)
                .iter()
                .filter(|selection| selection.enabled)
                .filter_map(|selection| {
                    self.http_scripts
                        .iter()
                        .find(|script| script.id == selection.script_id)
                        .map(|script| script.source.clone())
                }),
        );
        let (url, headers, body, vars) = self.resolve_http_env_for_send(
            tab_id,
            &url,
            &headers,
            &body,
            &std::collections::BTreeMap::new(),
        );
        let before_headers = parse_http_header_lines(&headers);
        let script_input = fluxdb_http_script::ScriptInput {
            method: method.as_str().to_string(),
            url: url.clone(),
            body: body.clone(),
            headers: before_headers.clone(),
            variables: vars.clone(),
            response: None,
        };
        if pre_sources.is_empty() {
            self.http_send_prepared(
                tab_id,
                method,
                url,
                headers,
                body,
                vars,
                std::collections::BTreeMap::new(),
                transport,
                cx,
            );
            return;
        }
        let libraries = self.http_script_libraries();
        let script_http = http_script_http_executor(transport);
        let task = self.spawn_background_task(
            move || {
                fluxdb_http_script::run_scripts_with_libraries_and_http(
                    &pre_sources,
                    &script_input,
                    &libraries,
                    Some(script_http),
                )
            },
            move |this, result, cx| match result {
                Ok(output) => {
                    let headers = apply_http_js_headers(&headers, &before_headers, &output.headers);
                    let mut script_vars = std::collections::BTreeMap::new();
                    for (name, value) in &output.variables {
                        if vars.get(name) != Some(value) {
                            script_vars.insert(name.clone(), value.clone());
                        }
                    }
                    // 脚本只改本次发送，不覆盖编辑框里的原始 URL / 方法。
                    let method = HttpMethod::parse(&output.method).unwrap_or(method);
                    let url = if output.url.trim().is_empty() {
                        url
                    } else {
                        output.url
                    };
                    this.http_send_prepared(
                        tab_id,
                        method,
                        url,
                        headers,
                        output.body,
                        vars,
                        script_vars,
                        transport,
                        cx,
                    );
                }
                Err(error) => {
                    this.show_message(
                        tr("app.http.scripts_error").replace("%{message}", error.message()),
                        AppMessageKind::Error,
                        cx,
                    );
                }
            },
            cx,
        );
        self.http_send_tasks.insert(tab_id, task);
        cx.notify();
    }

    /// 预请求脚本执行完毕、真正发请求前：合并脚本变量、Cookie 与全局参数，
    /// 写历史记录并启动后台网络任务。
    #[allow(clippy::too_many_arguments)]
    fn http_send_prepared(
        &mut self,
        tab_id: TabId,
        method: HttpMethod,
        url: String,
        mut headers: String,
        body: String,
        mut vars: std::collections::BTreeMap<String, String>,
        script_vars: std::collections::BTreeMap<String, String>,
        transport: fluxdb_core::HttpTransportSettings,
        cx: &mut Context<Self>,
    ) {
        if !script_vars.is_empty() {
            vars.extend(script_vars.clone());
            // 预请求脚本新写入的变量留给后置脚本与后续请求。
            self.http_script_variables
                .entry(tab_id)
                .or_default()
                .extend(script_vars);
        }
        let cookie_disabled = self
            .http_auto_header_disabled
            .get(&tab_id)
            .is_some_and(|set| set.iter().any(|name| name.eq_ignore_ascii_case("Cookie")));
        let cookie_header = if cookie_disabled || !transport.use_cookie_jar {
            String::new()
        } else {
            crate::http_cookie_header(&url, &self.http_cookies)
        };
        let has_cookie_header = headers.lines().any(|line| {
            line.trim_start()
                .to_ascii_lowercase()
                .starts_with("cookie:")
        });
        if !cookie_header.is_empty() && !has_cookie_header {
            headers = if headers.trim().is_empty() {
                format!("Cookie: {cookie_header}")
            } else {
                format!("{headers}\nCookie: {cookie_header}")
            };
        }
        // 全局参数也支持 `{{变量}}`，与 URL / 请求头 / 请求体同一套变量表。
        let global_params = resolve_http_global_params(&self.http_global_params, &vars);
        // 全局参数最后合并：请求里已有的同名项优先。
        let (url, headers, body) =
            fluxdb_app::apply_http_global_params(&url, &headers, &body, &global_params);
        let history_record = fluxdb_core::HttpHistoryRecord {
            id: http_history_id(),
            created_at_ms: http_now_ms(),
            method: method.as_str().to_string(),
            url: url.clone(),
            headers: headers.clone(),
            body: body.clone(),
            environment_id: self.http_active_environment.clone(),
            collection: String::new(),
            status: 0,
            reason: String::new(),
            response_headers: Vec::new(),
            response_body: String::new(),
            body_bytes: 0,
            truncated: false,
            elapsed_ms: 0,
            error: String::new(),
        };
        self.http_pending_history.insert(tab_id, history_record);
        let _ = self.dispatch(AppCommand::BeginHttpRequest { tab_id }, cx);
        let task = self.spawn_controller_command(
            AppCommand::SendHttpRequest {
                tab_id,
                method,
                url,
                headers,
                body,
                user_agent: HTTP_USER_AGENT.to_string(),
                disabled_auto_headers: self
                    .http_auto_header_disabled
                    .get(&tab_id)
                    .map(|set| set.iter().cloned().collect())
                    .unwrap_or_default(),
                auth: Some(self.http_auth_config(tab_id, cx)),
                transport,
            },
            move |this, event, cx| {
                if this.http_cancelled_requests.remove(&tab_id) {
                    return;
                }
                this.apply_app_event(&event, cx);
            },
            cx,
        );
        // 保存任务句柄：替换旧任务会取消上一次发送，同时避免任务被立即 drop。
        self.http_send_tasks.insert(tab_id, task);
        cx.notify();
    }
}

/// 把 raw JSON 正文的 serde_json 解析错误写成编辑器诊断：
/// 出错位置显示红色波浪线，悬停给出错误信息；合法或非 JSON 时清空。
fn http_apply_body_diagnostics(
    editor: &mut EditorState,
    is_json: bool,
    cx: &mut Context<EditorState>,
) {
    let text = editor.text().clone();
    let value = editor.value();
    let error = if is_json && !value.trim().is_empty() {
        serde_json::from_str::<serde_json::Value>(value.as_ref()).err()
    } else {
        None
    };
    let Some(set) = editor.diagnostics_mut() else {
        return;
    };
    set.reset(&text);
    if let Some(error) = error {
        // serde_json 的 line/column 从 1 开始，编辑器诊断从 0 开始。
        let line = error.line().saturating_sub(1) as u32;
        let column = error.column().saturating_sub(1) as u32;
        set.push(
            Diagnostic::new(
                Position::new(line, column)..Position::new(line, column + 1),
                error.to_string(),
            )
            .with_severity(DiagnosticSeverity::Error)
            .with_source("json"),
        );
    }
    cx.notify();
}

#[cfg(test)]
mod http_response_body_format_tests {
    use super::*;

    fn headers(content_type: &str) -> Vec<(String, String)> {
        vec![("Content-Type".into(), content_type.into())]
    }

    #[test]
    fn detect_prefers_content_type_then_body() {
        assert_eq!(
            HttpResponseBodyFormat::detect(&headers("application/json"), "not json"),
            HttpResponseBodyFormat::Json
        );
        assert_eq!(
            HttpResponseBodyFormat::detect(&headers("text/html; charset=utf-8"), ""),
            HttpResponseBodyFormat::Html
        );
        assert_eq!(
            HttpResponseBodyFormat::detect(&[], "{\"a\":1}"),
            HttpResponseBodyFormat::Json
        );
        assert_eq!(
            HttpResponseBodyFormat::detect(&[], "<!DOCTYPE html><html></html>"),
            HttpResponseBodyFormat::Html
        );
        assert_eq!(
            HttpResponseBodyFormat::detect(&[], "<root/>"),
            HttpResponseBodyFormat::Xml
        );
        assert_eq!(
            HttpResponseBodyFormat::detect(&[], "plain text"),
            HttpResponseBodyFormat::Raw
        );
    }

    #[test]
    fn formats_size_and_elapsed_labels() {
        assert_eq!(http_size_label(651), "651 B");
        assert_eq!(http_size_label(1290), "1.26 KB");
        assert_eq!(http_size_label(2 * 1024 * 1024), "2.00 MB");
        assert_eq!(http_size_label(3 * 1024 * 1024 * 1024), "3.00 GB");
        assert_eq!(http_elapsed_label(3221), "3.22 s");
        assert_eq!(http_elapsed_label(322), "322 ms");
    }

    #[test]
    fn renders_json_hex_and_base64() {
        assert_eq!(
            http_response_body_text(HttpResponseBodyFormat::Json, "{\"a\":1}"),
            "{\n  \"a\": 1\n}"
        );
        // 解析失败时原样返回，不吞掉内容。
        assert_eq!(
            http_response_body_text(HttpResponseBodyFormat::Json, "oops"),
            "oops"
        );
        assert_eq!(
            http_response_body_text(HttpResponseBodyFormat::Base64, "abc"),
            "YWJj"
        );
        let hex = http_response_body_text(HttpResponseBodyFormat::Hex, "abc");
        assert!(hex.starts_with("00000000  61 62 63"), "{hex}");
        assert!(hex.ends_with("|abc|\n"), "{hex}");
    }
}

#[cfg(test)]
mod http_response_cookie_row_tests {
    use super::*;

    #[test]
    fn parses_set_cookie_attributes() {
        let headers = vec![(
            "Set-Cookie".to_string(),
            "sid=abc; Path=/app; Domain=.example.com; HttpOnly; Secure; Max-Age=60".to_string(),
        )];
        let rows = http_response_cookie_rows("https://api.example.com/a/b", &headers);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.name, "sid");
        assert_eq!(row.value, "abc");
        assert_eq!(row.domain, "example.com");
        assert_eq!(row.path, "/app");
        assert_eq!(row.expires, "Max-Age 60");
        assert!(row.http_only);
        assert!(row.secure);
    }

    #[test]
    fn defaults_domain_and_path_from_request_url() {
        let headers = vec![("set-cookie".to_string(), "plain=1".to_string())];
        let rows = http_response_cookie_rows("https://api.example.com/a/b", &headers);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].domain, "api.example.com");
        assert_eq!(rows[0].path, "/a");
        assert_eq!(rows[0].expires, "");
        assert!(!rows[0].http_only);
        assert!(!rows[0].secure);
    }
}
