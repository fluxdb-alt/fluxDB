// HTTP / API 请求工作台 UI。
//
// 输入控件按标签页惰性创建：URL 单行输入、请求头 / 请求体多行文本。
// 点击「发送」时从控件读当前值，先同步置 loading，再在后台线程执行真实请求；
// 响应通过 AppEvent 回到主线程写进标签页状态。

/// API 请求的 User-Agent；与「自动生成的请求头」展示保持一致。
pub(crate) const HTTP_USER_AGENT: &str = concat!("FluxDB/", env!("CARGO_PKG_VERSION"));

/// 发送前的模板替换结果：URL、请求头、正文，以及本次使用的变量表。
/// 路径变量缺失时返回缺失名单，调用方提示后不发送。
type ResolvedHttpSend = (
    String,
    String,
    String,
    std::collections::BTreeMap<String, String>,
);
type ResolvedHttpSendResult = Result<ResolvedHttpSend, Vec<String>>;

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
/// 文件选择的目标：表单行或整个二进制正文。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HttpFileTarget {
    BodyField(usize),
    BinaryBody,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpBodyKind {
    None,
    #[default]
    Raw,
    Urlencoded,
    FormData,
    /// 整个文件作为请求体，`body` 保存本地路径。
    Binary,
}

impl HttpBodyKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Raw => "raw",
            Self::Urlencoded => "urlencoded",
            Self::FormData => "form_data",
            Self::Binary => "binary",
        }
    }

    /// 旧数据没有 `body_kind`，空串按 `raw` 处理。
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

/// 单个上传文件的上限：避免一次请求把整机内存打满；超出时给出明确错误。
const HTTP_UPLOAD_FILE_LIMIT: u64 = 64 * 1024 * 1024;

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
        HttpBodyKind::Binary => {
            // 正文保存本地路径而不是文件内容；发送时再读取字节。
            if body.trim().is_empty() {
                (String::new(), None)
            } else {
                (
                    body.to_string(),
                    Some(http_binary_content_type(body).to_string()),
                )
            }
        }
        HttpBodyKind::FormData => {
            if fields.is_empty() {
                return (String::new(), None);
            }
            let boundary = http_multipart_boundary();
            let mut body = String::new();
            for (name, value) in fields {
                body.push_str(&format!("--{boundary}\r\n"));
                body.push_str(&http_multipart_disposition(name, None, None));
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

fn http_multipart_boundary() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("----FluxDBBoundary{nanos:016x}")
}

fn http_multipart_disposition(
    name: &str,
    file_name: Option<&str>,
    content_type: Option<&str>,
) -> String {
    let name = name.replace('\\', "\\\\").replace('"', "\\\"");
    match file_name {
        Some(file_name) => {
            let file_name = file_name.replace('\\', "\\\\").replace('"', "\\\"");
            // 文件段默认二进制流；用户可为每个字段填写更精确的 MIME。
            let content_type = content_type
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("application/octet-stream");
            format!(
                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\r\nContent-Type: {content_type}\r\n\r\n"
            )
        }
        None => format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n"),
    }
}

/// 二进制 body 的 Content-Type：只按常见扩展名给默认值，用户可写请求头覆盖。
fn http_binary_content_type(path: &str) -> &'static str {
    match std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("txt") | Some("log") => "text/plain",
        Some("csv") => "text/csv",
        Some("html") | Some("htm") => "text/html",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// 读取上传文件并限制大小；路径和内容都不写日志，避免泄露本地信息。
fn http_read_upload_file(path_text: &str) -> Result<Vec<u8>, String> {
    let path = std::path::Path::new(path_text);
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    if size > HTTP_UPLOAD_FILE_LIMIT {
        return Err(tr("app.http.file_too_large")
            .replace("%{path}", path_text)
            .replace("%{limit}", &(HTTP_UPLOAD_FILE_LIMIT / 1024 / 1024).to_string()));
    }
    let bytes = std::fs::read(path).map_err(|error| {
        tracing::warn!(error = %error, path = %path_text, "读取 HTTP 上传文件失败");
        tr("app.http.file_read_failed").replace("%{path}", path_text)
    })?;
    if bytes.len() as u64 > HTTP_UPLOAD_FILE_LIMIT {
        return Err(tr("app.http.file_too_large")
            .replace("%{path}", path_text)
            .replace("%{limit}", &(HTTP_UPLOAD_FILE_LIMIT / 1024 / 1024).to_string()));
    }
    Ok(bytes)
}

/// 发送用正文：multipart 含文件时读取文件字节；其余类型沿用文本序列化。
///
/// 脚本与历史只保存文本预览，文件内容不进入 `SavedHttpRequest` / 历史记录。
fn http_body_wire_payload(
    kind: HttpBodyKind,
    language: HttpRawLanguage,
    body: &str,
    fields: &[fluxdb_core::HttpBodyField],
    boundary: Option<&str>,
) -> Result<(Vec<u8>, Option<String>), String> {
    if kind == HttpBodyKind::Binary {
        let path_text = body.trim();
        if path_text.is_empty() {
            return Ok((Vec::new(), None));
        }
        let bytes = http_read_upload_file(path_text)?;
        return Ok((bytes, Some(http_binary_content_type(path_text).to_string())));
    }
    let text_fields = fields
        .iter()
        .map(|field| (field.name.clone(), field.value.clone()))
        .collect::<Vec<_>>();
    if kind != HttpBodyKind::FormData || !fields.iter().any(|field| field.is_file) {
        let (body, content_type) = http_body_payload(kind, language, body, &text_fields);
        return Ok((body.into_bytes(), content_type));
    }
    if fields.is_empty() {
        return Ok((Vec::new(), None));
    }
    let boundary = boundary
        .map(str::to_string)
        .unwrap_or_else(http_multipart_boundary);
    let mut payload = Vec::new();
    for field in fields {
        payload.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        if field.is_file {
            let path = std::path::Path::new(&field.value);
            let file_name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| field.name.clone());
            let bytes = http_read_upload_file(&field.value)?;
            payload.extend_from_slice(
                http_multipart_disposition(&field.name, Some(&file_name), None).as_bytes(),
            );
            payload.extend_from_slice(&bytes);
        } else {
            payload.extend_from_slice(
                http_multipart_disposition(&field.name, None, None).as_bytes(),
            );
            payload.extend_from_slice(field.value.as_bytes());
        }
        payload.extend_from_slice(b"\r\n");
    }
    payload.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Ok((
        payload,
        Some(format!("multipart/form-data; boundary={boundary}")),
    ))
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

/// Settings 分区里的传输设置文本项。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum HttpTransportText {
    ProxyUrl,
    ClientCert,
    ClientKey,
}

/// 文件夹共享配置编辑态；鉴权字段用临时输入框，保存后只保留密文记录。
/// Cookie 编辑草稿；值可能含凭据，不派生 Debug。
#[derive(Clone)]
struct HttpCookieDraft {
    /// 编辑已有 Cookie 时保存原 id；新增为 `None`。
    editing_id: Option<String>,
    expires_at_ms: u64,
    secure: bool,
    domain: Entity<InputState>,
    path: Entity<InputState>,
    name: Entity<InputState>,
    value: Entity<InputState>,
}

/// 文件夹设置的分区；只控制弹框内显示哪一块，不改变保存格式。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpFolderSettingsTab {
    #[default]
    Headers,
    Variables,
    Auth,
    Scripts,
}

impl HttpFolderSettingsTab {
    fn as_str(self) -> &'static str {
        match self {
            Self::Headers => "headers",
            Self::Variables => "variables",
            Self::Auth => "auth",
            Self::Scripts => "scripts",
        }
    }
}

/// 表格编辑行；保存时序列化回原有文本格式。
#[derive(Clone)]
struct HttpFolderSettingsRow {
    enabled: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
}

#[derive(Clone)]
struct HttpFolderSettingsDraft {
    folder_id: String,
    active_tab: HttpFolderSettingsTab,
    headers: Entity<TextareaState>,
    variables: Entity<TextareaState>,
    header_rows: Vec<HttpFolderSettingsRow>,
    variable_rows: Vec<HttpFolderSettingsRow>,
    /// 批量编辑态直接编辑原始文本；切回表格时重新解析。
    headers_raw: bool,
    variables_raw: bool,
    pre_source: Entity<TextareaState>,
    post_source: Entity<TextareaState>,
    /// 脚本分区当前显示响应后脚本；默认请求前。
    script_post: bool,
    auth_kind: HttpAuthKind,
    auth_fields: BTreeMap<HttpAuthField, Entity<TextareaState>>,
}

/// 导出格式；决定生成的文档类型与默认扩展名。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpExportFormat {
    #[default]
    OpenApi31,
    OpenApi30,
    Swagger2,
    Postman,
    Html,
}

impl HttpExportFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::OpenApi31 => "openapi-3.1",
            Self::OpenApi30 => "openapi-3.0",
            Self::Swagger2 => "swagger-2.0",
            Self::Postman => "postman",
            Self::Html => "html",
        }
    }

    /// OpenAPI / Swagger 可选 JSON 或 YAML；Postman 固定 JSON，HTML 固定 HTML。
    fn supports_file_format(self) -> bool {
        matches!(self, Self::OpenApi31 | Self::OpenApi30 | Self::Swagger2)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpExportFileFormat {
    #[default]
    Json,
    Yaml,
}

/// 导出弹框的临时状态；关闭即丢弃，不影响已保存请求。
#[derive(Clone)]
struct HttpExportDraft {
    format: HttpExportFormat,
    file_format: HttpExportFileFormat,
    /// 从文件夹菜单导出时的文件夹 id；决定默认选中范围与文档标题。
    folder: Option<String>,
    /// 勾选的请求 id；文件夹勾选会展开成其下全部请求。
    selected: BTreeSet<String>,
    /// 树里展开的文件夹 id。
    expanded: BTreeSet<String>,
    dropdown_open: bool,
    search: Entity<InputState>,
}

/// 导入文件类型；仅用于界面选择与文件提示，解析仍按内容自动识别。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpImportFormat {
    #[default]
    OpenApi,
    Swagger,
    Postman,
    Curl,
    Har,
    YApi,
    Custom,
}

impl HttpImportFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::OpenApi => "openapi",
            Self::Swagger => "swagger",
            Self::Postman => "postman",
            Self::Curl => "curl",
            Self::Har => "har",
            Self::YApi => "yapi",
            Self::Custom => "custom",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::OpenApi => "OpenAPI",
            Self::Swagger => "Swagger",
            Self::Postman => "Postman",
            Self::Curl => "cURL",
            Self::Har => "HAR",
            Self::YApi => "YApi",
            Self::Custom => "Custom",
        }
    }

    fn icon(self) -> (AppIcon, gpui::Rgba) {
        match self {
            Self::OpenApi => (AppIcon::OpenApi, rgb(0x6ba539)),
            Self::Swagger => (AppIcon::Swagger, rgb(0x79b52b)),
            Self::Postman => (AppIcon::Postman, rgb(0xff6c37)),
            Self::Curl => (AppIcon::Link, rgb(0x2f6feb)),
            Self::Har => (AppIcon::FileSearch, rgb(0x8b5cf6)),
            Self::YApi => (AppIcon::Globe, rgb(0x0ea5e9)),
            Self::Custom => (AppIcon::FileSql, rgb(0xf59e0b)),
        }
    }

    /// 文件来源支持的后缀提示；cURL 没有文件输入。
    fn extensions(self) -> &'static str {
        match self {
            Self::OpenApi => ".json .yaml .yml",
            Self::Swagger => ".json .yaml",
            Self::Postman | Self::YApi => ".json",
            Self::Har => ".har",
            Self::Curl => "",
            Self::Custom => "",
        }
    }
}

/// 自定义导入脚本来源：本地文件或脚本库中的导入脚本。
#[derive(Clone)]
enum HttpImportScriptSource {
    File(std::path::PathBuf),
    Library { id: String },
}

/// 后台任务实际使用的脚本内容；库脚本在进入后台前已取出，避免跨线程访问 UI 状态。
enum HttpImportScriptPayload {
    File(std::path::PathBuf),
    Source(String),
}

/// 自定义导入的数据来源：本地文件，或执行一条已保存请求后取响应正文。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpImportDataSource {
    #[default]
    File,
    Request,
}

/// 导入落库时的目录策略；与具体格式无关，统一在写入前应用。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpImportFolderStrategy {
    /// 跟随文档结构：OpenAPI 按 tags，Postman 按原生文件夹。
    #[default]
    Document,
    /// 在目标文件夹下新建一层，忽略文档子目录。
    NewFolder,
    /// 不建目录，请求直接落到当前目标文件夹。
    CurrentFolder,
}

fn http_import_source_key(source: HttpImportDataSource) -> &'static str {
    match source {
        HttpImportDataSource::File => "file",
        HttpImportDataSource::Request => "request",
    }
}

fn http_import_folder_strategy_key(strategy: HttpImportFolderStrategy) -> &'static str {
    match strategy {
        HttpImportFolderStrategy::Document => "document",
        HttpImportFolderStrategy::NewFolder => "new",
        HttpImportFolderStrategy::CurrentFolder => "current",
    }
}

/// 导入落库位置；后台任务只携带这份快照，不读 UI 状态。
#[derive(Clone, Debug)]
struct HttpImportPlacement {
    target_folder: Option<String>,
    strategy: HttpImportFolderStrategy,
    new_folder: Option<String>,
}

/// 「本次执行参数」的两个面板；Body 仅对 raw JSON 请求显示。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum HttpImportParamsTab {
    #[default]
    Variables,
    Body,
}

/// 自动识别变量的来源，仅用于界面标签。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HttpImportVarSource {
    Url,
    Header,
    Body,
    Custom,
}

/// 一条本次执行变量。自动识别行的名字固定；自定义行名字从输入框读取。
#[derive(Clone)]
struct HttpImportVarRow {
    name: Option<String>,
    name_input: Option<Entity<InputState>>,
    value_input: Entity<InputState>,
    source: HttpImportVarSource,
}

impl HttpImportVarRow {
    fn name(&self, cx: &gpui::App) -> String {
        self.name
            .clone()
            .or_else(|| {
                self.name_input
                    .as_ref()
                    .map(|input| input.read(cx).value().trim().to_string())
            })
            .unwrap_or_default()
    }

    fn value(&self, cx: &gpui::App) -> String {
        self.value_input.read(cx).value().to_string()
    }
}

/// 自动识别出的变量名及来源。
struct HttpImportParamSpec {
    name: String,
    source: HttpImportVarSource,
}

/// 本次执行请求的覆盖值；不落库，只随这一次后台任务流转。
#[derive(Clone, Default)]
struct HttpImportOverrides {
    vars: Vec<(String, String)>,
    body_override: String,
}

fn http_import_request_has_json_body(request: &fluxdb_core::SavedHttpRequest) -> bool {
    HttpBodyKind::parse(&request.body_kind) == HttpBodyKind::Raw
        && HttpRawLanguage::parse(&request.body_language) == HttpRawLanguage::Json
}

fn http_import_body_override_error(error: fluxdb_app::HttpJsonBodyMergeError) -> String {
    use fluxdb_app::HttpJsonBodyMergeError;
    match error {
        HttpJsonBodyMergeError::BaseInvalid(detail) => {
            tr("app.http.import_body_base_invalid").replace("%{error}", &detail)
        }
        HttpJsonBodyMergeError::OverrideInvalid(detail) => {
            tr("app.http.import_body_invalid").replace("%{error}", &detail)
        }
        HttpJsonBodyMergeError::OverrideNotObject => {
            tr("app.http.import_body_not_object").to_string()
        }
        HttpJsonBodyMergeError::Serialize(detail) => {
            tr("app.http.import_body_serialize_failed").replace("%{error}", &detail)
        }
    }
}

/// 导入弹框的临时状态；关闭即丢弃。
#[derive(Clone)]
struct HttpImportDraft {
    format: HttpImportFormat,
    /// 从文件夹菜单打开时的目标文件夹。
    folder: Option<String>,
    /// 导入目录策略；默认跟随文档结构。
    folder_strategy: HttpImportFolderStrategy,
    /// 「新建文件夹」策略下的文件夹名。
    folder_name: Entity<InputState>,
    file: Option<std::path::PathBuf>,
    /// cURL 直接粘贴的文本；不落盘，与其他格式的文件导入互斥。
    curl_text: Entity<TextareaState>,
    /// 自定义导入的 JS 转换脚本。
    script: Option<HttpImportScriptSource>,
    data_source: HttpImportDataSource,
    /// 「已有请求」选中的已保存请求 id。
    request_id: Option<String>,
    /// 请求选择浮层锚点；`None` 表示收起。
    request_picker_anchor: Option<Point<Pixels>>,
    /// 请求搜索框；打开导入弹框时创建。
    request_search: Entity<InputState>,
    /// 目标文件夹选择浮层锚点；`None` 表示收起。
    folder_picker_anchor: Option<Point<Pixels>>,
    /// 目标文件夹搜索框；打开导入弹框时创建。
    folder_search: Entity<InputState>,
    /// OpenAPI 选中的 servers 下标；切换文件时归零。
    server_index: usize,
    /// HAR 过滤选项；默认只导入 XHR/Fetch 并跳过静态资源。
    har_only_xhr: bool,
    har_skip_static: bool,
    /// 是否展开导入预览树。
    preview_open: bool,
    /// 非 GET/HEAD 请求需要再点一次确认，避免误触产生副作用。
    confirm_run: bool,
    /// 当前显示「变量」还是「Body 覆盖」。
    params_tab: HttpImportParamsTab,
    /// 自动识别 + 手动添加的本次变量行。
    param_rows: Vec<HttpImportVarRow>,
    /// raw JSON 的本次覆盖；选中请求时填入真实正文。
    body_override: Entity<TextareaState>,
    /// 预填的真实正文；文本未变化时忽略覆盖，避免无谓校验和重写。
    body_override_initial: String,
    /// Body 覆盖语法错误；修改后清空。
    body_override_error: Option<String>,
}

/// 当前导入来源的解析预览；错误只用于界面提示，不保存原始文本。
#[derive(Clone)]
struct HttpImportPreviewState {
    bundle: Result<fluxdb_app::HttpImportBundle, String>,
}

/// 执行已保存请求所需的一次性快照；凭据只在内存中流转，不写日志。
#[derive(Clone)]
struct HttpImportRequestPlan {
    method: HttpMethod,
    url: String,
    headers: String,
    body_text: String,
    body: Vec<u8>,
    vars: BTreeMap<String, String>,
    auth: Option<HttpAuthConfig>,
    transport: fluxdb_core::HttpTransportSettings,
    pre_sources: Vec<String>,
}

/// 「已有请求」执行失败的类型：状态码类错误在展示层按语言包映射。
enum HttpImportRequestFailure {
    Request(String),
    Status(u16),
    Truncated,
    Empty,
    Script(String),
}

#[derive(Clone)]
struct HttpParamBulkModal {
    tab_id: TabId,
    mode: HttpParamBulkMode,
    input: Entity<TextareaState>,
}

/// 用例类型；持久化为稳定字符串，空值按调试用例处理。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HttpCaseKind {
    Debug,
    Test,
}

impl HttpCaseKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Test => "test",
        }
    }

    fn from_stored(value: &str) -> Self {
        if value == "test" { Self::Test } else { Self::Debug }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Debug => tr("app.http.case_type_debug"),
            Self::Test => tr("app.http.case_type_test"),
        }
    }
}

/// 保存用例弹框；名称输入是临时实体，关闭即丢弃。
#[derive(Clone)]
struct HttpCaseDialog {
    tab_id: TabId,
    name_input: Entity<InputState>,
    kind: HttpCaseKind,
    save_response: bool,
    has_response: bool,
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
    HttpAuthConfig, HttpAuthKind, export_html, export_openapi_3, export_openapi_31, export_postman,
    export_swagger_2, export_yaml, http_auth_field_specs,
    http_auth_help_key, http_auth_kinds,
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
    Code,
    Console,
    /// 请求在传输层失败；没有响应可展示时作为默认分区。
    Error,
}

/// 最近一次实际发出的请求快照，失败时展示真正上线的地址与请求头。
/// 不派生 `Debug`：请求头可能含凭据。
#[derive(Clone)]
pub(crate) struct HttpSentRequest {
    pub method: String,
    pub url: String,
    pub headers: String,
    /// 实际发送的正文；代码分区据此生成与线上一致的片段。
    pub body: String,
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

/// 响应体可预览的形态。HTML 不做真实渲染（无内置 webview），仍按源码安全展示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HttpResponsePreviewKind {
    Image(gpui::ImageFormat),
    Markdown,
}

/// 判断当前响应能否预览。图片按 Content-Type 识别，缺失时按文件头兜底；
/// 正文被截断时不预览，避免展示残缺图片。
fn http_response_preview_kind(
    response: &HttpResponseState,
    format: HttpResponseBodyFormat,
) -> Option<HttpResponsePreviewKind> {
    if format == HttpResponseBodyFormat::Markdown {
        return Some(HttpResponsePreviewKind::Markdown);
    }
    if response.truncated {
        return None;
    }
    let content_type = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.split(';').next().unwrap_or(value).trim());
    if let Some(format) = content_type.and_then(gpui::ImageFormat::from_mime_type) {
        return Some(HttpResponsePreviewKind::Image(format));
    }
    // 有些接口不返回 Content-Type；按常见图片魔数识别。
    let magic = response.body_raw.get(..12).unwrap_or(&response.body_raw);
    let format = if magic.starts_with(b"\x89PNG") {
        Some(gpui::ImageFormat::Png)
    } else if magic.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(gpui::ImageFormat::Jpeg)
    } else if magic.starts_with(b"GIF8") {
        Some(gpui::ImageFormat::Gif)
    } else if magic.starts_with(b"RIFF") && magic.get(8..12) == Some(b"WEBP") {
        Some(gpui::ImageFormat::Webp)
    } else if magic.starts_with(b"BM") {
        Some(gpui::ImageFormat::Bmp)
    } else {
        None
    };
    format.map(HttpResponsePreviewKind::Image)
}

/// 响应预览区域：图片按原比例缩放显示，Markdown 用只读富文本渲染。
fn http_response_preview(
    kind: HttpResponsePreviewKind,
    response: &HttpResponseState,
    tab_id: TabId,
    colors: UiColors,
) -> impl IntoElement {
    let body = match kind {
        HttpResponsePreviewKind::Image(format) => div()
            .id(("http-response-preview-image", tab_id.0))
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p_4()
            .flex()
            .justify_center()
            .items_start()
            .child(
                img(std::sync::Arc::new(gpui::Image::from_bytes(
                    format,
                    response.body_raw.clone(),
                )))
                .max_w(px(1200.))
                .max_h(px(720.)),
            ),
        HttpResponsePreviewKind::Markdown => div()
            .id(("http-response-preview-markdown", tab_id.0))
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p_4()
            .child(
                TextView::markdown(
                    ("http-response-preview", tab_id.0),
                    response.body.clone(),
                )
                .selectable(true)
                .text_size(ui_text_size(13.)),
            ),
    };
    body.bg(colors.input_bg)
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

/// 脚本顺序列表的拖动载荷：只允许同一标签页、同一阶段的条目重排。
#[derive(Clone, Copy, PartialEq, Eq)]
struct DraggedHttpScript {
    tab_id: TabId,
    is_post: bool,
    index: usize,
}

impl Render for DraggedHttpScript {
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
    /// 文件夹菜单的「添加其他类型接口」子菜单是否展开。
    submenu_open: bool,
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
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    // macOS 的 SystemTime 精度不足以区分同一微秒内的连续调用，追加序号保证批量导入 id 唯一。
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{prefix}-{nanos}-{sequence}")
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

/// 集合根级共享配置的存储键；请求不落在任何文件夹时仍可继承。
const HTTP_ROOT_SETTINGS_ID: &str = "__collection_root__";

/// 文件夹变量文本 → 行；`# name=value` 表示表格里停用的行。
fn parse_http_variable_rows(text: &str) -> Vec<(String, String, bool)> {
    text.lines()
        .filter_map(|line| {
            let enabled = !line.trim_start().starts_with('#');
            let line = if enabled {
                line
            } else {
                line.trim_start().trim_start_matches('#')
            };
            let (name, value) = line.split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some((name.to_string(), value.trim().to_string(), enabled))
        })
        .collect()
}

/// 文件夹变量文本：一行 `name=value`，空行与 `#` 注释忽略。
fn parse_http_variable_lines(text: &str) -> Vec<(String, String)> {
    parse_http_variable_rows(text)
        .into_iter()
        .filter(|(_, _, enabled)| *enabled)
        .map(|(name, value, _)| (name, value))
        .collect()
}

/// 文件夹设置里空鉴权类型表示「继承父级」，与新建请求的默认值一致。
fn http_folder_auth_kind(settings: &fluxdb_core::HttpFolderSettings) -> HttpAuthKind {
    if settings.auth_kind.trim().is_empty() {
        HttpAuthKind::Inherit
    } else {
        HttpAuthKind::from_str(&settings.auth_kind)
    }
}

fn http_folder_path(folders: &[fluxdb_core::HttpFolder], folder: Option<&str>) -> String {
    http_folder_chain(folders, folder)
        .into_iter()
        .map(|(_, name)| name)
        .collect::<Vec<_>>()
        .join("/")
}

/// 导出树的勾选框：支持全选、半选与未选三种状态。
fn http_export_checkbox(
    selector: String,
    checked: bool,
    partial: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
    toggle: impl Fn(&mut NavicatMain, &mut Context<NavicatMain>) + 'static,
) -> Stateful<Div> {
    let marked = checked || partial;
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .size(px(14.))
        .flex_none()
        .rounded(px(3.))
        .border_1()
        .border_color(if marked { colors.info } else { colors.border })
        .bg(if marked { colors.info } else { colors.input_bg })
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(checked, |this| {
            this.child(app_icon(AppIcon::Check, 10., colors.panel_bg))
        })
        .when(partial && !checked, |this| {
            this.child(app_icon(AppIcon::Minus, 10., colors.panel_bg))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                toggle(this, cx);
                cx.stop_propagation();
            }),
        )
}

/// 导出树里展示的请求路径；绝对 URL 只取 path，去掉查询串。
fn http_export_request_path(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        return if parsed.path().is_empty() {
            "/".to_string()
        } else {
            parsed.path().to_string()
        };
    }
    let path = url.split('?').next().unwrap_or("/");
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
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

/// 按导入弹框的目录策略改写解析结果；写入前统一处理，避免各格式各写一套。
fn apply_http_import_folder_strategy(
    bundle: &mut fluxdb_app::HttpImportBundle,
    placement: &HttpImportPlacement,
) {
    let clear_folders = |bundle: &mut fluxdb_app::HttpImportBundle| {
        bundle.folders.clear();
        for request in &mut bundle.requests {
            request.folder_path.clear();
        }
    };
    match placement.strategy {
        HttpImportFolderStrategy::Document => {}
        HttpImportFolderStrategy::CurrentFolder => clear_folders(bundle),
        HttpImportFolderStrategy::NewFolder => {
            let name = placement
                .new_folder
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or_default();
            if name.is_empty() {
                clear_folders(bundle);
                return;
            }
            bundle.folders.clear();
            bundle.folders.push(fluxdb_app::HttpImportFolder {
                path: vec![name.to_string()],
                sort_order: 0,
            });
            for request in &mut bundle.requests {
                request.folder_path = vec![name.to_string()];
            }
        }
    }
}

/// 目标文件夹选择器数据：按父子顺序深度优先展开，带完整路径与层级。
fn http_folder_picker_entries(
    folders: &[fluxdb_core::HttpFolder],
) -> Vec<(String, String, String, usize)> {
    fn walk(
        folders: &[fluxdb_core::HttpFolder],
        parent: Option<&str>,
        path: &str,
        depth: usize,
        out: &mut Vec<(String, String, String, usize)>,
    ) {
        let mut children: Vec<&fluxdb_core::HttpFolder> = folders
            .iter()
            .filter(|folder| folder.parent_id.as_deref() == parent)
            .collect();
        children.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.cmp(&b.name))
        });
        for folder in children {
            if out.iter().any(|(id, _, _, _)| id == &folder.id) {
                continue;
            }
            let full_path = if path.is_empty() {
                folder.name.clone()
            } else {
                format!("{path}/{}", folder.name)
            };
            out.push((
                folder.id.clone(),
                folder.name.clone(),
                full_path.clone(),
                depth,
            ));
            walk(folders, Some(&folder.id), &full_path, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    walk(folders, None, "", 0, &mut out);
    out
}

/// 预览分组：按目录策略把请求分到对应文件夹；索引指向原 bundle，避免每帧克隆。
fn http_import_preview_groups(
    bundle: &fluxdb_app::HttpImportBundle,
    strategy: HttpImportFolderStrategy,
    new_folder: &str,
) -> Vec<(String, Vec<usize>)> {
    let mut order: Vec<usize> = (0..bundle.requests.len()).collect();
    order.sort_by(|&a, &b| {
        bundle.requests[a]
            .sort_order
            .cmp(&bundle.requests[b].sort_order)
            .then_with(|| bundle.requests[a].name.cmp(&bundle.requests[b].name))
    });
    match strategy {
        HttpImportFolderStrategy::CurrentFolder => vec![(String::new(), order)],
        HttpImportFolderStrategy::NewFolder => vec![(new_folder.trim().to_string(), order)],
        HttpImportFolderStrategy::Document => {
            let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
            for index in order {
                let key = bundle.requests[index].folder_path.join(" / ");
                if let Some(group) = groups.iter_mut().find(|(name, _)| *name == key) {
                    group.1.push(index);
                } else {
                    groups.push((key, vec![index]));
                }
            }
            groups
        }
    }
}

/// 结果提示与预览汇总共用的计数：请求数、按当前策略会建出的文件夹数。
fn http_import_preview_counts(
    bundle: &fluxdb_app::HttpImportBundle,
    strategy: HttpImportFolderStrategy,
    new_folder: &str,
) -> (usize, usize) {
    let folder_count = match strategy {
        HttpImportFolderStrategy::Document => {
            let mut paths: Vec<String> = bundle
                .folders
                .iter()
                .map(|folder| folder.path.join("\u{1f}"))
                .chain(
                    bundle
                        .requests
                        .iter()
                        .map(|request| request.folder_path.join("\u{1f}")),
                )
                .filter(|path| !path.is_empty())
                .collect();
            paths.sort();
            paths.dedup();
            paths.len()
        }
        HttpImportFolderStrategy::NewFolder => {
            if new_folder.trim().is_empty() {
                0
            } else {
                1
            }
        }
        HttpImportFolderStrategy::CurrentFolder => 0,
    };
    (bundle.requests.len(), folder_count)
}

fn http_import_request_display_path(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        let mut path = parsed.path().to_string();
        if let Some(query) = parsed.query() {
            path.push('?');
            path.push_str(query);
        }
        if path.is_empty() {
            return url.to_string();
        }
        return path;
    }
    url.to_string()
}

fn http_import_file_size_label(path: &std::path::Path) -> Option<String> {
    let bytes = std::fs::metadata(path).ok()?.len();
    if bytes < 1024 {
        Some(format!("{bytes} B"))
    } else if bytes < 1024 * 1024 {
        Some(format!("{:.0} KB", bytes as f64 / 1024.))
    } else {
        Some(format!("{:.1} MB", bytes as f64 / (1024. * 1024.)))
    }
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
    examples: &[fluxdb_core::SavedHttpExample],
    example_delete_armed: Option<&str>,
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
                        .child(http_inline_name_input(rename_input, colors))
                        .child(http_inline_name_action(
                            tr("app.http.rename_save"),
                            format!("http-folder-rename-confirm:{id}"),
                            colors,
                            |this, cx| this.commit_http_rename(cx),
                            cx,
                        ))
                        .child(http_inline_name_action(
                            tr("app.http.rename_cancel"),
                            format!("http-folder-rename-cancel:{id}"),
                            colors,
                            |this, cx| this.cancel_http_rename(cx),
                            cx,
                        ));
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
                                                    submenu_open: false,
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
                        examples,
                        example_delete_armed,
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
                // WebSocket 记录沿用请求行，用 WS 徽标区分，避免显示成 GET。
                let method_label = if request.is_websocket() {
                    "WS".to_string()
                } else {
                    method.as_str().to_string()
                };
                let method_color = if request.is_websocket() {
                    colors.info
                } else {
                    http_method_color(method, colors)
                };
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
                            .bg(method_color.opacity(0.14))
                            .py_0p5()
                            .flex()
                            .justify_center()
                            .text_size(ui_text_size(9.))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(method_color)
                            .child(method_label),
                    );
                if rename.is_some_and(|target| {
                    target.kind == HttpNodeKind::Request && target.id == id
                }) {
                    row = row
                        .child(http_inline_name_input(rename_input, colors))
                        .child(http_inline_name_action(
                            tr("app.http.rename_save"),
                            format!("http-saved-rename-confirm:{id}"),
                            colors,
                            |this, cx| this.commit_http_rename(cx),
                            cx,
                        ))
                        .child(http_inline_name_action(
                            tr("app.http.rename_cancel"),
                            format!("http-saved-rename-cancel:{id}"),
                            colors,
                            |this, cx| this.cancel_http_rename(cx),
                            cx,
                        ));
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
                                                    submenu_open: false,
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
                        cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                            // 双击不进入重命名；重命名只走行菜单。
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
                // 用例挂在所属请求的下一级，缩进一级但不再参与拖拽排序。
                for example in examples
                    .iter()
                    .filter(|example| example.request_id == id)
                {
                    rows.push(http_case_sidebar_row(
                        example,
                        example_delete_armed == Some(example.id.as_str()),
                        indent,
                        colors,
                        cx,
                    ));
                }
            }
        }
    }
    rows
}

/// 侧边栏请求下的用例行：点击打开请求并恢复响应，悬停显示删除入口。
fn http_case_sidebar_row(
    example: &fluxdb_core::SavedHttpExample,
    armed: bool,
    indent: gpui::Pixels,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> gpui::AnyElement {
    let id = example.id.clone();
    let kind = HttpCaseKind::from_stored(&example.case_kind);
    let status_color = if !example.save_response {
        colors.muted
    } else if (200..300).contains(&example.status) {
        colors.success
    } else if (300..400).contains(&example.status) {
        colors.warning
    } else {
        colors.danger
    };
    let group = SharedString::from(format!("http-case-row-{id}"));
    let click_id = id.clone();
    let delete_id = id.clone();
    div()
        .id(SharedString::from(format!("http-case-{id}")))
        .debug_selector({
            let selector = format!("http-case-row:{id}");
            move || selector.clone()
        })
        .h(px(24.))
        .pl(indent + px(38.))
        .pr_1()
        .rounded(colors.radius)
        .flex()
        .items_center()
        .gap_1p5()
        .cursor_pointer()
        .group(group.clone())
        .hover(move |style| style.bg(colors.hover))
        .child(
            div()
                .size(px(6.))
                .flex_none()
                .rounded_full()
                .bg(status_color),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(11.5))
                .text_color(colors.text)
                .child(example.name.clone()),
        )
        .child(
            div()
                .flex_none()
                .text_size(ui_text_size(10.))
                .text_color(colors.muted)
                .child(kind.label()),
        )
        .child(
            div()
                .debug_selector({
                    let selector = format!("http-case-delete:{delete_id}");
                    move || selector.clone()
                })
                .size(px(18.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(colors.radius)
                .opacity(if armed { 1. } else { 0. })
                .group_hover(group.clone(), |style| style.opacity(1.))
                .hover(move |style| style.bg(colors.border))
                .child(app_icon(
                    AppIcon::Trash,
                    11.,
                    if armed { colors.danger } else { colors.muted },
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.delete_http_example(delete_id.clone(), cx);
                        cx.stop_propagation();
                    }),
                ),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.open_http_case(&click_id, window, cx);
                cx.stop_propagation();
            }),
        )
        .into_any_element()
}

/// 新建文件夹与重命名共用的内联输入框外壳：24px 高、主题色边框、无内部留白。
fn http_inline_name_input(input: &Entity<InputState>, colors: UiColors) -> Div {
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
        .child(Input::new(input).xsmall().appearance(false))
}

/// 内联输入框旁的文字操作（确认 / 取消），与新建文件夹行保持一致。
fn http_inline_name_action(
    label: SharedString,
    selector: String,
    colors: UiColors,
    on_click: impl Fn(&mut NavicatMain, &mut Context<NavicatMain>) + 'static,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .debug_selector(move || selector.clone())
        .flex_none()
        .cursor_pointer()
        .text_size(ui_text_size(10.5))
        .text_color(colors.muted)
        .hover(move |style| style.text_color(colors.text))
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.stop_propagation();
            }),
        )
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
        .child(http_inline_name_input(collection_input, colors))
        .child(http_inline_name_action(
            tr("app.http.inline_confirm_hint"),
            "http-collection-add".into(),
            colors,
            |this, cx| this.commit_http_collection(cx),
            cx,
        ))
        .child(http_inline_name_action(
            tr("app.http.rename_cancel"),
            "http-collection-cancel".into(),
            colors,
            |this, cx| {
                this.http_collection_input_open = false;
                this.http_new_folder_parent = None;
                cx.notify();
            },
            cx,
        ))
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
    examples: &[fluxdb_core::SavedHttpExample],
    example_delete_armed: Option<&str>,
    folder_collapsed: &BTreeSet<String>,
    collections_open: bool,
    focus_folder: Option<&str>,
    tab_saved_id: &BTreeMap<TabId, String>,
    filter_input: &Entity<InputState>,
    history: &[fluxdb_core::HttpHistoryRecord],
    history_section_open: bool,
    history_groups_open: &BTreeMap<String, bool>,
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
        examples,
        example_delete_armed,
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
                            submenu_open: false,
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
                    submenu_open: false,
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
                    submenu_open: false,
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
                            .debug_selector(|| "http-history-clear".into())
                            .label(tr("app.http.history_clear"))
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request_clear_http_history(cx);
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
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        // 移到普通菜单项时收起已展开的子菜单。
                        if *hovered
                            && let Some(menu) = this.http_sidebar_menu.as_mut()
                        {
                            let mut changed = false;
                            if menu.submenu_open {
                                menu.submenu_open = false;
                                changed = true;
                            }
                            if changed {
                                cx.notify();
                            }
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, cx.listener($handler)),
            )
        };
    }

    let submenu_folder = match &menu.target {
        HttpSidebarMenuTarget::Collection => Some(None),
        HttpSidebarMenuTarget::Folder(id) => Some(Some(id.clone())),
        _ => None,
    };
    match menu.target {
        HttpSidebarMenuTarget::Collection => {
            panel = item!(
                panel,
                "http-new-request",
                AppIcon::Plus,
                tr("app.http.add_http_request").to_string(),
                false,
                |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    let folder = this.http_focus_folder.clone();
                    this.open_http_request_in_folder(folder, window, cx);
                    cx.stop_propagation();
                },
            );
            panel = panel.child(http_sidebar_other_menu_item(colors, cx));
            panel = item!(
                panel,
                "http-new-folder",
                AppIcon::FolderInput,
                tr("app.http.new_folder").to_string(),
                false,
                |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    // 集合菜单固定建在集合最外层，不受当前聚焦文件夹影响。
                    this.begin_http_new_folder(None, window, cx);
                    cx.stop_propagation();
                },
            );
            panel = panel.child(
                div()
                    .h(px(1.))
                    .mx_1()
                    .my_1()
                    .bg(colors.border_soft),
            );
            panel = item!(
                panel,
                "http-menu-collection-settings",
                AppIcon::Settings,
                tr("app.http.collection_settings").to_string(),
                false,
                |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.http_folder_settings_open(
                        HTTP_ROOT_SETTINGS_ID.to_string(),
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                },
            );
            panel = item!(
                panel,
                "http-menu-import",
                AppIcon::FolderInput,
                tr("app.http.import").to_string(),
                false,
                |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.http_import_open(window, None, cx);
                    cx.stop_propagation();
                },
            );
            panel = item!(
                panel,
                "http-menu-export",
                AppIcon::Save,
                tr("app.http.export").to_string(),
                false,
                |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.http_export_open(window, None, cx);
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
                tr("app.http.add_http_request").to_string(),
                false,
                move |this, _, window, cx| {
                        this.http_sidebar_menu = None;
                        this.open_http_request_in_folder(Some(new_request_id.clone()), window, cx);
                        cx.stop_propagation();
                    },
            );
            panel = panel.child(http_sidebar_other_menu_item(colors, cx));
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
            let settings_id = id.clone();
            panel = item!(
                panel,
                "http-menu-folder-settings",
                AppIcon::Settings,
                tr("app.http.folder_settings").to_string(),
                false,
                move |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.http_folder_settings_open(settings_id.clone(), window, cx);
                    cx.stop_propagation();
                },
            );
            let import_id = id.clone();
            panel = item!(
                panel,
                "http-menu-import",
                AppIcon::FolderInput,
                tr("app.http.import").to_string(),
                false,
                move |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.http_import_open(window, Some(import_id.as_str()), cx);
                    cx.stop_propagation();
                },
            );
            let export_id = id.clone();
            panel = item!(
                panel,
                "http-menu-export",
                AppIcon::Save,
                tr("app.http.export").to_string(),
                false,
                move |this, _, window, cx| {
                    this.http_sidebar_menu = None;
                    this.http_export_open(window, Some(export_id.as_str()), cx);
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
    if menu.submenu_open
        && let Some(folder) = submenu_folder
    {
        panel = panel.child(http_sidebar_other_submenu(colors, folder, cx));
    }
    panel
}

/// 「添加其他类型接口」菜单项：hover 展开 WebSocket 子菜单。
fn http_sidebar_other_menu_item(
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    div()
        .id("http-menu-add-other")
        .debug_selector(|| "http-menu-add-other".into())
        .h(px(26.))
        .rounded(colors.radius)
        .px_2()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .text_color(colors.text)
        .hover(move |style| style.bg(colors.hover))
        .child(app_icon_box(AppIcon::List, 18., 13., colors.muted))
        .child(tr("app.http.add_other_interface").to_string())
        .child(div().flex_1())
        .child(div().text_color(colors.muted).child("›"))
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            if *hovered
                && let Some(menu) = this.http_sidebar_menu.as_mut()
                && !menu.submenu_open
            {
                menu.submenu_open = true;
                cx.notify();
            }
        }))
}

/// 「添加其他类型接口」子菜单；`folder = None` 表示最外层。
fn http_sidebar_other_submenu(
    colors: UiColors,
    folder: Option<String>,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .debug_selector(|| "http-menu-other-submenu".into())
        .absolute()
        .left(px(188.))
        .top(px(30.))
        .w(px(200.))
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
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("http-menu-add-websocket")
                .debug_selector(|| "http-menu-add-websocket".into())
                .h(px(26.))
                .rounded(colors.radius)
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .text_color(colors.text)
                .hover(move |style| style.bg(colors.hover))
                .child(app_icon_box(AppIcon::Broadcast, 18., 13., colors.muted))
                .child(tr("app.http.websocket").to_string())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.http_sidebar_menu = None;
                        this.open_websocket_in_folder(folder.clone(), cx);
                        cx.stop_propagation();
                    }),
                ),
        )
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
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '$'))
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

/// URL 输入失焦时的 token：环境变量 chip + 路径变量 `:name` 高亮。
fn http_tokenize_url_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    let text = input.read(cx).value().to_string();
    let mut spans: Vec<(std::ops::Range<usize>, String)> = http_template_spans(&text);
    for (range, name) in http_path_variable_spans(&text) {
        spans.push((range, format!("pathvar:{name}")));
    }
    spans.sort_by_key(|(range, _)| range.start);
    if spans.is_empty() {
        http_plain_input(input, window, cx);
        return;
    }
    if !input.read(cx).tokens().is_empty() {
        return;
    }
    let mut content = InputContent::new(text.clone());
    for (range, id) in spans {
        let slice = text[range.clone()].to_string();
        if let Ok(next) = content
            .clone()
            .with_token(range, InlineToken::new(id, slice))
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
        // 路径变量只做高亮，不把值替换到地址栏，保持 `:name` 可见。
        if name.starts_with("pathvar:") {
            return div()
                .px(px(2.))
                .max_w(context.available_width())
                .overflow_hidden()
                .rounded(px(3.))
                .bg(colors.warning.opacity(0.16))
                .text_color(colors.warning)
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(context.token().text().to_string()),
                )
                .into_any_element();
        }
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

/// URL 路径在整段文本里的字节区间：跳过协议、主机、查询串与 fragment。
///
/// 只把真正的路径段当作 `:name` 的识别范围，避免把端口里的冒号误判成变量。
fn http_url_path_range(url: &str) -> std::ops::Range<usize> {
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

/// 路径里形如 `:name` 的整段占位符；名称只接受字母数字、`_`、`-`。
fn http_path_variable_spans(url: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let range = http_url_path_range(url);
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

/// URL 里的路径变量名，按首次出现顺序去重。
fn http_path_variable_names(url: &str) -> Vec<String> {
    let mut names = Vec::new();
    for (_, name) in http_path_variable_spans(url) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// 把路径变量值按 URL 路径段规则百分号编码；`/` 也会被编码，避免值改变路径层级。
fn http_encode_path_segment(value: &str) -> String {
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

/// 用已解析、已编码的值替换路径里的 `:name`；未提供的名字保持原样。
fn http_apply_path_variables(
    url: &str,
    values: &std::collections::BTreeMap<String, String>,
) -> String {
    let spans = http_path_variable_spans(url);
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
    let replace_toggle_key = agent_surface::register_surface_button(
        format!("http-body-search-toggle-replace:{}", tab_id.0),
        tr("app.http.body_replace"),
        true,
        move |this, _, cx| {
            let next = !this
                .http_body_search_replace_mode
                .get(&tab_id)
                .copied()
                .unwrap_or(false);
            this.http_body_search_replace_mode.insert(tab_id, next);
            cx.notify();
        },
        cx,
    );
    let case_key = agent_surface::register_surface_button(
        format!("http-body-search-case:{}", tab_id.0),
        tr("app.http.match_case"),
        true,
        move |this, _, cx| {
            this.http_body_search_toggle_case(tab_id, cx);
        },
        cx,
    );
    let prev_key = agent_surface::register_surface_button(
        format!("http-body-search-prev:{}", tab_id.0),
        tr("app.editor.find.previous"),
        has_matches,
        move |this, _, cx| {
            if let Some(editor) = this.http_body_inputs.get(&tab_id).cloned() {
                editor.update(cx, |editor, cx| {
                    editor.previous_search_match(cx);
                });
            }
            cx.notify();
        },
        cx,
    );
    let next_key = agent_surface::register_surface_button(
        format!("http-body-search-next:{}", tab_id.0),
        tr("app.editor.find.next"),
        has_matches,
        move |this, _, cx| {
            if let Some(editor) = this.http_body_inputs.get(&tab_id).cloned() {
                editor.update(cx, |editor, cx| {
                    editor.next_search_match(cx);
                });
            }
            cx.notify();
        },
        cx,
    );
    let close_key = agent_surface::register_surface_button(
        format!("http-body-search-close:{}", tab_id.0),
        tr("app.editor.find.close"),
        true,
        move |this, window, cx| {
            this.http_body_search_close(tab_id, window, cx);
        },
        cx,
    );
    let replace_key = agent_surface::register_surface_button_checked(
        format!("http-body-search-replace:{}", tab_id.0),
        tr("app.http.body_replace"),
        has_matches,
        move |this, window, cx| {
            agent_surface::reject_agent_change()?;
            this.http_body_search_replace(tab_id, false, window, cx);
            Ok(())
        },
        cx,
    );
    let replace_all_key = agent_surface::register_surface_button_checked(
        format!("http-body-search-replace-all:{}", tab_id.0),
        tr("app.http.body_replace_all"),
        has_matches,
        move |this, window, cx| {
            agent_surface::reject_agent_change()?;
            this.http_body_search_replace(tab_id, true, window, cx);
            Ok(())
        },
        cx,
    );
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
            .on_click(cx.listener(move |this, _, window, cx| {
                this.run_surface_handler(&replace_toggle_key, &serde_json::Value::Null, window, cx);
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
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(&case_key, &serde_json::Value::Null, window, cx);
                })),
        )
        .child(
            icon_button(("http-body-search-prev", tab_id.0), IconName::ChevronLeft)
                .disabled(!has_matches)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(&prev_key, &serde_json::Value::Null, window, cx);
                })),
        )
        .child(
            icon_button(("http-body-search-next", tab_id.0), IconName::ChevronRight)
                .disabled(!has_matches)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(&next_key, &serde_json::Value::Null, window, cx);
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
                    this.run_surface_handler(&close_key, &serde_json::Value::Null, window, cx);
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
                    this.run_surface_handler(&replace_key, &serde_json::Value::Null, window, cx);
                })),
        )
        .child(
            Button::new(("http-body-search-replace-all", tab_id.0))
                .debug_selector(move || format!("http-body-search-replace-all:{}", tab_id.0))
                .small()
                .label(tr("app.http.body_replace_all"))
                .disabled(!has_matches)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(
                        &replace_all_key,
                        &serde_json::Value::Null,
                        window,
                        cx,
                    );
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
    let (url_input, headers_input, body_input) =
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
    let cancel_key = agent_surface::register_surface_button(
        "http-cancel",
        tr("app.http.cancel"),
        sending,
        move |this, _window, cx| {
            if sending && this.http_send_tasks.contains_key(&tab_id) {
                this.cancel_http_request(tab_id, cx);
            }
        },
        cx,
    );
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
    // 路径变量从地址自动推导：出现 `:name` 才显示第二张表。
    let path_names = http_path_variable_names(&url_value);
    let path_rows = this.http_path_param_rows(tab_id, &path_names, window, cx);
    let full_url = http_url_is_absolute(&url_value);
    // 输入框始终可编辑；失焦时 `{{var}}` 渲染成 chip，悬停显示变量值。
    let url_tokens = this.http_token_values(tab_id, &url_value, cx);
    let url_missing = url_tokens.values().any(|(_, missing)| *missing);
    let url_on_set_input = url_input.clone();
    let url_on_set_headers = headers_input.clone();
    let url_on_set_body = body_input.clone();
    let url_method = request.method;
    let url_field = agent_surface::surface_input_with_marks(
        "http-url-input",
        tr("app.http.url"),
        url_input.clone(),
        !request.sending,
        agent_surface::SemanticMarks::secret(),
        4_000,
        move |this, text, window, cx| {
            let method = this
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| match &tab.kind {
                    TabKind::HttpRequest(request) => Some(request.method),
                    _ => None,
                })
                .unwrap_or(url_method);
            let headers = url_on_set_headers.read(cx).value().to_string();
            let body = url_on_set_body.read(cx).value().to_string();
            let event = this.dispatch(
                AppCommand::UpdateHttpRequest {
                    tab_id,
                    method,
                    url: text.to_string(),
                    headers,
                    body,
                },
                cx,
            );
            this.apply_app_event(&event, cx);
            this.http_mark_dirty(tab_id, cx);
            this.http_reload_param_rows(tab_id, &url_on_set_input, window, cx);
            cx.notify();
        },
        cx,
    );
    // 原始请求头文本域只在 Raw 分区挂载；语义节点在任意分区都可操作。
    let headers_on_set_url = url_input.clone();
    let headers_on_set_headers = headers_input.clone();
    let headers_on_set_body = body_input.clone();
    let headers_method = request.method;
    let headers_field = agent_surface::surface_textarea_with_marks(
        "http-headers-input",
        tr("app.http.headers"),
        headers_input.clone(),
        !request.sending,
        agent_surface::SemanticMarks::secret(),
        16_000,
        move |this, text, window, cx| {
            let method = this
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| match &tab.kind {
                    TabKind::HttpRequest(request) => Some(request.method),
                    _ => None,
                })
                .unwrap_or(headers_method);
            let url = headers_on_set_url.read(cx).value().to_string();
            let body = headers_on_set_body.read(cx).value().to_string();
            let event = this.dispatch(
                AppCommand::UpdateHttpRequest {
                    tab_id,
                    method,
                    url,
                    headers: text.to_string(),
                    body,
                },
                cx,
            );
            this.apply_app_event(&event, cx);
            this.http_mark_dirty(tab_id, cx);
            this.http_reload_header_rows(tab_id, &headers_on_set_headers, window, cx);
            cx.notify();
        },
        cx,
    );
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
                    url_field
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
                        this.run_surface_handler(
                            &cancel_key,
                            &serde_json::Value::Null,
                            window,
                            cx,
                        );
                    } else {
                        let _ = this.send_http_request(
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
        .child({
            let owner = cx.entity();
            let saved = this.http_tab_saved_id.contains_key(&tab_id);
            div()
                .debug_selector(move || format!("http-save-split:{}", tab_id.0))
                .child(
                    DropdownButton::new(("http-save-split", tab_id.0))
                        .button(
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
                        )
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            let owner = owner.clone();
                            menu.item(
                                PopupMenuItem::element(move |_, _| {
                                    div()
                                        .debug_selector(|| "http-save-as-case".to_string())
                                        .w_full()
                                        .px_2()
                                        .py_1p5()
                                        .flex()
                                        .items_center()
                                        .text_size(ui_text_size(12.))
                                        .child(tr("app.http.save_as_case"))
                                })
                                .disabled(!saved)
                                .on_click(move |_, window, cx| {
                                    owner.update(cx, |this, cx| {
                                        this.http_case_dialog_open(tab_id, window, cx);
                                    });
                                }),
                            )
                        }),
                )
        });

    // 分区标签：同一时刻只显示一个编辑器，避免两块空白输入框并排。
    let reload_headers = headers_input.clone();
    let bulk_reload_headers = headers_input.clone();
    let raw_reload_headers = headers_input.clone();
    let reload_params = url_input.clone();
    let section_index = match section {
        HttpRequestSection::Params => 0,
        HttpRequestSection::Headers | HttpRequestSection::Raw => 1,
        HttpRequestSection::Body => 2,
        HttpRequestSection::Auth => 3,
        HttpRequestSection::Scripts => 4,
        HttpRequestSection::Settings => 5,
    };
    let section_labels = vec![
        SharedString::from(format!("{} {}", tr("app.http.params"), param_count)),
        SharedString::from(format!("{} {}", tr("app.http.headers"), header_count)),
        tr("app.http.body"),
        tr("app.http.headers_auth"),
        tr("app.http.scripts"),
        tr("app.http.settings"),
    ];
    let section_keys = agent_surface::register_surface_tabs(
        "http-section",
        &section_labels,
        section_index,
        true,
        move |this, index, window, cx| {
            match index {
                0 => {
                    this.http_reload_param_rows(tab_id, &reload_params, window, cx);
                    this.http_request_section
                        .insert(tab_id, HttpRequestSection::Params);
                }
                1 => {
                    this.http_reload_header_rows(tab_id, &reload_headers, window, cx);
                    this.http_request_section
                        .insert(tab_id, HttpRequestSection::Headers);
                }
                2 => {
                    this.http_request_section
                        .insert(tab_id, HttpRequestSection::Body);
                }
                3 => {
                    this.http_request_section
                        .insert(tab_id, HttpRequestSection::Auth);
                }
                4 => {
                    this.http_request_section
                        .insert(tab_id, HttpRequestSection::Scripts);
                }
                5 => {
                    this.http_request_section
                        .insert(tab_id, HttpRequestSection::Settings);
                }
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
        },
        cx,
    );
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
            cx.listener({
                let key = section_keys[0].clone();
                move |this, _, window, cx| {
                    this.run_surface_handler(&key, &serde_json::Value::Null, window, cx);
                }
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
            cx.listener({
                let key = section_keys[1].clone();
                move |this, _, window, cx| {
                    this.run_surface_handler(&key, &serde_json::Value::Null, window, cx);
                }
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
            cx.listener({
                let key = section_keys[2].clone();
                move |this, _, window, cx| {
                    this.run_surface_handler(&key, &serde_json::Value::Null, window, cx);
                }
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
            cx.listener({
                let key = section_keys[3].clone();
                move |this, _, window, cx| {
                    this.run_surface_handler(&key, &serde_json::Value::Null, window, cx);
                }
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
            cx.listener({
                let key = section_keys[4].clone();
                move |this, _, window, cx| {
                    this.run_surface_handler(&key, &serde_json::Value::Null, window, cx);
                }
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
            cx.listener({
                let key = section_keys[5].clone();
                move |this, _, window, cx| {
                    this.run_surface_handler(&key, &serde_json::Value::Null, window, cx);
                }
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
                                        this.http_mark_dirty(tab_id, cx);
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
            let path_table = (!path_names.is_empty()).then(|| {
                let mut path_rows_div = div().flex().flex_col();
                for (name, value, description) in path_rows {
                    let selector_name = name.clone();
                    path_rows_div = path_rows_div.child(
                        div()
                            .id(SharedString::from(format!(
                                "http-path-param-row-{}-{}",
                                tab_id.0, name
                            )))
                            .debug_selector(move || {
                                format!("http-path-param-row:{}:{}", tab_id.0, selector_name)
                            })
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
                                    .text_color(colors.warning)
                                    .child(format!(":{name}")),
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
                                    .debug_selector({
                                        let selector =
                                            format!("http-path-param-value:{}:{}", tab_id.0, name);
                                        move || selector.clone()
                                    })
                                    .child(
                                        Input::new(&value)
                                            .h(px(28.))
                                            .border_0()
                                            .bg(gpui::transparent_black()),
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
                                    .debug_selector({
                                        let selector = format!(
                                            "http-path-param-description:{}:{}",
                                            tab_id.0, name
                                        );
                                        move || selector.clone()
                                    })
                                    .child(
                                        Input::new(&description)
                                            .h(px(28.))
                                            .border_0()
                                            .bg(gpui::transparent_black()),
                                    ),
                            )
                            .child(div().w(px(74.)).flex_none()),
                    );
                }
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(ui_text_size(11.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(colors.muted)
                            .child(tr("app.http.path_variables")),
                    )
                    .child(
                        div()
                            .max_h(px(200.))
                            .min_h(px(0.))
                            .overflow_y_scrollbar()
                            .rounded(colors.radius_lg)
                            .border_1()
                            .border_color(colors.border_soft)
                            .bg(colors.input_bg)
                            .child(
                                div()
                                    .h(px(28.))
                                    .flex()
                                    .items_center()
                                    .bg(colors.panel_alt)
                                    .text_size(ui_text_size(11.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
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
                                    .child(div().w(px(74.)).flex_none()),
                            )
                            .child(path_rows_div),
                    )
            });
            let mut params_section = div()
                .flex_none()
                .px_3()
                .pb_2()
                .flex()
                .flex_col()
                .gap_2()
                .child(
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
            );
            if let Some(path_table) = path_table {
                params_section = params_section.child(path_table);
            }
            params_section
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
                    .child(headers_field.h_full()),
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
                            this.http_mark_dirty(tab_id, cx);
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
                            this.http_mark_dirty(tab_id, cx);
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
                HttpBodyKind::Binary => {
                    let path = body_input.read(cx).value().to_string();
                    if path.trim().is_empty() {
                        None
                    } else {
                        Some(http_binary_content_type(&path))
                    }
                }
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
                .child(kind_tab(tr("app.http.body_binary"), HttpBodyKind::Binary))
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
                        let format_key = agent_surface::register_surface_button_checked(
                            format!("http-body-format:{}", tab_id.0),
                            tr("app.http.body_format"),
                            true,
                            move |this, window, cx| {
                                agent_surface::reject_agent_change()?;
                                this.http_format_body(tab_id, &format_body, true, window, cx);
                                Ok(())
                            },
                            cx,
                        );
                        let compact_key = agent_surface::register_surface_button_checked(
                            format!("http-body-compact:{}", tab_id.0),
                            tr("app.http.body_compact"),
                            true,
                            move |this, window, cx| {
                                agent_surface::reject_agent_change()?;
                                this.http_format_body(tab_id, &compact_body, false, window, cx);
                                Ok(())
                            },
                            cx,
                        );
                        this.child(
                            Button::new(("http-body-format", tab_id.0))
                                .debug_selector(move || format!("http-body-format:{}", tab_id.0))
                                .label(tr("app.http.body_format"))
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_surface_handler(
                                        &format_key,
                                        &serde_json::Value::Null,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("http-body-compact", tab_id.0))
                                .debug_selector(move || format!("http-body-compact:{}", tab_id.0))
                                .label(tr("app.http.body_compact"))
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_surface_handler(
                                        &compact_key,
                                        &serde_json::Value::Null,
                                        window,
                                        cx,
                                    );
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
                let description_input = this
                    .http_body_description_inputs
                    .get(&(tab_id, index))
                    .cloned()
                    .expect("请求体说明输入框必须已创建");
                let enabled = this
                    .http_body_enabled
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(true);
                let is_file = this
                    .http_body_is_file
                    .get(&(tab_id, index))
                    .copied()
                    .unwrap_or(false);
                let form_data = kind == HttpBodyKind::FormData;
                let file_field = form_data && is_file;
                let file_path = value.read(cx).value().to_string();
                // 文件行只展示文件名，完整路径留在 value 输入框里。
                let file_label = if file_path.is_empty() {
                    tr("app.http.body_choose_file").to_string()
                } else {
                    std::path::Path::new(&file_path)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| file_path.clone())
                };
                let owner = cx.entity().downgrade();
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
                                        this.http_mark_dirty(tab_id, cx);
                                        cx.notify();
                                    })),
                                ),
                        )
                        .child(
                            div()
                                .w(px(if form_data { 264. } else { 180. }))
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
                                )
                                .when(form_data, |this| {
                                    this.child(
                                        div()
                                            .w(px(84.))
                                            .flex_none()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child({
                                        let owner = owner.clone();
                                        Button::new(SharedString::from(format!(
                                            "http-body-field-type-{}-{}",
                                            tab_id.0, index
                                        )))
                                        .debug_selector({
                                            let selector = format!(
                                                "http-body-field-type:{}:{}",
                                                tab_id.0, index
                                            );
                                            move || selector.clone()
                                        })
                                        .label(if is_file {
                                            tr("app.http.body_field_file")
                                        } else {
                                            tr("app.http.body_field_text")
                                        })
                                        .xsmall()
                                        .ghost()
                                        .dropdown_caret(true)
                                        .dropdown_menu_with_anchor(
                                            Anchor::TopLeft,
                                            move |menu, _, _| {
                                                let mut menu = menu.min_w(px(120.));
                                                for file in [false, true] {
                                                    let selected = file == is_file;
                                                    let owner = owner.clone();
                                                    menu = menu.item(
                                                        PopupMenuItem::element(move |_, _| {
                                                            div()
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
                                                                .child(if file {
                                                                    tr("app.http.body_field_file")
                                                                } else {
                                                                    tr("app.http.body_field_text")
                                                                })
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            let _ = owner.update(cx, |this, cx| {
                                                                this.http_body_is_file
                                                                    .insert((tab_id, index), file);
                                                                this.http_mark_dirty(tab_id, cx);
                                                                cx.notify();
                                                            });
                                                        }),
                                                    );
                                                }
                                                menu
                                            },
                                        )
                                    }),
                            )
                                })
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
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .debug_selector({
                                            let selector =
                                                format!("http-body-value:{}:{}", tab_id.0, index);
                                            move || selector.clone()
                                        })
                                        .when(file_field, |this| {
                                            this.child(
                                                Button::new(SharedString::from(format!(
                                                    "http-body-file-pick-{}-{}",
                                                    tab_id.0, index
                                                )))
                                                .debug_selector({
                                                    let selector = format!(
                                                        "http-body-file-pick:{}:{}",
                                                        tab_id.0, index
                                                    );
                                                    move || selector.clone()
                                                })
                                                .label(file_label)
                                                .xsmall()
                                                .ghost()
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.http_pick_body_file(
                                                            tab_id,
                                                            HttpFileTarget::BodyField(index),
                                                            window,
                                                            cx,
                                                        );
                                                        cx.notify();
                                                    },
                                                )),
                                            )
                                        })
                                        .when(!file_field, |this| {
                                            this.child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.))
                                                    .child(
                                                        Input::new(&value)
                                                            .h(px(28.))
                                                            .border_0()
                                                            .bg(gpui::transparent_black()),
                                                    ),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .w(px(170.))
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
                                            let selector = format!(
                                                "http-body-description:{}:{}",
                                                tab_id.0, index
                                            );
                                            move || selector.clone()
                                        })
                                        .child(
                                            Input::new(&description_input)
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
                                        .w(px(
                                            if kind == HttpBodyKind::FormData {
                                                264.
                                            } else {
                                                180.
                                            },
                                        ))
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
                                .child(
                                    div()
                                        .w(px(170.))
                                        .flex_none()
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .px_2()
                                        .border_l_1()
                                        .border_color(colors.border_soft)
                                        .child(tr("app.http.param_description")),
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
                                        .w(px(
                                            if kind == HttpBodyKind::FormData {
                                                264.
                                            } else {
                                                180.
                                            },
                                        ))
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
                                .child(div().flex_1().h_full())
                                .child(div().w(px(170.)).flex_none().h_full()),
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
                        HttpBodyKind::Binary => div()
                            .p_3()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new(("http-body-binary-pick", tab_id.0))
                                            .debug_selector(move || {
                                                format!("http-body-binary-pick:{}", tab_id.0)
                                            })
                                            .label(tr("app.http.body_choose_file"))
                                            .small()
                                            .outline()
                                            .on_click(cx.listener(
                                                move |this, _, window, cx| {
                                                    this.http_pick_body_file(
                                                        tab_id,
                                                        HttpFileTarget::BinaryBody,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(tr("app.http.body_binary_hint")),
                                    ),
                            )
                            .child(
                                div()
                                    .h(px(78.))
                                    .px_2()
                                    .py_1()
                                    .rounded(colors.radius)
                                    .border_1()
                                    .border_color(colors.border_soft)
                                    .bg(colors.input_bg)
                                    .font_family(crate::PLATFORM_MONOSPACE_FONT)
                                    .child(
                                        Editor::new(&body_input)
                                            .appearance(false)
                                            .bordered(false)
                                            .h_full(),
                                    ),
                            ),
                    }),
            )
        }
        HttpRequestSection::Auth => {
            let kind = *this
                .http_auth_kind
                .entry(tab_id)
                .or_insert(HttpAuthKind::Inherit);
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
                                if this.http_auth_kind.insert(tab_id, value) != Some(value) {
                                    this.http_oauth2_status.remove(&tab_id);
                                    this.http_mark_dirty(tab_id, cx);
                                }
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
                let oauth2_grant = if kind == HttpAuthKind::OAuth2 {
                    this.http_auth_value(
                        tab_id,
                        fluxdb_app::http_auth_keys::GRANT_TYPE,
                        cx,
                    )
                    .trim()
                    .to_string()
                } else {
                    String::new()
                };
                for spec in http_auth_field_specs(kind) {
                    if kind == HttpAuthKind::OAuth2
                        && !fluxdb_app::http_auth_oauth2_field_visible(
                            &oauth2_grant,
                            spec.key,
                        )
                    {
                        continue;
                    }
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
                    } else if kind == HttpAuthKind::OAuth2
                        && spec.key == fluxdb_app::http_auth_keys::PKCE
                    {
                        // PKCE 开关写回隐藏的文本字段，保持保存/恢复链路一致。
                        let input = this.http_auth_input(
                            tab_id,
                            spec.key,
                            label.clone(),
                            spec.default,
                            window,
                            cx,
                        );
                        let checked = input.read(cx).value() != "false";
                        let input_for_click = input.clone();
                        div().child(
                            Switch::new(SharedString::from(format!(
                                "http-auth-pkce-{}",
                                tab_id.0
                            )))
                            .small()
                            .checked(checked)
                            .color(colors.success)
                            .on_click(cx.listener(move |_this, checked, window, cx| {
                                let value = if *checked { "true" } else { "false" };
                                input_for_click.update(cx, |input, cx| {
                                    input.set_value(value, window, cx)
                                });
                            })),
                        )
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
                if kind == HttpAuthKind::OAuth2 && oauth2_grant == "authorization_code" {
                    let config = this.http_auth_config(tab_id, cx);
                    let status = this
                        .http_oauth2_status
                        .get(&tab_id)
                        .cloned()
                        .unwrap_or_else(|| {
                            match fluxdb_app::http_oauth2_token_status(&config.fields) {
                                fluxdb_app::HttpOAuth2TokenStatus::Valid => {
                                    tr("app.http.auth.oauth2_authorized").to_string()
                                }
                                _ => tr("app.http.auth.oauth2_not_authorized").to_string(),
                            }
                        });
                    form = form.child(
                        div()
                            .debug_selector(move || {
                                format!("http-auth-oauth2-authorize:{}", tab_id.0)
                            })
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                Button::new(SharedString::from(format!(
                                    "http-auth-oauth2-authorize-{}",
                                    tab_id.0
                                )))
                                .label(tr("app.http.auth.oauth2_authorize"))
                                .small()
                                .primary()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.http_oauth2_authorize(tab_id, cx)
                                })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(ui_text_size(11.))
                                    .text_color(colors.muted)
                                    .child(status),
                            ),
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
        HttpRequestSection::Scripts => this.http_scripts_panel(tab_id, colors, window, cx),
        HttpRequestSection::Settings => {
            let transport = request.transport.clone();
            let use_global = transport.use_global;
            let timeout_input = this.http_transport_timeout_input(tab_id, window, cx);
            let proxy_input =
                this.http_transport_text_input(tab_id, HttpTransportText::ProxyUrl, window, cx);
            let cert_input =
                this.http_transport_text_input(tab_id, HttpTransportText::ClientCert, window, cx);
            let key_input =
                this.http_transport_text_input(tab_id, HttpTransportText::ClientKey, window, cx);
            div()
                .flex_1()
                .min_h(px(0.))
                .p_4()
                .flex()
                .flex_col()
                .gap_4()
                .child(http_settings_row(
                    tr("app.http.settings_use_global"),
                    tr("app.http.settings_use_global_help"),
                    div()
                        .debug_selector(move || {
                            format!("http-transport-use-global:{}", tab_id.0)
                        })
                        .child(
                            agent_surface::surface_switch(
                                "http-transport-use-global",
                                tr("app.http.settings_use_global"),
                                use_global,
                                true,
                                move |this, checked, _window, cx| {
                                    this.http_set_transport(
                                        tab_id,
                                        move |transport| transport.use_global = checked,
                                        cx,
                                    );
                                },
                                cx,
                            )
                            .small()
                            .color(colors.success),
                        )
                        .into_any_element(),
                    colors,
                ))
                .when(use_global, |this| {
                    this.child(
                        div()
                            .rounded(colors.radius)
                            .bg(colors.panel_alt)
                            .p_3()
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .child(tr("app.http.settings_global_hint")),
                    )
                })
                .when(!use_global, |this| {
                    let timeout_expected = (transport.timeout_ms / 1000).to_string();
                    agent_surface::sync_surface_input_value(
                        &timeout_input,
                        &timeout_expected,
                        None,
                        window,
                        cx,
                    );
                    let timeout_for_set = timeout_input.clone();
                    let timeout_field = agent_surface::surface_input(
                        "http-transport-timeout-input",
                        tr("app.http.settings_timeout"),
                        timeout_input,
                        true,
                        8,
                        move |this, text, window, cx| {
                            let seconds = match text.trim().parse::<u64>() {
                                Ok(seconds) => seconds.min(86_400),
                                Err(_) => {
                                    timeout_for_set.update(cx, |input, cx| {
                                        input.set_value(timeout_expected.clone(), window, cx)
                                    });
                                    return;
                                }
                            };
                            timeout_for_set.update(cx, |input, cx| {
                                input.set_value(seconds.to_string(), window, cx)
                            });
                            this.http_set_transport(
                                tab_id,
                                move |transport| transport.timeout_ms = seconds * 1000,
                                cx,
                            );
                        },
                        cx,
                    )
                    .small()
                    .w(px(120.));
                    agent_surface::sync_surface_input_value(
                        &proxy_input,
                        &transport.proxy_url,
                        None,
                        window,
                        cx,
                    );
                    let proxy_field = agent_surface::surface_input_with_marks(
                        "http-transport-proxy-input",
                        tr("app.http.settings_proxy"),
                        proxy_input,
                        true,
                        agent_surface::SemanticMarks::secret(),
                        2048,
                        move |this, text, _window, cx| {
                            let value = text.trim().to_string();
                            this.http_set_transport(
                                tab_id,
                                move |transport| transport.proxy_url = value,
                                cx,
                            );
                        },
                        cx,
                    )
                    .small()
                    .w(px(320.));
                    agent_surface::sync_surface_input_value(
                        &cert_input,
                        &transport.client_cert_path,
                        None,
                        window,
                        cx,
                    );
                    let cert_field = agent_surface::surface_input(
                        "http-transport-client-cert-input",
                        tr("app.http.settings_client_cert"),
                        cert_input,
                        true,
                        2048,
                        move |this, text, _window, cx| {
                            let value = text.trim().to_string();
                            this.http_set_transport(
                                tab_id,
                                move |transport| transport.client_cert_path = value,
                                cx,
                            );
                        },
                        cx,
                    )
                    .small()
                    .w(px(320.));
                    agent_surface::sync_surface_input_value(
                        &key_input,
                        &transport.client_key_path,
                        None,
                        window,
                        cx,
                    );
                    let key_field = agent_surface::surface_input(
                        "http-transport-client-key-input",
                        tr("app.http.settings_client_key"),
                        key_input,
                        true,
                        2048,
                        move |this, text, _window, cx| {
                            let value = text.trim().to_string();
                            this.http_set_transport(
                                tab_id,
                                move |transport| transport.client_key_path = value,
                                cx,
                            );
                        },
                        cx,
                    )
                    .small()
                    .w(px(320.));
                    this.child(http_settings_row(
                        tr("app.http.settings_timeout"),
                        tr("app.http.settings_timeout_help"),
                        timeout_field.into_any_element(),
                        colors,
                    ))
                    .child(http_settings_row(
                        tr("app.http.settings_proxy"),
                        tr("app.http.settings_proxy_help"),
                        proxy_field.into_any_element(),
                        colors,
                    ))
                    .child(http_settings_row(
                        tr("app.http.settings_client_cert"),
                        tr("app.http.settings_client_cert_help"),
                        cert_field.into_any_element(),
                        colors,
                    ))
                    .child(http_settings_row(
                        tr("app.http.settings_client_key"),
                        tr("app.http.settings_client_key_help"),
                        key_field.into_any_element(),
                        colors,
                    ))
                    .child(http_settings_row(
                        tr("app.http.settings_follow_redirects"),
                        tr("app.http.settings_follow_redirects_help"),
                        agent_surface::surface_switch(
                            "http-transport-follow-redirects",
                            tr("app.http.settings_follow_redirects"),
                            transport.follow_redirects,
                            true,
                            move |this, checked, _window, cx| {
                                this.http_set_transport(
                                    tab_id,
                                    move |transport| transport.follow_redirects = checked,
                                    cx,
                                );
                            },
                            cx,
                        )
                        .small()
                        .color(colors.success)
                        .into_any_element(),
                        colors,
                    ))
                    .child(http_settings_row(
                        tr("app.http.settings_verify_tls"),
                        tr("app.http.settings_verify_tls_help"),
                        agent_surface::surface_switch(
                            "http-transport-verify-tls",
                            tr("app.http.settings_verify_tls"),
                            transport.verify_tls,
                            true,
                            move |this, checked, _window, cx| {
                                this.http_set_transport(
                                    tab_id,
                                    move |transport| transport.verify_tls = checked,
                                    cx,
                                );
                            },
                            cx,
                        )
                        .small()
                        .color(colors.success)
                        .into_any_element(),
                        colors,
                    ))
                    .child(http_settings_row(
                        tr("app.http.settings_cookie_jar"),
                        tr("app.http.settings_cookie_jar_help"),
                        agent_surface::surface_switch(
                            "http-transport-cookie-jar",
                            tr("app.http.settings_cookie_jar"),
                            transport.use_cookie_jar,
                            true,
                            move |this, checked, _window, cx| {
                                this.http_set_transport(
                                    tab_id,
                                    move |transport| transport.use_cookie_jar = checked,
                                    cx,
                                );
                            },
                            cx,
                        )
                        .small()
                        .color(colors.success)
                        .into_any_element(),
                        colors,
                    ))
                })
                // Cookie jar 是全局配置，入口不受「使用全局网络配置」开关影响。
                .child(http_settings_row(
                    tr("app.http.cookie_manage"),
                    tr("app.http.cookie_jar_help"),
                    agent_surface::surface_button(
                        "http-cookie-manage-settings",
                        tr("app.http.cookie_manage_action"),
                        |this, window, cx| {
                            this.http_env_manager_open_modal(window, cx);
                            this.http_env_sidebar = HttpEnvSidebarSection::Cookies;
                            cx.notify();
                        },
                        cx,
                    )
                    .debug_selector(move || {
                        format!("http-cookie-manage-settings:{}", tab_id.0)
                    })
                    .xsmall()
                    .ghost()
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
            names.extend(
                fluxdb_app::http_dynamic_variable_names()
                    .iter()
                    .filter(|name| name.to_lowercase().contains(&query))
                    .map(|name| name.to_string()),
            );
            names.sort();
            names.dedup();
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
    // 失败态没有响应体/Cookies/示例；这些分区统一落到「请求异常」。
    // 成功态若残留上次失败的异常分区，回到响应体。
    let response_section = if request.response.is_none() && request.error.is_some() {
        match response_section {
            HttpResponseSection::Error
            | HttpResponseSection::Headers
            | HttpResponseSection::Code
            | HttpResponseSection::Console => response_section,
            _ => HttpResponseSection::Error,
        }
    } else if request.error.is_none() && response_section == HttpResponseSection::Error {
        HttpResponseSection::Body
    } else {
        response_section
    };
    let has_result = request.response.is_some() || request.error.is_some();
    // 只在「代码」分区打开时生成，避免每帧复制较大的请求体。
    let show_code = has_result && response_section == HttpResponseSection::Code;
    let code_kind = this
        .http_code_snippet_kind
        .get(&tab_id)
        .copied()
        .unwrap_or(HttpCodeSnippetKind::Curl);
    // 克隆一次，避免与后续 `&mut self` 的表单/搜索框初始化冲突。
    let sent_request = this.http_last_sent_requests.get(&tab_id).cloned();
    let code_snippets = if show_code {
        this.http_code_snippets_for_request(
            tab_id,
            request,
            sent_request.as_ref(),
            &url_input,
            &headers_input,
            &body_input,
            cx,
        )
    } else {
        Vec::new()
    };
    // 只读编辑器承载代码分区：支持拖选、复制与 ⌘A，行号由编辑器统一绘制。
    let code_input = show_code.then(|| {
        this.http_code_input(tab_id, &code_snippets, code_kind, window, cx)
    });
    let response_panel = match (&request.response, &request.error) {
        (Some(response), error) => {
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
            let preview_kind = http_response_preview_kind(response, effective_format);
            let preview_active =
                preview_kind.is_some() && this.http_response_preview.contains(&tab_id);
            let script_logs = this
                .http_script_logs
                .get(&tab_id)
                .cloned()
                .unwrap_or_default();
            http_response_panel(
                tab_id,
                response,
                error.as_ref(),
                sent_request.as_ref(),
                &request.url,
                response_section,
                effective_format,
                preview_kind,
                preview_active,
                &body_input,
                search_bar.as_ref(),
                &cookie_rows,
                &code_snippets,
                code_kind,
                code_input.as_ref(),
                &script_logs,
                colors,
                cx,
            )
        }
        (None, Some(error)) => {
            // 传输层失败没有响应体，仍保留同一套响应区：异常 / 实际请求头 / 代码 / 控制台。
            let script_logs = this
                .http_script_logs
                .get(&tab_id)
                .cloned()
                .unwrap_or_default();
            http_error_panel(
                tab_id,
                error,
                sent_request.as_ref(),
                &request.url,
                response_section,
                &code_snippets,
                code_kind,
                code_input.as_ref(),
                &script_logs,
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

/// 响应区标签按钮；成功与失败态共用，选中态由 `current` 决定。
fn http_response_section_tab(
    tab_id: TabId,
    current: HttpResponseSection,
    target: HttpResponseSection,
    label: SharedString,
    selector: &'static str,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> gpui::AnyElement {
    let debug_selector = format!("http-response-section:{selector}:{}", tab_id.0);
    div()
        .id((selector, tab_id.0))
        .debug_selector(move || debug_selector)
        .h_full()
        .px_3()
        .flex()
        .items_center()
        .cursor_pointer()
        .border_b_2()
        .text_size(ui_text_size(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .when(current == target, |this| {
            this.border_color(colors.info).text_color(colors.text)
        })
        .when(current != target, |this| {
            this.border_color(gpui::transparent_black())
                .text_color(colors.muted)
                .hover(move |style| style.text_color(colors.text))
        })
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.http_response_section.insert(tab_id, target);
                cx.stop_propagation();
            }),
        )
        .into_any_element()
}

/// 请求/响应头表格；成功态展示响应头，失败态展示实际发出的请求头。
fn http_headers_table(headers: &[(String, String)], colors: UiColors) -> gpui::AnyElement {
    div()
        .debug_selector(|| "http-headers-table".to_string())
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
        .children(headers.iter().enumerate().map(|(index, (name, value))| {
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
                        .child(
                            SelectableStyledText::new(("http-header-name", index), name.clone())
                                .document_order(index as u64 * 2),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .px_2()
                        .py_1()
                        .text_color(colors.muted)
                        .child(
                            SelectableStyledText::new(("http-header-value", index), value.clone())
                                .document_order(index as u64 * 2 + 1),
                        ),
                )
        }))
        .into_any_element()
}

/// 代码片段分区：切换语言、复制当前片段。成功与失败态共用。
fn http_code_panel(
    tab_id: TabId,
    code_snippets: &[HttpCodeSnippet],
    code_kind: HttpCodeSnippetKind,
    code_input: Option<&Entity<EditorState>>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> gpui::AnyElement {
    let active = code_snippets
        .iter()
        .find(|snippet| snippet.kind == code_kind)
        .or_else(|| code_snippets.first());
    let copy_text = active.map(|snippet| snippet.code.clone()).unwrap_or_default();
    let mut tab_bar = div()
        .flex_none()
        .h(px(34.))
        .px_2()
        .flex()
        .items_center()
        .gap_1()
        .border_b_1()
        .border_color(colors.border_soft);
    for (index, snippet) in code_snippets.iter().enumerate() {
        let kind = snippet.kind;
        let selected = Some(kind) == active.map(|snippet| snippet.kind);
        tab_bar = tab_bar.child(
            div()
                .id(("http-code-tab", tab_id.0 * 100 + index as u64))
                .debug_selector({
                    let selector = format!("http-code-tab:{index}");
                    move || selector.clone()
                })
                .px_2()
                .py_1()
                .rounded(colors.radius)
                .cursor_pointer()
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .when(selected, |this| {
                    this.bg(colors.tree_selected).text_color(colors.text)
                })
                .when(!selected, |this| {
                    this.text_color(colors.muted)
                        .hover(move |style| style.bg(colors.hover).text_color(colors.text))
                })
                .child(kind.label())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.http_code_snippet_kind.insert(tab_id, kind);
                        cx.notify();
                        cx.stop_propagation();
                    }),
                ),
        );
    }
    tab_bar = tab_bar.child(div().flex_1()).child(
        Button::new(("http-code-copy", tab_id.0))
            .debug_selector(move || format!("http-code-copy:{}", tab_id.0))
            .label(tr("app.http.copy_response"))
            .xsmall()
            .ghost()
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
            }),
    );
    let body = match (active, code_input) {
        (Some(_), Some(input)) => div()
            .id(("http-code-view", tab_id.0))
            .flex_1()
            .min_h(px(0.))
            .overflow_hidden()
            .child(
                Editor::new(input)
                    .readonly(true)
                    .appearance(false)
                    .bordered(false)
                    .h_full(),
            )
            .into_any_element(),
        (Some(_), None) => div().flex_1().into_any_element(),
        (None, _) => div().flex_1().into_any_element(),
    };
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(tab_bar)
        .child(body)
        .into_any_element()
}

fn http_response_panel(
    tab_id: TabId,
    response: &HttpResponseState,
    error: Option<&UserFacingError>,
    sent: Option<&HttpSentRequest>,
    request_url: &str,
    section: HttpResponseSection,
    effective_format: HttpResponseBodyFormat,
    preview_kind: Option<HttpResponsePreviewKind>,
    preview_active: bool,
    body_input: &Entity<EditorState>,
    search_bar: Option<&HttpResponseSearchBar>,
    cookie_rows: &[HttpResponseCookieRow],
    code_snippets: &[HttpCodeSnippet],
    code_kind: HttpCodeSnippetKind,
    code_input: Option<&Entity<EditorState>>,
    script_logs: &[HttpScriptLogEntry],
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

    let body_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Body,
        tr("app.http.response_body"),
        "body",
        colors,
        cx,
    );
    let cookies_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Cookies,
        if cookie_rows.is_empty() {
            tr("app.http.cookies")
        } else {
            format!("{} {}", tr("app.http.cookies"), cookie_rows.len()).into()
        },
        "cookies",
        colors,
        cx,
    );
    let headers_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Headers,
        tr("app.http.response_headers"),
        "headers",
        colors,
        cx,
    );
    let code_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Code,
        tr("app.http.code"),
        "code",
        colors,
        cx,
    );
    let console_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Console,
        if script_logs.is_empty() {
            tr("app.http.console")
        } else {
            format!("{} {}", tr("app.http.console"), script_logs.len()).into()
        },
        "console",
        colors,
        cx,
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

    // 响应已收到但后续失败（如 SSE 中断）时，额外给一个异常分区。
    let error_tab = error.map(|_| {
        http_response_section_tab(
            tab_id,
            section,
            HttpResponseSection::Error,
            tr("app.http.response_error"),
            "error",
            colors,
            cx,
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
        .child(code_tab)
        .child(console_tab)
        .when_some(error_tab, |bar, tab| bar.child(tab))
        .when(section == HttpResponseSection::Console, |bar| {
            bar.child(http_console_clear_button(tab_id, cx))
        })
        .when(section == HttpResponseSection::Cookies, |bar| {
            let cookie_manage_key = agent_surface::register_surface_button(
                format!("http-cookie-manage:{}", tab_id.0),
                tr("app.http.cookie_manage"),
                true,
                move |this, window, cx| {
                    this.http_env_manager_open_modal(window, cx);
                    this.http_env_sidebar = HttpEnvSidebarSection::Cookies;
                    cx.notify();
                },
                cx,
            );
            bar.child(
                Button::new(("http-cookie-manage", tab_id.0))
                    .debug_selector(move || format!("http-cookie-manage:{}", tab_id.0))
                    .label(tr("app.http.cookie_manage"))
                    .xsmall()
                    .ghost()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_surface_handler(
                            &cookie_manage_key,
                            &serde_json::Value::Null,
                            window,
                            cx,
                        );
                    })),
            )
        })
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
        )
        .child(
            Button::new(("http-response-save", tab_id.0))
                .debug_selector(move || format!("http-response-save:{}", tab_id.0))
                .label(tr("app.http.save_response"))
                .xsmall()
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.save_http_response(tab_id, cx);
                    cx.stop_propagation();
                })),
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
        HttpResponseSection::Headers => http_headers_table(&response.headers, colors),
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
            let response_search_toggle_key = agent_surface::register_surface_button(
                format!("http-response-search-toggle:{}", tab_id.0),
                tr("app.placeholder.search"),
                true,
                move |this, window, cx| {
                    this.http_response_search_show(tab_id, window, cx);
                },
                cx,
            );
            let search_controls = search_bar.map(|bar| {
                let response_search_has_matches = bar.has_matches;
                let response_search_case_key = agent_surface::register_surface_button(
                    format!("http-response-search-case:{}", tab_id.0),
                    tr("app.http.match_case"),
                    true,
                    move |this, _, cx| {
                        this.http_response_search_toggle_case(tab_id, cx);
                    },
                    cx,
                );
                let response_search_prev_key = agent_surface::register_surface_button(
                    format!("http-response-search-prev:{}", tab_id.0),
                    tr("app.editor.find.previous"),
                    response_search_has_matches,
                    move |this, _, cx| {
                        if let Some(editor) = this.http_response_body_inputs.get(&tab_id).cloned() {
                            editor.update(cx, |editor, cx| {
                                editor.previous_search_match(cx);
                            });
                        }
                        cx.notify();
                    },
                    cx,
                );
                let response_search_next_key = agent_surface::register_surface_button(
                    format!("http-response-search-next:{}", tab_id.0),
                    tr("app.editor.find.next"),
                    response_search_has_matches,
                    move |this, _, cx| {
                        if let Some(editor) = this.http_response_body_inputs.get(&tab_id).cloned() {
                            editor.update(cx, |editor, cx| {
                                editor.next_search_match(cx);
                            });
                        }
                        cx.notify();
                    },
                    cx,
                );
                let response_search_close_key = agent_surface::register_surface_button(
                    format!("http-response-search-close:{}", tab_id.0),
                    tr("app.editor.find.close"),
                    true,
                    move |this, window, cx| {
                        this.http_response_search_close(tab_id, window, cx);
                    },
                    cx,
                );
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_surface_handler(
                                    &response_search_case_key,
                                    &serde_json::Value::Null,
                                    window,
                                    cx,
                                );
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_surface_handler(
                                    &response_search_prev_key,
                                    &serde_json::Value::Null,
                                    window,
                                    cx,
                                );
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_surface_handler(
                                    &response_search_next_key,
                                    &serde_json::Value::Null,
                                    window,
                                    cx,
                                );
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
                                this.run_surface_handler(
                                    &response_search_close_key,
                                    &serde_json::Value::Null,
                                    window,
                                    cx,
                                );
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
                        .when_some(preview_kind, |this, _| {
                            let preview_toggle_key = agent_surface::register_surface_button(
                                format!("http-response-preview-toggle:{}", tab_id.0),
                                if preview_active {
                                    tr("app.http.preview_source")
                                } else {
                                    tr("app.http.preview")
                                },
                                true,
                                move |this, _, cx| {
                                    if !this.http_response_preview.remove(&tab_id) {
                                        this.http_response_preview.insert(tab_id);
                                    }
                                    cx.notify();
                                },
                                cx,
                            );
                            this.child(
                                Button::new(("http-response-preview-toggle", tab_id.0))
                                    .debug_selector(move || {
                                        format!("http-response-preview-toggle:{}", tab_id.0)
                                    })
                                    .label(if preview_active {
                                        tr("app.http.preview_source")
                                    } else {
                                        tr("app.http.preview")
                                    })
                                    .xsmall()
                                    .ghost()
                                    .selected(preview_active)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.run_surface_handler(
                                            &preview_toggle_key,
                                            &serde_json::Value::Null,
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                        })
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
                                    this.run_surface_handler(
                                        &response_search_toggle_key,
                                        &serde_json::Value::Null,
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                )
                .when(!preview_active, |this| {
                    this.child(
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
                })
                .when_some(preview_kind.filter(|_| preview_active), |this, kind| {
                    this.child(http_response_preview(kind, response, tab_id, colors))
                })
                .into_any_element()
        }
        HttpResponseSection::Console => http_console_panel(tab_id, script_logs, colors),
        HttpResponseSection::Code => {
            http_code_panel(tab_id, code_snippets, code_kind, code_input, colors, cx)
        }
        // 响应中途失败时也允许切到异常分区查看原因。
        HttpResponseSection::Error => error
            .map(|error| http_error_content(error, sent, request_url, colors))
            .unwrap_or_else(|| div().flex_1().into_any_element()),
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

/// 控制台清空按钮：与 Cookies 管理按钮同层级，放在分区标签行。
fn http_console_clear_button(tab_id: TabId, cx: &mut Context<NavicatMain>) -> Button {
    Button::new(("http-script-console-clear", tab_id.0))
        .debug_selector(move || format!("http-script-console-clear:{}", tab_id.0))
        .label(tr("app.http.console_clear"))
        .xsmall()
        .ghost()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.http_script_logs.remove(&tab_id);
            cx.notify();
        }))
}

/// 脚本控制台分区：日志列表。清空动作放在分区标签行，避免独占一行。
fn http_console_panel(
    tab_id: TabId,
    script_logs: &[HttpScriptLogEntry],
    colors: UiColors,
) -> gpui::AnyElement {
    http_script_console_list(tab_id, script_logs, colors)
}

/// 失败详情：标题、具体原因、实际请求行与底层错误原文。
fn http_error_content(
    error: &UserFacingError,
    sent: Option<&HttpSentRequest>,
    request_url: &str,
    colors: UiColors,
) -> gpui::AnyElement {
    let url = sent.map(|sent| sent.url.as_str()).unwrap_or(request_url);
    let request_line = match sent {
        Some(sent) => format!("{} {}", sent.method, url),
        None => url.to_string(),
    };
    let mut content = div()
        .id("http-error-content")
        .debug_selector(|| "http-error-content".to_string())
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(app_icon_box(AppIcon::TriangleAlert, 18., 14., colors.danger))
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(colors.danger)
                        .child(tr("app.http.error_title")),
                ),
        )
        .child(
            div()
                .text_size(ui_text_size(13.))
                .text_color(colors.text)
                .child(error.message.clone()),
        )
        .child(
            div()
                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(request_line),
        );
    if let Some(detail) = &error.detail {
        content = content.child(
            div()
                .mt_1()
                .p_2()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(detail.clone()),
        );
    }
    content.into_any_element()
}

/// 传输层失败时的响应区：没有响应体，只保留异常、实际请求头、代码与控制台。
#[allow(clippy::too_many_arguments)]
fn http_error_panel(
    tab_id: TabId,
    error: &UserFacingError,
    sent: Option<&HttpSentRequest>,
    request_url: &str,
    section: HttpResponseSection,
    code_snippets: &[HttpCodeSnippet],
    code_kind: HttpCodeSnippetKind,
    code_input: Option<&Entity<EditorState>>,
    script_logs: &[HttpScriptLogEntry],
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let error_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Error,
        tr("app.http.response_error"),
        "error",
        colors,
        cx,
    );
    let headers_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Headers,
        tr("app.http.request_headers"),
        "headers",
        colors,
        cx,
    );
    let code_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Code,
        tr("app.http.code"),
        "code",
        colors,
        cx,
    );
    let console_tab = http_response_section_tab(
        tab_id,
        section,
        HttpResponseSection::Console,
        if script_logs.is_empty() {
            tr("app.http.console")
        } else {
            format!("{} {}", tr("app.http.console"), script_logs.len()).into()
        },
        "console",
        colors,
        cx,
    );

    let section_bar = div()
        .h(px(36.))
        .flex_none()
        .px_2()
        .flex()
        .items_center()
        .border_b_1()
        .border_color(colors.border_soft)
        .child(error_tab)
        .child(headers_tab)
        .child(code_tab)
        .child(console_tab)
        .when(section == HttpResponseSection::Console, |bar| {
            bar.child(http_console_clear_button(tab_id, cx))
        })
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .size(px(8.))
                        .rounded_full()
                        .bg(colors.danger)
                        .border_1()
                        .border_color(colors.danger.opacity(0.35)),
                )
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(colors.danger)
                        .child(tr("app.http.error_status")),
                ),
        );

    let content = match section {
        HttpResponseSection::Headers => match sent {
            Some(sent) => http_headers_table(&parse_http_header_lines(&sent.headers), colors),
            None => div()
                .p_3()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(tr("app.http.console_empty"))
                .into_any_element(),
        },
        HttpResponseSection::Code => {
            http_code_panel(tab_id, code_snippets, code_kind, code_input, colors, cx)
        }
        HttpResponseSection::Console => http_console_panel(tab_id, script_logs, colors),
        _ => http_error_content(error, sent, request_url, colors),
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

/// 脚本控制台列表；前置与后置按执行顺序混排，空列表给出提示。
fn http_script_console_list(
    tab_id: TabId,
    logs: &[HttpScriptLogEntry],
    colors: UiColors,
) -> gpui::AnyElement {
    let mut list = div()
        .id(("http-script-console", tab_id.0))
        .debug_selector(move || format!("http-script-console:{}", tab_id.0))
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .p_2()
        .flex()
        .flex_col()
        .gap_1();
    if logs.is_empty() {
        return list
            .child(
                div()
                    .p_3()
                    .text_size(ui_text_size(12.))
                    .text_color(colors.muted)
                    .child(tr("app.http.console_empty")),
            )
            .into_any_element();
    }
    for entry in logs {
        list = list.child(http_script_console_row(entry, colors));
    }
    list.into_any_element()
}

fn http_script_console_row(entry: &HttpScriptLogEntry, colors: UiColors) -> Div {
    let level_color = match entry.level.to_ascii_lowercase().as_str() {
        "error" => colors.danger,
        "warn" | "warning" => colors.warning,
        "debug" => colors.muted,
        _ => colors.text,
    };
    let phase = if entry.post {
        tr("app.http.console_post")
    } else {
        tr("app.http.console_pre")
    };
    div()
        .flex()
        .items_start()
        .gap_2()
        .px_2()
        .py_1()
        .child(
            div()
                .w(px(52.))
                .flex_none()
                .text_size(ui_text_size(10.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.muted)
                .child(phase.to_string()),
        )
        .child(
            div()
                .w(px(44.))
                .flex_none()
                .text_size(ui_text_size(10.))
                .text_color(level_color)
                .child(entry.level.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                .text_size(ui_text_size(11.))
                .text_color(colors.text)
                .child(entry.message.clone()),
        )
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
    /// 从存储合并外部（内部 Agent / MCP）新增或更新的 HTTP 请求与文件夹。
    ///
    /// 只按 id 更新或追加，不删除内存里尚未持久化的草稿；读取失败时保持现状。
    pub(crate) fn refresh_http_library(&mut self, cx: &mut Context<Self>) {
        let loaded_folders = match self.storage.load_http_folders() {
            Ok(folders) => folders,
            Err(error) => {
                tracing::warn!(error = %error, "刷新 HTTP 文件夹失败");
                return;
            }
        };
        let loaded_requests = match self.storage.load_http_saved_requests() {
            Ok(requests) => requests,
            Err(error) => {
                tracing::warn!(error = %error, "刷新 HTTP 已保存请求失败");
                return;
            }
        };
        let mut changed = false;
        for folder in loaded_folders {
            if let Some(existing) = self
                .http_folders
                .iter_mut()
                .find(|item| item.id == folder.id)
            {
                if *existing != folder {
                    *existing = folder;
                    changed = true;
                }
            } else {
                self.http_folders.push(folder);
                changed = true;
            }
        }
        for request in loaded_requests {
            if let Some(existing) = self
                .http_saved_requests
                .iter_mut()
                .find(|item| item.id == request.id)
            {
                if *existing != request {
                    *existing = request;
                    changed = true;
                }
            } else {
                self.http_saved_requests.push(request);
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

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
            self.http_mark_dirty(tab_id, cx);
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
            self.http_body_is_file
                .entry((tab_id, index))
                .or_insert(false);
            let name = self
                .http_body_name_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| InputState::new(window, cx).placeholder(tr("app.http.param_key")))
                })
                .clone();
            let value = self
                .http_body_value_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| InputState::new(window, cx).placeholder(tr("app.http.param_value")))
                })
                .clone();
            let description = self
                .http_body_description_inputs
                .entry((tab_id, index))
                .or_insert_with(|| {
                    cx.new(|cx| {
                        InputState::new(window, cx).placeholder(tr("app.http.param_description"))
                    })
                })
                .clone();
            if let std::collections::btree_map::Entry::Vacant(entry) = self
                .http_body_description_subscriptions
                .entry((tab_id, index))
            {
                let subscription = cx.subscribe_in(
                    &description,
                    window,
                    move |this: &mut NavicatMain, _input, event: &InputEvent, _window, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.http_mark_dirty(tab_id, cx);
                        }
                    },
                );
                entry.insert(subscription);
            }
            for (is_value, input) in [(false, name), (true, value)] {
                if self
                    .http_body_row_subscriptions
                    .contains_key(&(tab_id, index, is_value))
                {
                    continue;
                }
                let subscription = cx.subscribe_in(
                    &input,
                    window,
                    move |this: &mut NavicatMain, _input, event: &InputEvent, _window, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.http_mark_dirty(tab_id, cx);
                        }
                    },
                );
                self.http_body_row_subscriptions
                    .insert((tab_id, index, is_value), subscription);
            }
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
                let description = self
                    .http_body_description_inputs
                    .get(&(tab_id, index))
                    .map(|input| input.read(cx).value().trim().to_string())
                    .unwrap_or_default();
                Some(fluxdb_core::HttpBodyField {
                    name,
                    value,
                    enabled,
                    is_file: self
                        .http_body_is_file
                        .get(&(tab_id, index))
                        .copied()
                        .unwrap_or(false),
                    description,
                })
            })
            .collect()
    }

    /// 选择本地文件：路径写入 form-data 行或二进制正文编辑器。
    fn http_pick_body_file(
        &mut self,
        tab_id: TabId,
        target: HttpFileTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("app.http.body_choose_file").into()),
        });
        self._file_picker_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = receiver.await;
            let _ = cx.update(|window, cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                let path = path.display().to_string();
                                match target {
                                    HttpFileTarget::BodyField(index) => {
                                        if let Some(input) = this
                                            .http_body_value_inputs
                                            .get(&(tab_id, index))
                                            .cloned()
                                        {
                                            input.update(cx, |input, cx| {
                                                input.set_value(path, window, cx);
                                            });
                                        }
                                        this.http_body_is_file.insert((tab_id, index), true);
                                    }
                                    HttpFileTarget::BinaryBody => {
                                        if let Some(editor) =
                                            this.http_body_inputs.get(&tab_id).cloned()
                                        {
                                            editor.update(cx, |editor, cx| {
                                                editor.set_value(path, window, cx);
                                            });
                                        }
                                    }
                                }
                                this.http_mark_dirty(tab_id, cx);
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => {
                            this.show_message(
                                tr("app.http.file_picker_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                        Err(error) => {
                            this.show_message(
                                tr("app.http.file_picker_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        }));
    }

    fn http_add_body_row(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        *self.http_body_row_counts.entry(tab_id).or_insert(0) += 1;
        self.http_mark_dirty(tab_id, cx);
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
            if let Some(input) = self
                .http_body_description_inputs
                .remove(&(tab_id, next))
            {
                self.http_body_description_inputs
                    .insert((tab_id, position), input);
            }
            if let Some(subscription) = self
                .http_body_description_subscriptions
                .remove(&(tab_id, next))
            {
                self.http_body_description_subscriptions
                    .remove(&(tab_id, position));
                self.http_body_description_subscriptions
                    .insert((tab_id, position), subscription);
            }
            let enabled = self
                .http_body_enabled
                .remove(&(tab_id, next))
                .unwrap_or(true);
            self.http_body_enabled.insert((tab_id, position), enabled);
            let is_file = self
                .http_body_is_file
                .remove(&(tab_id, next))
                .unwrap_or(false);
            self.http_body_is_file.insert((tab_id, position), is_file);
            for is_value in [false, true] {
                if let Some(subscription) = self
                    .http_body_row_subscriptions
                    .remove(&(tab_id, next, is_value))
                {
                    self.http_body_row_subscriptions
                        .remove(&(tab_id, position, is_value));
                    self.http_body_row_subscriptions
                        .insert((tab_id, position, is_value), subscription);
                }
            }
        }
        let last = count - 1;
        self.http_body_name_inputs.remove(&(tab_id, last));
        self.http_body_value_inputs.remove(&(tab_id, last));
        self.http_body_enabled.remove(&(tab_id, last));
        self.http_body_is_file.remove(&(tab_id, last));
        self.http_body_description_inputs
            .remove(&(tab_id, last));
        self.http_body_description_subscriptions
            .remove(&(tab_id, last));
        self.http_body_row_subscriptions
            .retain(|(owner, row, _), _| !(*owner == tab_id && *row == last));
        self.http_body_row_counts.insert(tab_id, last);
        self.http_mark_dirty(tab_id, cx);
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
            self.http_body_is_file
                .insert((tab_id, index), field.is_file);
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
            let description = self
                .http_body_description_inputs
                .entry((tab_id, index))
                .or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
                .clone();
            name.update(cx, |input, cx| {
                input.set_value(field.name.clone(), window, cx)
            });
            value.update(cx, |input, cx| {
                input.set_value(field.value.clone(), window, cx)
            });
            description.update(cx, |input, cx| {
                input.set_value(field.description.clone(), window, cx)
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

    /// 保存时读取脚本库条目：恢复后尚未操作过脚本分区时回落到已保存记录，
    /// 避免一次普通保存把原有的脚本引用清空。
    fn http_script_selections_for_save(
        &self,
        tab_id: TabId,
        is_post: bool,
    ) -> Vec<fluxdb_core::HttpScriptSelection> {
        let map = if is_post {
            &self.http_post_script_selections
        } else {
            &self.http_pre_script_selections
        };
        if let Some(selections) = map.get(&tab_id) {
            return selections.clone();
        }
        self.http_linked_saved_request(tab_id)
            .map(|saved| {
                if is_post {
                    saved.post_response_scripts.clone()
                } else {
                    saved.pre_request_scripts.clone()
                }
            })
            .unwrap_or_default()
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
        self.http_mark_dirty(tab_id, cx);
        cx.notify();
    }

    /// 添加自定义脚本条目并展开编辑器；源码仍存 `pre/post_request_source`。
    fn http_script_add_inline(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selections = self.http_script_selections_mut(tab_id, is_post);
        if !selections
            .iter()
            .any(|selection| selection.script_id.is_empty())
        {
            selections.push(fluxdb_core::HttpScriptSelection {
                script_id: String::new(),
                enabled: true,
            });
        }
        self.http_script_row_expanded
            .insert((tab_id, is_post, String::new()));
        self.http_script_editor(tab_id, is_post, window, cx);
        self.http_mark_dirty(tab_id, cx);
        cx.notify();
    }

    /// 清空自定义脚本：移除顺序条目并清空源码，避免只删条目后旧源码仍被执行。
    fn http_script_clear_inline(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_script_selections_mut(tab_id, is_post)
            .retain(|selection| !selection.script_id.is_empty());
        self.http_script_row_expanded
            .remove(&(tab_id, is_post, String::new()));
        self.http_script_editor(tab_id, is_post, window, cx)
            .update(cx, |editor, cx| editor.set_value("", window, cx));
        self.http_mark_dirty(tab_id, cx);
        cx.notify();
    }

    /// 把一条脚本移到目标下标；顺序即执行顺序。
    fn http_script_move(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        let selections = self.http_script_selections_mut(tab_id, is_post);
        if from >= selections.len() || to >= selections.len() || from == to {
            return;
        }
        let selection = selections.remove(from);
        selections.insert(to.min(selections.len()), selection);
        self.http_mark_dirty(tab_id, cx);
        cx.notify();
    }

    fn http_script_set_enabled(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        index: usize,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(selection) = self
            .http_script_selections_mut(tab_id, is_post)
            .get_mut(index)
        {
            selection.enabled = enabled;
            self.http_mark_dirty(tab_id, cx);
        }
    }

    fn http_script_remove(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let selections = self.http_script_selections_mut(tab_id, is_post);
        if index < selections.len() {
            selections.remove(index);
            self.http_mark_dirty(tab_id, cx);
        }
    }

    /// 切换脚本分区显示前置还是后置。
    fn http_script_set_active_phase(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        cx: &mut Context<Self>,
    ) {
        self.http_script_active_phase.insert(tab_id, is_post);
        cx.notify();
    }

    /// 该阶段是否有内联脚本或已选脚本库条目，用于左侧状态点。
    fn http_script_phase_has_content(&self, tab_id: TabId, is_post: bool, cx: &App) -> bool {
        !self.http_script_selections(tab_id, is_post).is_empty()
            || !self.http_script_source(tab_id, is_post, cx).trim().is_empty()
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
            self.http_mark_dirty(tab_id, cx);
            cx.notify();
        }
    }

    /// 脚本分区：左侧前置/后置切换，右侧当前阶段的脚本库条目与内联编辑器。
    fn http_scripts_panel(
        &mut self,
        tab_id: TabId,
        colors: UiColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_post = *self.http_script_active_phase.get(&tab_id).unwrap_or(&false);
        let pre_tab = self.http_script_phase_tab(tab_id, false, active_post, colors, cx);
        let post_tab = self.http_script_phase_tab(tab_id, true, active_post, colors, cx);
        let content = self.http_script_phase_content(tab_id, active_post, colors, window, cx);
        div()
            .p_4()
            .flex()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .rounded(colors.radius_lg)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_bg)
                    .child(
                        div()
                            .flex_none()
                            .w(px(150.))
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .border_r_1()
                            .border_color(colors.border)
                            .bg(colors.panel_alt)
                            .child(pre_tab)
                            .child(post_tab),
                    )
                    .child(content),
            )
    }

    /// 左侧阶段入口；有内联脚本或已选脚本库条目时显示绿点。
    fn http_script_phase_tab(
        &self,
        tab_id: TabId,
        is_post: bool,
        active_post: bool,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let phase = if is_post { "post" } else { "pre" };
        let active = active_post == is_post;
        let has_content = self.http_script_phase_has_content(tab_id, is_post, cx);
        let label = if is_post {
            tr("app.http.scripts_post")
        } else {
            tr("app.http.scripts_pre")
        };
        div()
            .id(SharedString::from(format!(
                "http-script-phase-{phase}-{}",
                tab_id.0
            )))
            .debug_selector({
                let selector = format!("http-script-phase-tab:{phase}:{}", tab_id.0);
                move || selector.clone()
            })
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(colors.radius)
            .cursor_pointer()
            .when(active, |this| this.bg(colors.panel_bg))
            .hover(move |style| style.bg(colors.hover))
            .child(
                div()
                    .flex_1()
                    .text_size(ui_text_size(12.))
                    .when(active, |this| {
                        this.text_color(colors.text)
                            .font_weight(gpui::FontWeight::MEDIUM)
                    })
                    .when(!active, |this| this.text_color(colors.muted))
                    .child(label),
            )
            .when(has_content, |this| {
                this.child(
                    div()
                        .flex_none()
                        .w(px(6.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(colors.success),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.http_script_set_active_phase(tab_id, is_post, cx);
            }))
    }

    /// 当前阶段按顺序排列的脚本：自定义脚本与脚本库条目共用一套拖拽排序。
    fn http_script_phase_content(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        colors: UiColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let phase = if is_post { "post" } else { "pre" };
        let inline_editor = self.http_script_editor(tab_id, is_post, window, cx);
        let inline_source = self.http_script_source(tab_id, is_post, cx);
        let inline_summary = inline_source
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(|line| {
                let line = line.trim();
                if line.chars().count() > 60 {
                    format!("{}…", line.chars().take(60).collect::<String>())
                } else {
                    line.to_string()
                }
            })
            .unwrap_or_else(|| tr("app.http.script_custom_empty").to_string());
        let selections = self.http_script_selections(tab_id, is_post).to_vec();
        let has_inline = selections
            .iter()
            .any(|selection| selection.script_id.is_empty());
        let all_scripts: Vec<(String, String)> = self
            .http_scripts
            .iter()
            .filter(|script| script.kind == fluxdb_core::HttpScriptKind::Request)
            .map(|script| (script.id.clone(), script.name.clone()))
            .collect();
        let mut cards = div().flex().flex_col().gap_2();
        for (index, selection) in selections.iter().enumerate() {
            let inline = selection.script_id.is_empty();
            let script_id = selection.script_id.clone();
            let element_key = if inline {
                "__inline__".to_string()
            } else {
                script_id.clone()
            };
            let missing =
                !inline && all_scripts.iter().all(|(id, _)| *id != selection.script_id);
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
                format!("http-script-row-enabled:{phase}:{}:{element_key}", tab_id.0);
            let toggle_selector =
                format!("http-script-row-toggle:{phase}:{}:{element_key}", tab_id.0);
            let more_selector = format!("http-script-row-more:{phase}:{}:{element_key}", tab_id.0);
            let row_selector = format!("http-script-row:{phase}:{}:{element_key}", tab_id.0);
            let owner = cx.entity();
            let can_move_up = index > 0;
            let can_move_down = index + 1 < selections.len();

            // 头部：拖柄 | 启用状态 | 类型/名称 …… 开关  更多  折叠
            let header = div()
                .id(SharedString::from(format!(
                    "http-script-row-{phase}-{}-{element_key}",
                    tab_id.0
                )))
                .debug_selector(move || row_selector)
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "http-script-grip-{phase}-{}-{element_key}",
                            tab_id.0
                        )))
                        .flex_none()
                        .cursor_pointer()
                        .on_drag(
                            DraggedHttpScript {
                                tab_id,
                                is_post,
                                index,
                            },
                            |drag, _, _, cx| {
                                cx.stop_propagation();
                                cx.new(|_| *drag)
                            },
                        )
                        .child(app_icon_box(AppIcon::GripVertical, 16., 12., colors.muted)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "http-script-row-check-{phase}-{}-{element_key}",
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
                            this.http_script_set_enabled(tab_id, is_post, index, !enabled, cx);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(if inline {
                            tr("app.http.script_custom")
                        } else {
                            tr("app.http.script_library_button")
                        }),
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
                        .when(inline, |this| this.text_color(colors.muted))
                        .when(missing, |this| this.text_color(colors.danger))
                        .when(!enabled, |this| this.text_color(colors.muted))
                        .child(if inline {
                            inline_summary.clone()
                        } else {
                            name.clone()
                        }),
                )
                .child(
                    div().flex_none().child(
                        Switch::new(SharedString::from(format!(
                            "http-script-row-switch-{phase}-{}-{element_key}",
                            tab_id.0
                        )))
                        .small()
                        .checked(enabled)
                        .color(colors.success)
                        .on_click(cx.listener(
                            move |this, checked, _, cx| {
                                this.http_script_set_enabled(tab_id, is_post, index, *checked, cx);
                                cx.notify();
                            },
                        )),
                    ),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "http-script-row-more-{phase}-{}-{element_key}",
                        tab_id.0
                    )))
                    .debug_selector(move || more_selector)
                    .label("···")
                    .small()
                    .ghost()
                    .dropdown_menu_with_anchor(Anchor::TopRight, {
                        let owner = owner.clone();
                        let element_key = element_key.clone();
                        move |menu, _, _| {
                            let owner = owner.clone();
                            let move_up_selector = format!(
                                "http-script-move-up:{phase}:{}:{element_key}",
                                tab_id.0
                            );
                            let move_down_selector = format!(
                                "http-script-move-down:{phase}:{}:{element_key}",
                                tab_id.0
                            );
                            menu.item(
                                PopupMenuItem::element(move |_, _| {
                                    div()
                                        .debug_selector({
                                            let selector = move_up_selector.clone();
                                            move || selector.clone()
                                        })
                                        .px_2()
                                        .py_1()
                                        .text_size(ui_text_size(12.))
                                        .child(tr("app.http.script_move_up"))
                                })
                                .disabled(!can_move_up)
                                .on_click({
                                    let owner = owner.clone();
                                    move |_, _, cx| {
                                        owner.update(cx, |this, cx| {
                                            this.http_script_move(
                                                tab_id,
                                                is_post,
                                                index,
                                                index - 1,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                            )
                            .item(
                                PopupMenuItem::element(move |_, _| {
                                    div()
                                        .debug_selector({
                                            let selector = move_down_selector.clone();
                                            move || selector.clone()
                                        })
                                        .px_2()
                                        .py_1()
                                        .text_size(ui_text_size(12.))
                                        .child(tr("app.http.script_move_down"))
                                })
                                .disabled(!can_move_down)
                                .on_click({
                                    let owner = owner.clone();
                                    move |_, _, cx| {
                                        owner.update(cx, |this, cx| {
                                            this.http_script_move(
                                                tab_id,
                                                is_post,
                                                index,
                                                index + 1,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                            )
                            .separator()
                            .item(if inline {
                                PopupMenuItem::new(tr("app.http.script_clear")).on_click({
                                    let owner = owner.clone();
                                    move |_, window, cx| {
                                        owner.update(cx, |this, cx| {
                                            this.http_script_clear_inline(
                                                tab_id, is_post, window, cx,
                                            );
                                        });
                                    }
                                })
                            } else {
                                PopupMenuItem::new(tr("app.http.script_remove")).on_click({
                                    let owner = owner.clone();
                                    move |_, _, cx| {
                                        owner.update(cx, |this, cx| {
                                            this.http_script_remove(tab_id, is_post, index, cx);
                                            cx.notify();
                                        });
                                    }
                                })
                            })
                        }
                    }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "http-script-row-toggle-{phase}-{}-{element_key}",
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

            // 展开区：自定义脚本直接编辑；脚本库条目可替换或打开脚本库。
            let expanded_panel = expanded.then(|| {
                if inline {
                    div().px_3().pb_3().child(
                        div()
                            .h(px(240.))
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.input_bg)
                            .p_2()
                            .font_family(crate::PLATFORM_MONOSPACE_FONT)
                            .child(Editor::new(&inline_editor).h_full()),
                    )
                } else {
                    let swap_selector =
                        format!("http-script-swap:{phase}:{}:{script_id}", tab_id.0);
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
                                    owner.update(cx, |this, cx| {
                                        this.http_script_replace(
                                            tab_id, is_post, index, id, cx,
                                        );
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
                            agent_surface::surface_button(
                                format!("http-script-manage-{phase}-{}", tab_id.0),
                                tr("app.http.script_library_manage"),
                                |this, window, cx| {
                                    this.http_script_library_open_modal(
                                        fluxdb_core::HttpScriptKind::Request,
                                        window,
                                        cx,
                                    );
                                },
                                cx,
                            )
                            .debug_selector({
                                let selector = format!("http-script-manage:{phase}:{}", tab_id.0);
                                move || selector.clone()
                            })
                            .small()
                            .ghost(),
                        )
                }
            });

            cards = cards.child(
                div()
                    .id(SharedString::from(format!(
                        "http-script-card-{phase}-{}-{element_key}",
                        tab_id.0
                    )))
                    .flex()
                    .flex_col()
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_alt)
                    .drag_over::<DraggedHttpScript>(move |style, _, _, _| style.bg(colors.hover))
                    .on_drop(cx.listener(move |this, drag: &DraggedHttpScript, _, cx| {
                        if drag.tab_id == tab_id && drag.is_post == is_post {
                            this.http_script_move(tab_id, is_post, drag.index, index, cx);
                        }
                        cx.stop_propagation();
                    }))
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
            .filter(|script| {
                script.kind == fluxdb_core::HttpScriptKind::Request
                    && !selected_ids.contains(&script.id.as_str())
            })
            .map(|script| (script.id.clone(), script.name.clone()))
            .collect();
        let has_entries = !entries.is_empty();
        let owner = cx.entity();
        let add_selector = format!("http-script-add:{phase}:{}", tab_id.0);
        // 工具栏的「添加」按钮；下拉里列脚本库条目，末尾固定「管理脚本库」入口。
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
        .outline()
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
                        owner.update(cx, |this, cx| {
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
            if !has_inline {
                let owner = owner.clone();
                let custom_selector = format!("http-script-add-custom:{phase}:{}", tab_id.0);
                menu = menu.separator().item(
                    PopupMenuItem::element(move |_, _| {
                        div()
                            .debug_selector({
                                let selector = custom_selector.clone();
                                move || selector.clone()
                            })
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
                                    .child(tr("app.http.script_custom")),
                            )
                    })
                    .on_click(move |_, window, cx| {
                        owner.update(cx, |this, cx| {
                            this.http_script_add_inline(tab_id, is_post, window, cx);
                        });
                    }),
                );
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
                        owner.update(cx, |this, cx| {
                            this.http_script_library_open_modal(
                                fluxdb_core::HttpScriptKind::Request,
                                window,
                                cx,
                            );
                        });
                    }
                }),
            )
        });
        let library_button = agent_surface::surface_button(
            format!("http-script-library-{phase}-{}", tab_id.0),
            tr("app.http.script_library_button"),
            |this, window, cx| {
                this.http_script_library_open_modal(
                    fluxdb_core::HttpScriptKind::Request,
                    window,
                    cx,
                );
            },
            cx,
        )
        .debug_selector({
            let selector = if is_post {
                format!("http-script-library-open:post:{}", tab_id.0)
            } else {
                "http-script-library-open".to_string()
            };
            move || selector.clone()
        })
        .small()
        .ghost();
        // 顶部工具栏：添加脚本、脚本库入口；下方是按执行顺序排列的条目。
        let toolbar = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(colors.border)
            .child(add_button)
            .child(div().flex_1())
            .child(library_button);
        let empty_state = selections.is_empty().then(|| {
            div()
                .py_6()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(tr("app.http.script_empty_hint")),
                )
                .child(
                    agent_surface::surface_button(
                        format!("http-script-empty-custom-{phase}-{}", tab_id.0),
                        tr("app.http.script_add_custom"),
                        move |this, window, cx| {
                            this.http_script_add_inline(tab_id, is_post, window, cx);
                        },
                        cx,
                    )
                    .small()
                    .outline(),
                )
        });
        let folder_hint = (!self
            .http_folder_script_sources(tab_id, is_post)
            .is_empty())
        .then(|| {
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(tr("app.http.script_folder_precedes"))
        });
        let order_hint = (!selections.is_empty()).then(|| {
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(tr("app.http.script_order_hint"))
        });
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .child(toolbar)
            .child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when_some(empty_state, |this, state| this.child(state))
                    .when(!selections.is_empty(), |this| this.child(cards))
                    .when_some(folder_hint, |this, hint| this.child(hint))
                    .when_some(order_hint, |this, hint| this.child(hint)),
            )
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

    /// 未自定义 Host 的请求跟随当前环境前置 URL；自定义 Host 保持不变。
    fn sync_http_host_inputs_to_active_env(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base = self.http_env_base_url(self.http_active_environment.as_deref());
        let tab_ids: Vec<TabId> = self.http_host_inputs.keys().copied().collect();
        for tab_id in tab_ids {
            let custom = self
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .and_then(|tab| match &tab.kind {
                    TabKind::HttpRequest(request) => request.host_override.clone(),
                    _ => None,
                })
                .is_some();
            if !custom && let Some(input) = self.http_host_inputs.get(&tab_id).cloned() {
                input.update(cx, |input, cx| input.set_value(base.clone(), window, cx));
            }
        }
    }

    /// 导入「已有请求」使用它保存的环境；环境已删除时回退当前环境。
    fn http_import_request_environment(
        &self,
        request: &fluxdb_core::SavedHttpRequest,
    ) -> Option<String> {
        request
            .environment_id
            .clone()
            .filter(|id| {
                self.controller
                    .state()
                    .settings
                    .http_environments
                    .iter()
                    .any(|env| &env.id == id)
            })
            .or_else(|| self.http_active_environment.clone())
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

    /// 把当前片段同步进「代码」分区的只读编辑器；片段或类型没变时不重复设置。
    ///
    /// 用编辑器而不是静态文本，是为了获得原生的拖选、复制与 ⌘A；行号也由编辑器绘制。
    fn http_code_input(
        &mut self,
        tab_id: TabId,
        snippets: &[HttpCodeSnippet],
        kind: HttpCodeSnippetKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        let code = snippets
            .iter()
            .find(|snippet| snippet.kind == kind)
            .or_else(|| snippets.first())
            .map(|snippet| snippet.code.as_str())
            .unwrap_or_default();
        let mut hasher = DefaultHasher::new();
        code.hash(&mut hasher);
        let sync_key = (kind, hasher.finish());
        let input = self
            .http_code_inputs
            .entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    let mut state = EditorState::new(window, cx)
                        .language(http_code_language(kind))
                        .line_number(true)
                        .searchable(false);
                    state.set_highlighter_factory(http_code_highlighter_factory(), cx);
                    state
                })
            })
            .clone();
        if self.http_code_input_sync.get(&tab_id) != Some(&sync_key) {
            input.update(cx, |state, cx| {
                state.set_highlighter(http_code_language(kind), cx);
                state.set_value(code, window, cx);
            });
            self.http_code_input_sync.insert(tab_id, sync_key);
        }
        input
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
            http_tokenize_url_input(&url, window, cx);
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
                        http_tokenize_url_input(input, window, cx);
                        cx.notify();
                    }
                    InputEvent::Change => {
                        this.http_mark_dirty(tab_id, cx);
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
        if !self.http_headers_subscriptions.contains_key(&tab_id) {
            let subscription = cx.subscribe_in(
                &headers,
                window,
                move |this: &mut NavicatMain, _input, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.http_mark_dirty(tab_id, cx);
                        cx.notify();
                    }
                },
            );
            self.http_headers_subscriptions.insert(tab_id, subscription);
        }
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
                        this.http_mark_dirty(tab_id, cx);
                        this.http_validate_body_json(tab_id, cx);
                    }
                },
            );
            self.http_body_validation_subscriptions
                .insert(tab_id, subscription);
            // default_value 不触发 Change，首次挂载要主动校验一次。
            self.http_validate_body_json(tab_id, cx);
        }
        // 内联脚本与请求一起渲染/保存；提前建实体，避免用户没打开脚本分区时保存丢源码。
        self.http_script_editor(tab_id, false, window, cx);
        self.http_script_editor(tab_id, true, window, cx);
        (url, headers, body)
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

    /// 当前请求所在文件夹（已保存请求优先，新建草稿读待保存位置）。
    fn http_tab_folder_id(&self, tab_id: TabId) -> Option<String> {
        self.http_tab_saved_id
            .get(&tab_id)
            .and_then(|id| {
                self.http_saved_requests
                    .iter()
                    .find(|request| &request.id == id)
            })
            .and_then(|request| request.folder_id.clone())
            .or_else(|| self.http_pending_folders.get(&tab_id).cloned().flatten())
    }

    /// 继承链：集合根级共享配置在最外层，后面是请求所在文件夹链。
    /// 导入「已有请求」没有标签页，也要复用同一条链。
    fn http_folder_inheritance_chain(&self, folder: Option<&str>) -> Vec<String> {
        let mut ids = vec![HTTP_ROOT_SETTINGS_ID.to_string()];
        ids.extend(
            http_folder_chain(&self.http_folders, folder)
                .into_iter()
                .map(|(id, _)| id),
        );
        ids
    }

    fn http_tab_inheritance_chain(&self, tab_id: TabId) -> Vec<String> {
        self.http_folder_inheritance_chain(self.http_tab_folder_id(tab_id).as_deref())
    }

    /// 父级共享变量：越靠近请求的文件夹覆盖越外层；环境变量随后覆盖全部。
    fn http_inherited_folder_variables_for(
        &self,
        chain: &[String],
    ) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();
        for folder_id in chain {
            let Some(settings) = self.http_folder_settings.get(folder_id) else {
                continue;
            };
            for (name, value) in parse_http_variable_lines(&settings.variables) {
                vars.insert(name, value);
            }
        }
        vars
    }

    fn http_inherited_folder_variables(&self, tab_id: TabId) -> BTreeMap<String, String> {
        self.http_inherited_folder_variables_for(&self.http_tab_inheritance_chain(tab_id))
    }

    /// 合并父级共享请求头：请求自身同名头优先，子文件夹覆盖父文件夹。
    fn http_inherited_headers_for(&self, chain: &[String], headers: &str) -> String {
        let request_headers = parse_http_header_lines(headers);
        let mut inherited: Vec<(String, String)> = Vec::new();
        for folder_id in chain {
            let Some(settings) = self.http_folder_settings.get(folder_id) else {
                continue;
            };
            for (name, value) in parse_http_header_lines(&settings.headers) {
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

    fn http_inherited_headers(&self, tab_id: TabId, headers: &str) -> String {
        self.http_inherited_headers_for(&self.http_tab_inheritance_chain(tab_id), headers)
    }

    /// 生成代码片段：优先用本次实际发送的请求（含脚本改写），否则用编辑区内容。
    fn http_code_snippets_for_request(
        &mut self,
        tab_id: TabId,
        request: &HttpRequestState,
        sent: Option<&HttpSentRequest>,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        body: &Entity<EditorState>,
        cx: &App,
    ) -> Vec<HttpCodeSnippet> {
        // 已发送过：代码分区展示线上真实请求，脚本新增/改写的头与正文都要出现。
        if let Some(sent) = sent {
            let method = HttpMethod::parse(&sent.method).unwrap_or(request.method);
            let headers = parse_http_header_lines(&sent.headers);
            return http_code_snippets(method, &sent.url, &headers, &sent.body);
        }
        let raw_url = url.read(cx).value().to_string();
        let full_url = if http_url_is_absolute(&raw_url) {
            raw_url
        } else {
            let host = self
                .http_host_inputs
                .get(&tab_id)
                .map(|input| input.read(cx).value().trim().to_string())
                .or_else(|| request.host_override.clone())
                .unwrap_or_default();
            if host.is_empty() {
                raw_url
            } else {
                http_join_host_path(&host, &raw_url)
            }
        };
        let body_kind = *self.http_body_kinds.entry(tab_id).or_default();
        let body_language = *self.http_body_languages.entry(tab_id).or_default();
        let body_fields = self.http_body_field_values(tab_id, cx);
        let body_text = body.read(cx).value().to_string();
        let (body, content_type) =
            http_body_payload(body_kind, body_language, &body_text, &body_fields);
        let body = if request.method.supports_body() {
            body
        } else {
            String::new()
        };
        let mut header_pairs = parse_http_header_lines(&headers.read(cx).value());
        // 与发送路径一致：只有 POST/PUT/PATCH 自动补 Content-Type。
        if !body.is_empty()
            && matches!(
                request.method,
                HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch
            )
            && !header_pairs
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            && let Some(content_type) = content_type
        {
            header_pairs.push(("Content-Type".to_string(), content_type));
        }
        let env_vars = match self.http_active_environment.clone() {
            Some(id) => self.http_env_values_for_send(&id),
            None => BTreeMap::new(),
        };
        let script_vars = BTreeMap::new();
        let vars = self.http_variable_values_for_send(tab_id, env_vars, &script_vars);
        let resolve = |text: &str| resolve_http_env_template_lossy(text, &vars);
        let url = resolve(&full_url);
        let headers: Vec<(String, String)> = header_pairs
            .into_iter()
            .map(|(name, value)| (resolve(&name), resolve(&value)))
            .collect();
        let body = resolve(&body);
        http_code_snippets(request.method, &url, &headers, &body)
    }

    /// 请求内容变化后标记未保存；已标记时不重复 dispatch。
    fn http_mark_dirty(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let dirty = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .is_some_and(|tab| tab.dirty);
        if dirty {
            return;
        }
        let event = self.dispatch(AppCommand::SetTabDirty { tab_id, dirty: true }, cx);
        self.apply_app_event(&event, cx);
    }

    fn http_clear_dirty(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let dirty = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .is_some_and(|tab| tab.dirty);
        if !dirty {
            return;
        }
        let event = self.dispatch(AppCommand::SetTabDirty { tab_id, dirty: false }, cx);
        self.apply_app_event(&event, cx);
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
        // 变量优先级：父级文件夹 < 环境 < 本请求已写入的脚本变量。
        let mut vars = self.http_inherited_folder_variables(tab_id);
        vars.extend(env_vars);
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
    ) -> ResolvedHttpSendResult {
        let env_vars = match self.http_active_environment.clone() {
            Some(id) => self.http_env_values_for_send(&id),
            None => BTreeMap::new(),
        };
        let vars = self.http_variable_values_for_send(tab_id, env_vars, script_vars);
        // 动态变量在同一请求内共享缓存：URL、路径值、正文里的 `{{$guid}}` 取同一个值。
        let mut dynamic_cache = std::collections::BTreeMap::new();
        // 未定义变量保留 `{{name}}` 字面量继续发送，界面已用红色提示。
        let mut resolve = |text: &str| {
            let env_resolved = resolve_http_env_template_lossy(text, &vars);
            fluxdb_app::resolve_http_dynamic_variables(&env_resolved, &mut dynamic_cache)
        };
        // 路径变量必须显式填写：空白时提示而不是把 `:name` 原样发出去。
        let names = http_path_variable_names(url);
        let mut path_values = std::collections::BTreeMap::new();
        let mut missing = Vec::new();
        for name in &names {
            let value = self
                .http_path_param_values
                .get(&(tab_id, name.clone()))
                .map(|param| param.value.clone())
                .unwrap_or_default();
            if value.trim().is_empty() {
                missing.push(name.clone());
                continue;
            }
            // 先整体解析值（允许 `{{env}}` / `{{$guid}}`），再按单个路径段编码。
            path_values.insert(name.clone(), http_encode_path_segment(&resolve(&value)));
        }
        if !missing.is_empty() {
            return Err(missing);
        }
        let url = http_apply_path_variables(url, &path_values);
        Ok((resolve(&url), resolve(headers), resolve(body), vars))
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
                            this.http_mark_dirty(tab_id, cx);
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
                            this.http_mark_dirty(tab_id, cx);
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

    /// 路径变量输入框：按 URL 里出现的 `:name` 惰性创建，值/说明写回内存表。
    fn http_path_param_rows(
        &mut self,
        tab_id: TabId,
        names: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<(String, Entity<InputState>, Entity<InputState>)> {
        let mut rows = Vec::with_capacity(names.len());
        for name in names {
            let entry = self
                .http_path_param_values
                .entry((tab_id, name.clone()))
                .or_insert_with(|| fluxdb_core::HttpPathParam {
                    name: name.clone(),
                    value: String::new(),
                    description: String::new(),
                });
            entry.name = name.clone();
            let default_value = entry.value.clone();
            let default_description = entry.description.clone();
            let (value, description) = self
                .http_path_param_inputs
                .entry((tab_id, name.clone()))
                .or_insert_with(|| {
                    let value = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(tr("app.http.path_value_placeholder"))
                            .default_value(default_value)
                    });
                    let description = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(tr("app.http.param_description"))
                            .default_value(default_description)
                    });
                    (value, description)
                })
                .clone();
            if !value.read(cx).focus_handle(cx).is_focused(window) {
                http_tokenize_input(&value, window, cx);
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = self
                .http_path_param_subscriptions
                .entry((tab_id, name.clone(), true))
            {
                let name_for_value = name.clone();
                let subscription = cx.subscribe_in(
                    &value,
                    window,
                    move |this: &mut NavicatMain, input, event: &InputEvent, window, cx| {
                        match event {
                            InputEvent::Focus => http_plain_input(input, window, cx),
                            InputEvent::Blur => http_tokenize_input(input, window, cx),
                            InputEvent::Change => {
                                let text = input.read(cx).value().to_string();
                                if let Some(param) = this
                                    .http_path_param_values
                                    .get_mut(&(tab_id, name_for_value.clone()))
                                {
                                    param.value = text;
                                }
                                this.http_mark_dirty(tab_id, cx);
                            }
                            _ => {}
                        }
                        cx.notify();
                    },
                );
                slot.insert(subscription);
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = self
                .http_path_param_subscriptions
                .entry((tab_id, name.clone(), false))
            {
                let name_for_description = name.clone();
                let subscription = cx.subscribe_in(
                    &description,
                    window,
                    move |this: &mut NavicatMain, input, event: &InputEvent, _window, cx| {
                        if matches!(event, InputEvent::Change) {
                            let text = input.read(cx).value().to_string();
                            if let Some(param) = this
                                .http_path_param_values
                                .get_mut(&(tab_id, name_for_description.clone()))
                            {
                                param.description = text;
                            }
                            this.http_mark_dirty(tab_id, cx);
                            cx.notify();
                        }
                    },
                );
                slot.insert(subscription);
            }
            rows.push((name.clone(), value, description));
        }
        rows
    }

    /// 当前 URL 需要的路径变量值；只保存 URL 里仍存在的 `:name`。
    fn http_path_params_for_save(
        &self,
        tab_id: TabId,
        url: &str,
        _cx: &App,
    ) -> Vec<fluxdb_core::HttpPathParam> {
        http_path_variable_names(url)
            .into_iter()
            .map(|name| {
                self.http_path_param_values
                    .get(&(tab_id, name.clone()))
                    .cloned()
                    .unwrap_or_else(|| fluxdb_core::HttpPathParam {
                        name,
                        value: String::new(),
                        description: String::new(),
                    })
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
                // 动态变量由发送层生成，界面不预先伪造值，也不标红。
                let missing = segment.missing && !fluxdb_app::http_is_dynamic_variable(&name);
                Some((name, (segment.text, missing)))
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
                                agent_surface::surface_button(
                                    "http-param-bulk-cancel",
                                    tr("app.common.cancel"),
                                    |this, _, cx| this.http_param_bulk_cancel(cx),
                                    cx,
                                )
                                .debug_selector(|| "http-param-bulk-cancel".to_string())
                                .small(),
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

    /// 打开文件夹共享配置：请求头、变量、鉴权与前后置脚本。
    fn http_folder_settings_open(
        &mut self,
        folder_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self
            .http_folder_settings
            .get(&folder_id)
            .cloned()
            .unwrap_or_default();
        let auth_kind = http_folder_auth_kind(&settings);
        let mut auth_fields = BTreeMap::new();
        for spec in http_auth_field_specs(auth_kind) {
            let value = settings
                .auth_fields
                .get(spec.key)
                .cloned()
                .unwrap_or_else(|| spec.default.to_string());
            let label = tr(spec.label);
            let entity = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(if spec.multiline { 4 } else { 2 })
                    .placeholder(label)
                    .default_value(value)
            });
            auth_fields.insert(spec.key, entity);
        }
        let header_rows = Self::http_folder_settings_rows(
            Self::http_parse_header_rows(&settings.headers),
            HttpFolderSettingsTab::Headers,
            window,
            cx,
        );
        let variable_rows = Self::http_folder_settings_rows(
            parse_http_variable_rows(&settings.variables),
            HttpFolderSettingsTab::Variables,
            window,
            cx,
        );
        self.http_folder_settings_modal = Some(HttpFolderSettingsDraft {
            folder_id,
            active_tab: HttpFolderSettingsTab::Headers,
            headers: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(5)
                    .placeholder(tr("app.http.folder_headers_placeholder"))
                    .default_value(settings.headers)
            }),
            variables: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(5)
                    .placeholder(tr("app.http.folder_variables_placeholder"))
                    .default_value(settings.variables)
            }),
            header_rows,
            variable_rows,
            headers_raw: false,
            variables_raw: false,
            pre_source: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(5)
                    .placeholder(tr("app.http.folder_scripts_placeholder"))
                    .default_value(settings.pre_request_source)
            }),
            post_source: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(5)
                    .placeholder(tr("app.http.folder_scripts_placeholder"))
                    .default_value(settings.post_response_source)
            }),
            script_post: false,
            auth_kind,
            auth_fields,
        });
        cx.notify();
    }

    /// 表格行输入框；占位文案按请求头 / 变量区分。
    fn http_folder_settings_row(
        key: String,
        value: String,
        enabled: bool,
        tab: HttpFolderSettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> HttpFolderSettingsRow {
        let (key_placeholder, value_placeholder) = match tab {
            HttpFolderSettingsTab::Headers => (
                "app.http.header_key_placeholder",
                "app.http.header_value_placeholder",
            ),
            _ => (
                "app.http.var_name_placeholder",
                "app.http.var_value_placeholder",
            ),
        };
        HttpFolderSettingsRow {
            enabled,
            key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(key_placeholder))
                    .default_value(key)
            }),
            value: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr(value_placeholder))
                    .default_value(value)
            }),
        }
    }

    fn http_folder_settings_rows(
        parsed: Vec<(String, String, bool)>,
        tab: HttpFolderSettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<HttpFolderSettingsRow> {
        parsed
            .into_iter()
            .map(|(key, value, enabled)| {
                Self::http_folder_settings_row(key, value, enabled, tab, window, cx)
            })
            .collect()
    }

    /// 表格行写回原始文本；停用行用 `#` 前缀，发送解析会跳过。
    fn http_folder_settings_rows_text(
        rows: &[HttpFolderSettingsRow],
        headers: bool,
        cx: &App,
    ) -> String {
        let mut lines = Vec::new();
        for row in rows {
            let key = row.key.read(cx).value().trim().to_string();
            if key.is_empty() {
                continue;
            }
            let value = row.value.read(cx).value().to_string();
            let line = if headers {
                format!("{key}: {value}")
            } else {
                format!("{key}={value}")
            };
            lines.push(if row.enabled {
                line
            } else {
                format!("# {line}")
            });
        }
        lines.join("\n")
    }

    fn http_folder_settings_add_row(
        &mut self,
        tab: HttpFolderSettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = Self::http_folder_settings_row(
            String::new(),
            String::new(),
            true,
            tab,
            window,
            cx,
        );
        let Some(draft) = self.http_folder_settings_modal.as_mut() else {
            return;
        };
        match tab {
            HttpFolderSettingsTab::Headers => draft.header_rows.push(row),
            HttpFolderSettingsTab::Variables => draft.variable_rows.push(row),
            _ => {}
        }
        cx.notify();
    }

    fn http_folder_settings_remove_row(
        &mut self,
        tab: HttpFolderSettingsTab,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.http_folder_settings_modal.as_mut() else {
            return;
        };
        match tab {
            HttpFolderSettingsTab::Headers if index < draft.header_rows.len() => {
                draft.header_rows.remove(index);
            }
            HttpFolderSettingsTab::Variables if index < draft.variable_rows.len() => {
                draft.variable_rows.remove(index);
            }
            _ => return,
        }
        cx.notify();
    }

    /// 表格 / 批量文本互切；进入批量态前先把当前行写回文本。
    fn http_folder_settings_toggle_raw(
        &mut self,
        tab: HttpFolderSettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut draft) = self.http_folder_settings_modal.clone() else {
            return;
        };
        match tab {
            HttpFolderSettingsTab::Headers => {
                if draft.headers_raw {
                    let text = draft.headers.read(cx).value().to_string();
                    draft.header_rows = Self::http_folder_settings_rows(
                        Self::http_parse_header_rows(&text),
                        tab,
                        window,
                        cx,
                    );
                    draft.headers_raw = false;
                } else {
                    let text = Self::http_folder_settings_rows_text(&draft.header_rows, true, cx);
                    draft
                        .headers
                        .update(cx, |input, cx| input.set_value(text, window, cx));
                    draft.headers_raw = true;
                }
            }
            HttpFolderSettingsTab::Variables => {
                if draft.variables_raw {
                    let text = draft.variables.read(cx).value().to_string();
                    draft.variable_rows = Self::http_folder_settings_rows(
                        parse_http_variable_rows(&text),
                        tab,
                        window,
                        cx,
                    );
                    draft.variables_raw = false;
                } else {
                    let text = Self::http_folder_settings_rows_text(&draft.variable_rows, false, cx);
                    draft
                        .variables
                        .update(cx, |input, cx| input.set_value(text, window, cx));
                    draft.variables_raw = true;
                }
            }
            _ => return,
        }
        self.http_folder_settings_modal = Some(draft);
        cx.notify();
    }

    fn http_folder_settings_tab(
        &self,
        tab: HttpFolderSettingsTab,
        label: SharedString,
        count: Option<String>,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self
            .http_folder_settings_modal
            .as_ref()
            .is_some_and(|draft| draft.active_tab == tab);
        div()
            .id(SharedString::from(format!(
                "http-folder-settings-tab-{}",
                tab.as_str()
            )))
            .debug_selector({
                let selector = format!("http-folder-settings-tab:{}", tab.as_str());
                move || selector.clone()
            })
            .h(px(30.))
            .px_3()
            .flex()
            .items_center()
            .cursor_pointer()
            .border_b_2()
            .text_size(ui_text_size(12.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .when(active, |this| {
                this.border_color(colors.info).text_color(colors.text)
            })
            .when(!active, |this| {
                this.border_color(gpui::transparent_black())
                    .text_color(colors.muted)
                    .hover(move |style| style.text_color(colors.text))
            })
            .child(label)
            .when_some(count, |this, count| {
                this.child(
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
                        .child(SharedString::from(count)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(draft) = this.http_folder_settings_modal.as_mut() {
                        draft.active_tab = tab;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    /// 把脚本库源码追加到当前阶段的共享脚本末尾；已有内容时用空行分隔。
    fn http_folder_settings_insert_script(
        &mut self,
        post: bool,
        source: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.http_folder_settings_modal.as_ref() else {
            return;
        };
        let editor = if post {
            draft.post_source.clone()
        } else {
            draft.pre_source.clone()
        };
        let current = editor.read(cx).value().to_string();
        let next = if current.trim().is_empty() {
            source
        } else {
            format!("{}\n\n{}", current.trim_end(), source)
        };
        editor.update(cx, |state, cx| state.set_value(next, window, cx));
        cx.notify();
    }

    /// 文件夹设置表格行：启用开关、键、值、删除。
    fn http_folder_settings_table_row(
        &self,
        tab: HttpFolderSettingsTab,
        index: usize,
        row: &HttpFolderSettingsRow,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let tab_key = tab.as_str();
        let row_selector = format!("http-folder-settings-row:{tab_key}:{index}");
        let key_selector = format!("http-folder-settings-key:{tab_key}:{index}");
        let value_selector = format!("http-folder-settings-value:{tab_key}:{index}");
        let remove_selector = format!("http-folder-settings-remove:{tab_key}:{index}");
        let dim = !row.enabled;
        div()
            .id(SharedString::from(format!(
                "http-folder-settings-row-{tab_key}-{index}"
            )))
            .debug_selector(move || row_selector.clone())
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
                            "http-folder-settings-check-{tab_key}-{index}"
                        )))
                        .checked(row.enabled)
                        .on_click(cx.listener(move |this, checked, _, cx| {
                            if let Some(modal) = this.http_folder_settings_modal.as_mut() {
                                let rows = match tab {
                                    HttpFolderSettingsTab::Headers => &mut modal.header_rows,
                                    HttpFolderSettingsTab::Variables => &mut modal.variable_rows,
                                    _ => return,
                                };
                                if let Some(row) = rows.get_mut(index) {
                                    row.enabled = *checked;
                                }
                            }
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .w(px(200.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .items_center()
                    .border_r_1()
                    .border_color(colors.border_soft)
                    .when(dim, |this| this.opacity(0.55))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .debug_selector(move || key_selector.clone())
                            .child(
                                Input::new(&row.key)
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
                    .font_family(crate::PLATFORM_MONOSPACE_FONT)
                    .when(dim, |this| this.opacity(0.55))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .debug_selector(move || value_selector.clone())
                            .child(
                                Input::new(&row.value)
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
                            "http-folder-settings-remove-{tab_key}-{index}"
                        )))
                        .debug_selector(move || remove_selector.clone())
                        .xsmall()
                        .ghost()
                        .tooltip(tr("app.http.delete"))
                        .child(app_icon(AppIcon::Trash, 13., colors.muted))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.http_folder_settings_remove_row(tab, index, cx);
                        })),
                    ),
            )
    }

    /// 请求头 / 变量表格：表头、数据行、底部添加行。
    fn http_folder_settings_table(
        &self,
        tab: HttpFolderSettingsTab,
        rows: &[HttpFolderSettingsRow],
        key_label: SharedString,
        add_label: SharedString,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let tab_key = tab.as_str();
        let bulk = agent_surface::surface_button_content(
            format!("http-folder-settings-bulk-{tab_key}"),
            tr("app.http.raw"),
            move |this, window, cx| {
                this.http_folder_settings_toggle_raw(tab, window, cx);
            },
            cx,
        )
        .debug_selector(move || format!("http-folder-settings-bulk:{tab_key}"))
        .xsmall()
        .ghost()
        .tooltip(tr("app.http.raw"))
        .child(app_icon(AppIcon::AlignLeft, 13., colors.muted));
        let mut table = div()
            .flex()
            .flex_col()
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.input_bg)
            .overflow_hidden()
            .child(
                div()
                    .h(px(32.))
                    .flex()
                    .items_center()
                    .bg(colors.panel_alt)
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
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
                            .w(px(200.))
                            .flex_none()
                            .h_full()
                            .flex()
                            .items_center()
                            .px_2()
                            .border_r_1()
                            .border_color(colors.border_soft)
                            .child(key_label),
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
                            .justify_center()
                            .child(bulk),
                    ),
            );
        for (index, row) in rows.iter().enumerate() {
            table = table.child(self.http_folder_settings_table_row(tab, index, row, colors, cx));
        }
        let add_selector = format!("http-folder-settings-add:{tab_key}");
        table.child(
            div()
                .id(SharedString::from(format!(
                    "http-folder-settings-add-{tab_key}"
                )))
                .debug_selector(move || add_selector.clone())
                .h(px(34.))
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .border_t_1()
                .border_color(colors.border_soft)
                .cursor_pointer()
                .text_size(ui_text_size(11.5))
                .text_color(colors.muted)
                .hover(move |style| style.bg(colors.hover).text_color(colors.text))
                .child(app_icon(AppIcon::Plus, 13., colors.muted))
                .child(add_label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.http_folder_settings_add_row(tab, window, cx);
                    }),
                ),
        )
    }

    /// 脚本阶段导航项：请求前 / 响应后。
    fn http_folder_settings_phase(
        &self,
        post: bool,
        label: SharedString,
        filled: bool,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self
            .http_folder_settings_modal
            .as_ref()
            .is_some_and(|draft| draft.script_post == post);
        let phase = if post { "post" } else { "pre" };
        let selector = format!("http-folder-settings-phase:{phase}");
        div()
            .id(SharedString::from(format!(
                "http-folder-settings-phase-{phase}"
            )))
            .debug_selector(move || selector.clone())
            .h(px(32.))
            .px_2()
            .rounded(colors.radius)
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .text_size(ui_text_size(12.))
            .when(active, |this| {
                this.bg(colors.panel_bg)
                    .text_color(colors.text)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
            })
            .when(!active, |this| {
                this.text_color(colors.muted)
                    .hover(move |style| style.bg(colors.hover))
            })
            .child(label)
            .when(filled, |this| {
                this.child(
                    div()
                        .ml_auto()
                        .size(px(6.))
                        .rounded_full()
                        .bg(colors.success),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(draft) = this.http_folder_settings_modal.as_mut() {
                        draft.script_post = post;
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    fn http_folder_settings_cancel(&mut self, cx: &mut Context<Self>) {
        self.http_folder_settings_modal = None;
        cx.notify();
    }

    fn http_folder_settings_save(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.http_folder_settings_modal.clone() else {
            return;
        };
        let headers = if modal.headers_raw {
            modal.headers.read(cx).value().to_string()
        } else {
            Self::http_folder_settings_rows_text(&modal.header_rows, true, cx)
        };
        let variables = if modal.variables_raw {
            modal.variables.read(cx).value().to_string()
        } else {
            Self::http_folder_settings_rows_text(&modal.variable_rows, false, cx)
        };
        let settings = fluxdb_core::HttpFolderSettings {
            headers,
            variables,
            auth_kind: modal.auth_kind.as_str().to_string(),
            // 只保存当前鉴权类型的字段，切换后旧类型的凭据不再写入存储。
            auth_fields: http_auth_field_specs(modal.auth_kind)
                .iter()
                .filter_map(|spec| {
                    modal
                        .auth_fields
                        .get(spec.key)
                        .map(|input| (spec.key.to_string(), input.read(cx).value().to_string()))
                })
                .collect(),
            pre_request_source: modal.pre_source.read(cx).value().to_string(),
            post_response_source: modal.post_source.read(cx).value().to_string(),
        };
        if let Err(error) = self
            .storage
            .save_http_folder_settings(&modal.folder_id, &settings)
        {
            self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
            tracing::warn!(error = %error, "保存 API 文件夹设置失败");
            return;
        }
        self.http_folder_settings
            .insert(modal.folder_id, settings);
        self.http_folder_settings_modal = None;
        self.show_message(tr("app.http.folder_settings_saved"), AppMessageKind::Info, cx);
        cx.notify();
    }

    fn http_folder_settings_modal(
        &mut self,
        colors: UiColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // 切换鉴权类型后按需补建字段输入框；已填写的同名字段保留。
        let Some(mut draft) = self.http_folder_settings_modal.clone() else {
            return div();
        };
        for spec in http_auth_field_specs(draft.auth_kind) {
            if let std::collections::btree_map::Entry::Vacant(entry) =
                draft.auth_fields.entry(spec.key)
            {
                let value = self
                    .http_folder_settings
                    .get(&draft.folder_id)
                    .and_then(|settings| settings.auth_fields.get(spec.key))
                    .cloned()
                    .unwrap_or_else(|| spec.default.to_string());
                let label = tr(spec.label);
                entry.insert(cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(if spec.multiline { 4 } else { 2 })
                        .placeholder(label)
                        .default_value(value)
                }));
            }
        }
        self.http_folder_settings_modal = Some(draft.clone());

        let current_label = http_auth_kinds()
            .iter()
            .find(|(value, _)| *value == draft.auth_kind)
            .map(|(_, label)| tr(label))
            .unwrap_or_default();
        let owner = cx.entity();
        let auth_trigger = Button::new("http-folder-auth-kind-trigger")
            .debug_selector(|| "http-folder-auth-kind-trigger".to_string())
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
                    let selected = value == draft.auth_kind;
                    let item_selector = format!("http-folder-auth-kind:{}", value.as_str());
                    menu = menu.item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .debug_selector({
                                    let item_selector = item_selector.clone();
                                    move || item_selector.clone()
                                })
                                .w_full()
                                .px_2()
                                .py_1p5()
                                .text_size(ui_text_size(12.))
                                .when(selected, |this| {
                                    this.font_weight(gpui::FontWeight::SEMIBOLD)
                                })
                                .child(label.clone())
                        })
                        .on_click(move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                if let Some(modal) = this.http_folder_settings_modal.as_mut() {
                                    modal.auth_kind = value;
                                }
                                cx.notify();
                            });
                        }),
                    );
                }
                menu
            });
        let hint = |text: SharedString| {
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(text)
        };
        let field = |entity: &Entity<TextareaState>, height: f32| {
            div()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .font_family(crate::PLATFORM_MONOSPACE_FONT)
                .child(Textarea::new(entity).h(px(height)))
        };

        let title = if draft.folder_id == HTTP_ROOT_SETTINGS_ID {
            tr("app.http.collection_settings")
        } else {
            tr("app.http.folder_settings")
        };
        let path = if draft.folder_id == HTTP_ROOT_SETTINGS_ID {
            String::new()
        } else {
            http_folder_path(&self.http_folders, Some(&draft.folder_id))
        };

        let header_count = draft
            .header_rows
            .iter()
            .filter(|row| row.enabled && !row.key.read(cx).value().trim().is_empty())
            .count();
        let variable_count = draft
            .variable_rows
            .iter()
            .filter(|row| row.enabled && !row.key.read(cx).value().trim().is_empty())
            .count();
        let pre_filled = !draft.pre_source.read(cx).value().trim().is_empty();
        let post_filled = !draft.post_source.read(cx).value().trim().is_empty();
        let script_count = usize::from(pre_filled) + usize::from(post_filled);

        let headers_table = Self::http_folder_settings_table(
            self,
            HttpFolderSettingsTab::Headers,
            &draft.header_rows,
            tr("app.http.header_name"),
            tr("app.http.header_add"),
            colors,
            cx,
        );
        let variables_table = Self::http_folder_settings_table(
            self,
            HttpFolderSettingsTab::Variables,
            &draft.variable_rows,
            tr("app.http.var_name"),
            tr("app.http.var_add"),
            colors,
            cx,
        );

        let headers_panel = if draft.headers_raw {
            let table_button = agent_surface::surface_button(
                "http-folder-settings-table-headers",
                tr("app.http.header_table"),
                |this, window, cx| {
                    this.http_folder_settings_toggle_raw(
                        HttpFolderSettingsTab::Headers,
                        window,
                        cx,
                    );
                },
                cx,
            )
            .debug_selector(|| "http-folder-settings-table:headers".to_string())
            .xsmall()
            .ghost();
            div()
                .debug_selector(|| "http-folder-settings-headers".to_string())
                .flex()
                .flex_col()
                .gap_2()
                .h_full()
                .min_h(px(0.))
                .child(
                    div()
                        .h(px(30.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(hint(tr("app.http.folder_headers_hint")))
                        .child(table_button),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.input_bg)
                        .font_family(crate::PLATFORM_MONOSPACE_FONT)
                        .child(Textarea::new(&draft.headers).h_full()),
                )
        } else {
            div()
                .debug_selector(|| "http-folder-settings-headers".to_string())
                .flex()
                .flex_col()
                .gap_2()
                .h_full()
                .min_h(px(0.))
                .child(
                    div()
                        .id("http-folder-settings-headers-scroll")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .child(headers_table),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(ui_text_size(10.5))
                        .text_color(colors.muted)
                        .child(tr("app.http.headers_note")),
                )
        };
        let variables_panel = if draft.variables_raw {
            let table_button = agent_surface::surface_button(
                "http-folder-settings-table-variables",
                tr("app.http.header_table"),
                |this, window, cx| {
                    this.http_folder_settings_toggle_raw(
                        HttpFolderSettingsTab::Variables,
                        window,
                        cx,
                    );
                },
                cx,
            )
            .debug_selector(|| "http-folder-settings-table:variables".to_string())
            .xsmall()
            .ghost();
            div()
                .debug_selector(|| "http-folder-settings-variables".to_string())
                .flex()
                .flex_col()
                .gap_2()
                .h_full()
                .min_h(px(0.))
                .child(
                    div()
                        .h(px(30.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(hint(tr("app.http.folder_variables_hint")))
                        .child(table_button),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(px(0.))
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.input_bg)
                        .font_family(crate::PLATFORM_MONOSPACE_FONT)
                        .child(Textarea::new(&draft.variables).h_full()),
                )
        } else {
            div()
                .debug_selector(|| "http-folder-settings-variables".to_string())
                .flex()
                .flex_col()
                .gap_2()
                .h_full()
                .min_h(px(0.))
                .child(
                    div()
                        .id("http-folder-settings-variables-scroll")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .child(variables_table),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(ui_text_size(10.5))
                        .text_color(colors.muted)
                        .child(tr("app.http.variables_note")),
                )
        };

        let auth_is_inherit = draft.auth_kind == HttpAuthKind::Inherit;
        let auth_is_none = draft.auth_kind == HttpAuthKind::None;
        let auth_right = if auth_is_inherit || auth_is_none {
            let (empty_title, empty_text) = if auth_is_inherit {
                (
                    tr("app.http.auth.inherit"),
                    tr("app.http.auth.help_inherit"),
                )
            } else {
                (
                    tr("app.http.auth.none_title"),
                    tr("app.http.auth.none_hint"),
                )
            };
            div()
                .id("http-folder-settings-auth-empty")
                .flex_1()
                .min_w(px(0.))
                .border_l_1()
                .border_color(colors.border)
                .p_6()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .max_w(px(360.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .size(px(56.))
                                .rounded(colors.radius_lg)
                                .bg(colors.panel_alt)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(app_icon(AppIcon::Key, 24., colors.muted)),
                        )
                        .child(
                            div()
                                .text_size(ui_text_size(14.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(empty_title),
                        )
                        .child(hint(empty_text)),
                )
        } else {
            let mut form = div().w_full().max_w(px(520.)).flex().flex_col().gap_3();
            for spec in http_auth_field_specs(draft.auth_kind) {
                let Some(input) = draft.auth_fields.get(spec.key) else {
                    continue;
                };
                let field_selector = format!("http-folder-auth-field:{}", spec.key);
                form = form.child(
                    div()
                        .debug_selector(move || field_selector.clone())
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(hint(tr(spec.label)))
                        .child(field(input, if spec.multiline { 90. } else { 44. })),
                );
            }
            div()
                .id("http-folder-settings-auth-scroll")
                .flex_1()
                .min_w(px(0.))
                .border_l_1()
                .border_color(colors.border)
                .p_6()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .child(form)
        };
        let auth_panel = div()
            .debug_selector(|| "http-folder-settings-auth".to_string())
            .h_full()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.input_bg)
                    .overflow_hidden()
                    .child(
                        div()
                            .w(px(280.))
                            .flex_none()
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
                            .child(auth_trigger)
                            .child(hint(tr(http_auth_help_key(draft.auth_kind)))),
                    )
                    .child(auth_right),
            );

        let script_entries: Vec<(String, String, String)> = self
            .http_scripts
            .iter()
            .filter(|script| script.kind == fluxdb_core::HttpScriptKind::Request)
            .map(|script| {
                (
                    script.id.clone(),
                    script.name.clone(),
                    script.source.clone(),
                )
            })
            .collect();
        let has_script_entries = !script_entries.is_empty();
        let script_phase = if draft.script_post { "post" } else { "pre" };
        let script_owner = cx.entity();
        let library_button = Button::new("http-folder-settings-script-library")
            .debug_selector(|| "http-folder-settings-script-library".to_string())
            .label(tr("app.http.script_library_button"))
            .small()
            .ghost()
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let mut menu = menu.min_w(px(240.));
                for (script_id, name, source) in &script_entries {
                    let owner = script_owner.clone();
                    let script_id = script_id.clone();
                    let source = source.clone();
                    let name = name.clone();
                    let item_selector =
                        format!("http-folder-settings-script:{script_phase}:{script_id}");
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
                        .on_click(move |_, window, cx| {
                            let source = source.clone();
                            owner.update(cx, |this, cx| {
                                this.http_folder_settings_insert_script(
                                    script_phase == "post",
                                    source,
                                    window,
                                    cx,
                                );
                            });
                        }),
                    );
                }
                if !has_script_entries {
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
                menu
            });

        let scripts_panel = div()
            .debug_selector(|| "http-folder-settings-scripts".to_string())
            .h_full()
            .min_h(px(0.))
            .flex()
            .rounded(colors.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.panel_bg)
            .overflow_hidden()
            .child(
                div()
                    .w(px(150.))
                    .flex_none()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .bg(colors.panel_alt)
                    .border_r_1()
                    .border_color(colors.border)
                    .child(Self::http_folder_settings_phase(
                        self,
                        false,
                        tr("app.http.scripts_pre"),
                        pre_filled,
                        colors,
                        cx,
                    ))
                    .child(Self::http_folder_settings_phase(
                        self,
                        true,
                        tr("app.http.scripts_post"),
                        post_filled,
                        colors,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .h(px(24.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(ui_text_size(10.5))
                                    .text_color(colors.muted)
                                    .child(div().size(px(6.)).rounded_full().bg(colors.success))
                                    .child(tr("app.http.scripts_runtime")),
                            )
                            .child(div().flex_1())
                            .child(library_button),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.input_bg)
                            .font_family(crate::PLATFORM_MONOSPACE_FONT)
                            .child(
                                Textarea::new(if draft.script_post {
                                    &draft.post_source
                                } else {
                                    &draft.pre_source
                                })
                                .h_full(),
                            ),
                    ),
            );

        let content = match draft.active_tab {
            HttpFolderSettingsTab::Headers => headers_panel,
            HttpFolderSettingsTab::Variables => variables_panel,
            HttpFolderSettingsTab::Auth => auth_panel,
            HttpFolderSettingsTab::Scripts => scripts_panel,
        };
        let auth_count = (draft.auth_kind == HttpAuthKind::Inherit)
            .then(|| tr("app.http.auth.inherit_short").to_string());
        let tabs = div()
            .h(px(34.))
            .flex_none()
            .px_2()
            .flex()
            .items_stretch()
            .border_b_1()
            .border_color(colors.border)
            .child(Self::http_folder_settings_tab(
                self,
                HttpFolderSettingsTab::Headers,
                tr("app.http.headers"),
                Some(header_count.to_string()),
                colors,
                cx,
            ))
            .child(Self::http_folder_settings_tab(
                self,
                HttpFolderSettingsTab::Variables,
                tr("app.http.variables"),
                Some(variable_count.to_string()),
                colors,
                cx,
            ))
            .child(Self::http_folder_settings_tab(
                self,
                HttpFolderSettingsTab::Auth,
                tr("app.http.headers_auth"),
                auth_count,
                colors,
                cx,
            ))
            .child(Self::http_folder_settings_tab(
                self,
                HttpFolderSettingsTab::Scripts,
                tr("app.http.scripts"),
                Some(script_count.to_string()),
                colors,
                cx,
            ));
        let header = div()
            .h(px(52.))
            .flex_none()
            .px_4()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(ui_text_size(14.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .when(!path.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(SharedString::from(path)),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "http-folder-settings-close".to_string())
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded(colors.radius)
                    .hover(move |style| style.bg(colors.hover))
                    .child(app_icon(AppIcon::Close, 14., colors.muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.http_folder_settings_cancel(cx)),
                    ),
            );
        let footer = div()
            .h(px(60.))
            .flex_none()
            .px_4()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .child(
                agent_surface::surface_button(
                    "http-folder-settings-cancel",
                    tr("app.common.cancel"),
                    |this, _, cx| this.http_folder_settings_cancel(cx),
                    cx,
                )
                .small(),
            )
            .child(
                Button::new("http-folder-settings-save")
                    .debug_selector(|| "http-folder-settings-save".to_string())
                    .label(tr("app.http.save"))
                    .small()
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| this.http_folder_settings_save(cx))),
            );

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
                    .w(px(860.))
                    .h(px(600.))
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
                    .child(header)
                    .child(tabs)
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .p_4()
                            .flex()
                            .flex_col()
                            .child(content),
                    )
                    .child(footer),
            )
    }

    fn http_export_modal(
        &mut self,
        colors: UiColors,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(draft) = self.http_export_modal.clone() else {
            return div();
        };
        let title = self.http_export_title(draft.folder.as_deref());
        let query = draft.search.read(cx).value().to_string();
        let visible = self.http_export_visible_requests(&query);
        let all_ids: Vec<String> = self
            .http_saved_requests
            .iter()
            .filter(|request| !request.is_websocket())
            .map(|request| request.id.clone())
            .collect();
        let total = all_ids.len();
        let selected_count = draft.selected.len();
        let all_selected = total > 0 && all_ids.iter().all(|id| draft.selected.contains(id));
        let all_partial = selected_count > 0 && !all_selected;

        let format_cards = div()
            .flex()
            .gap_2()
            .child(self.http_export_format_card(
                HttpExportFormat::OpenApi31,
                draft.format == HttpExportFormat::OpenApi31,
                colors,
                cx,
            ))
            .child(self.http_export_format_card(
                HttpExportFormat::OpenApi30,
                draft.format == HttpExportFormat::OpenApi30,
                colors,
                cx,
            ))
            .child(self.http_export_format_card(
                HttpExportFormat::Swagger2,
                draft.format == HttpExportFormat::Swagger2,
                colors,
                cx,
            ))
            .child(self.http_export_format_card(
                HttpExportFormat::Postman,
                draft.format == HttpExportFormat::Postman,
                colors,
                cx,
            ))
            .child(self.http_export_format_card(
                HttpExportFormat::Html,
                draft.format == HttpExportFormat::Html,
                colors,
                cx,
            ));

        let scope_label: SharedString = if selected_count == 0 {
            tr("app.http.export_select_none")
        } else {
            tr("app.http.export_selected")
                .replace("%{count}", &selected_count.to_string())
                .into()
        };
        let scope_trigger = div()
            .id("http-export-scope-trigger")
            .debug_selector(|| "http-export-scope-trigger".to_string())
            .h(px(34.))
            .w_full()
            .border_1()
            .border_color(if draft.dropdown_open {
                colors.info
            } else {
                colors.border
            })
            .bg(colors.input_bg)
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .cursor_pointer()
            .when(draft.dropdown_open, |this| this.rounded_t(colors.radius))
            .when(!draft.dropdown_open, |this| this.rounded(colors.radius))
            .child(app_icon(AppIcon::List, 14., colors.muted))
            .child(div().text_size(ui_text_size(12.)).child(scope_label))
            .child(div().flex_1())
            .child(app_icon(
                if draft.dropdown_open {
                    AppIcon::ChevronUp
                } else {
                    AppIcon::ChevronDown
                },
                14.,
                colors.muted,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(draft) = this.http_export_modal.as_mut() {
                        draft.dropdown_open = !draft.dropdown_open;
                    }
                    cx.notify();
                }),
            );

        let all_ids_for_toggle = all_ids.clone();
        let toolbar = div()
            .h(px(38.))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(colors.panel_alt)
            .border_b_1()
            .border_color(colors.border_soft)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(26.))
                    .px_2()
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.input_bg)
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(app_icon(AppIcon::Search, 13., colors.muted))
                    .child(
                        Input::new(&draft.search)
                            .h(px(24.))
                            .border_0()
                            .bg(gpui::transparent_black()),
                    ),
            )
            .child(http_export_checkbox(
                "http-export-select-all".to_string(),
                all_selected,
                all_partial,
                colors,
                cx,
                move |this, cx| {
                    if let Some(draft) = this.http_export_modal.as_mut() {
                        for id in &all_ids_for_toggle {
                            if all_selected {
                                draft.selected.remove(id);
                            } else {
                                draft.selected.insert(id.clone());
                            }
                        }
                    }
                    cx.notify();
                },
            ))
            .child(
                div()
                    .text_size(ui_text_size(11.))
                    .child(tr("app.http.export_select_all")),
            )
            .child(
                div()
                    .text_size(ui_text_size(10.5))
                    .text_color(colors.muted)
                    .child(SharedString::from(format!(
                        "{} / {}",
                        selected_count, total
                    ))),
            );

        let root_ids = all_ids.clone();
        let root_row = div()
            .h(px(30.))
            .flex()
            .items_center()
            .gap_2()
            .pl(px(8.))
            .pr_2()
            .rounded(colors.radius)
            .child(div().size(px(18.)).flex_none())
            .child(http_export_checkbox(
                "http-export-check:root".to_string(),
                all_selected,
                all_partial,
                colors,
                cx,
                move |this, cx| {
                    if let Some(draft) = this.http_export_modal.as_mut() {
                        for id in &root_ids {
                            if all_selected {
                                draft.selected.remove(id);
                            } else {
                                draft.selected.insert(id.clone());
                            }
                        }
                    }
                    cx.notify();
                },
            ))
            .child(app_icon(AppIcon::Folder, 14., colors.muted))
            .child(
                div()
                    .text_size(ui_text_size(12.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(tr("app.http.export_all")),
            )
            .child(
                div()
                    .text_size(ui_text_size(10.5))
                    .text_color(colors.muted)
                    .child(SharedString::from(format!("({total})"))),
            );

        let mut tree = div()
            .id("http-export-tree")
            .max_h(px(252.))
            .overflow_y_scroll()
            .py_1()
            .child(root_row);
        if visible.is_empty() {
            tree = tree.child(
                div()
                    .py_4()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .text_center()
                    .child(tr("app.http.export_empty_search")),
            );
        } else {
            for row in self.http_export_tree_rows(None, &draft, &visible, colors, cx) {
                tree = tree.child(row);
            }
        }

        let scope_panel = draft.dropdown_open.then(|| {
            div()
                .border_l_1()
                .border_r_1()
                .border_b_1()
                .border_color(colors.info)
                .rounded_b(colors.radius)
                .bg(colors.input_bg)
                .overflow_hidden()
                .child(toolbar)
                .child(tree)
        });

        let file_section = draft.format.supports_file_format().then(|| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(tr("app.http.export_file_format")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_4()
                        .child(
                            Radio::new("http-export-file:json")
                                .debug_selector(|| "http-export-file:json".to_string())
                                .label("JSON")
                                .checked(draft.file_format == HttpExportFileFormat::Json)
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    if *checked
                                        && let Some(draft) = this.http_export_modal.as_mut()
                                    {
                                        draft.file_format = HttpExportFileFormat::Json;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Radio::new("http-export-file:yaml")
                                .debug_selector(|| "http-export-file:yaml".to_string())
                                .label("YAML")
                                .checked(draft.file_format == HttpExportFileFormat::Yaml)
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    if *checked
                                        && let Some(draft) = this.http_export_modal.as_mut()
                                    {
                                        draft.file_format = HttpExportFileFormat::Yaml;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
        });

        let format_label = match draft.format {
            HttpExportFormat::OpenApi31 => "OpenAPI 3.1",
            HttpExportFormat::OpenApi30 => "OpenAPI 3.0",
            HttpExportFormat::Swagger2 => "Swagger 2.0",
            HttpExportFormat::Postman => "Postman",
            HttpExportFormat::Html => "HTML",
        };
        let summary = if draft.format.supports_file_format() {
            let file = match draft.file_format {
                HttpExportFileFormat::Json => "JSON",
                HttpExportFileFormat::Yaml => "YAML",
            };
            tr("app.http.export_summary")
                .replace("%{format}", format_label)
                .replace("%{file}", file)
                .replace("%{count}", &selected_count.to_string())
        } else {
            tr("app.http.export_summary_plain")
                .replace("%{format}", format_label)
                .replace("%{count}", &selected_count.to_string())
        };

        let header = div()
            .h(px(52.))
            .flex_none()
            .px_4()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(ui_text_size(14.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr("app.http.export_title")),
            )
            .child(
                div()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(SharedString::from(title)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "http-export-close".to_string())
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded(colors.radius)
                    .hover(move |style| style.bg(colors.hover))
                    .child(app_icon(AppIcon::Close, 14., colors.muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.http_export_close(cx)),
                    ),
            );

        let footer = div()
            .h(px(60.))
            .flex_none()
            .px_4()
            .border_t_1()
            .border_color(colors.border)
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(ui_text_size(10.5))
                    .text_color(colors.muted)
                    .child(SharedString::from(summary)),
            )
            .child(
                agent_surface::surface_button(
                    "http-export-cancel",
                    tr("app.common.cancel"),
                    |this, _, cx| this.http_export_close(cx),
                    cx,
                )
                .small(),
            )
            .child(
                Button::new("http-export-run")
                    .debug_selector(|| "http-export-run".to_string())
                    .label(tr("app.http.export"))
                    .small()
                    .primary()
                    .disabled(selected_count == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.http_export_run(cx))),
            );

        let mut content = div()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(ui_text_size(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr("app.http.export_format")),
                    )
                    .child(format_cards),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(ui_text_size(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr("app.http.export_range")),
                    )
                    .child(scope_trigger)
                    .when_some(scope_panel, |this, panel| this.child(panel)),
            );
        if let Some(file_section) = file_section {
            content = content.child(file_section);
        }

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .debug_selector(|| "http-export-modal".to_string())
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
                    .w(px(680.))
                    .max_h(px(720.))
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
                    .child(header)
                    .child(content)
                    .child(footer),
            )
    }

    fn http_import_format_card(
        &self,
        format: HttpImportFormat,
        selected: bool,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (icon, icon_color) = format.icon();
        let label = if format == HttpImportFormat::Custom {
            tr("app.http.import_format_custom")
        } else {
            SharedString::from(format.label())
        };
        let selector = format!("http-import-format:{}", format.as_str());
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .h(px(36.))
            .px_2()
            .rounded(colors.radius)
            .border_1()
            .border_color(if selected {
                colors.border_soft
            } else {
                colors.panel_alt
            })
            .bg(if selected {
                colors.panel_bg
            } else {
                colors.panel_alt
            })
            .when(selected, |this| this.shadow_sm())
            .when(!selected, |this| {
                this.hover(move |style| style.bg(colors.hover))
            })
            .flex()
            .items_center()
            .gap(px(9.))
            .cursor_pointer()
            .child(
                div()
                    .size(px(26.))
                    .flex_none()
                    .rounded(colors.radius)
                    .bg(icon_color.opacity(0.13))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(app_icon(icon, 15., icon_color)),
            )
            .child(
                div()
                    .text_size(ui_text_size(12.5))
                    .font_weight(if selected {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .child(label),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    let was_custom = this
                        .http_import_modal
                        .as_ref()
                        .is_some_and(|draft| draft.format == HttpImportFormat::Custom);
                    if was_custom {
                        this.http_import_persist_defaults(cx);
                    }
                    if let Some(draft) = this.http_import_modal.as_mut() {
                        draft.format = format;
                        draft.request_picker_anchor = None;
                        draft.folder_picker_anchor = None;
                        draft.confirm_run = false;
                        draft.server_index = 0;
                    }
                    if format == HttpImportFormat::Custom && !was_custom {
                        this.http_import_restore_custom_defaults(window, cx);
                    }
                    this.http_import_refresh_preview(cx);
                    cx.notify();
                }),
            )
    }

    /// 本地导入文件选择区：未选文件显示拖入/选择区，选中后显示文件信息与更换。
    fn http_import_file_row(
        &self,
        draft: &HttpImportDraft,
        format: HttpImportFormat,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let ext_text = if format == HttpImportFormat::Custom {
            tr("app.http.import_any_file").to_string()
        } else {
            format.extensions().to_string()
        };
        let container = div()
            .debug_selector(|| "http-import-file".to_string())
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first().cloned() {
                    this.http_import_set_file(path, cx);
                    cx.notify();
                }
            }));
        let Some(path) = draft.file.as_ref() else {
            return container.child(
                div()
                    .id("http-import-dropzone")
                    .debug_selector(|| "http-import-choose".to_string())
                    .w_full()
                    .py(px(18.))
                    .px(px(14.))
                    .rounded(colors.radius_lg)
                    .border_1()
                    .border_dashed()
                    .border_color(colors.border)
                    .bg(colors.panel_alt)
                    .hover(move |style| style.border_color(colors.info))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.http_import_choose_file(cx)),
                    )
                    .child(
                        div()
                            .size(px(28.))
                            .mb(px(2.))
                            .rounded_full()
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.panel_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(app_icon(AppIcon::Upload, 15., colors.muted)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_size(ui_text_size(12.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr("app.http.import_drop_hint"))
                            .child(
                                div()
                                    .text_color(colors.info)
                                    .child(tr("app.http.import_choose_file")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(ui_text_size(11.5))
                            .text_color(colors.muted)
                            .child(SharedString::from(
                                tr("app.http.import_supported")
                                    .replace("%{ext}", &ext_text),
                            )),
                    ),
            );
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let loaded = self
            .http_import_preview
            .as_ref()
            .is_some_and(|preview| preview.bundle.is_ok());
        let meta = match (http_import_file_size_label(path), loaded) {
            (Some(size), true) => format!("{size} · {}", tr("app.http.import_file_loaded")),
            (Some(size), false) => size,
            (None, true) => tr("app.http.import_file_loaded").to_string(),
            (None, false) => String::new(),
        };
        container.child(
            div()
                .h(px(44.))
                .px_3()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .size(px(26.))
                        .flex_none()
                        .rounded(colors.radius)
                        .bg(colors.panel_alt)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(app_icon(AppIcon::FileSearch, 14., colors.muted)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .truncate()
                                .text_size(ui_text_size(12.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(SharedString::from(name)),
                        )
                        .when(!meta.is_empty(), |this| {
                            this.child(
                                div()
                                    .truncate()
                                    .text_size(ui_text_size(11.))
                                    .text_color(colors.muted)
                                    .child(SharedString::from(meta)),
                            )
                        }),
                )
                .when(loaded, |this| {
                    this.child(app_icon(AppIcon::Check, 15., colors.success))
                })
                .child(
                    Button::new("http-import-choose")
                        .debug_selector(|| "http-import-choose".to_string())
                        .label(tr("app.http.import_request_change"))
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.http_import_choose_file(cx))),
                ),
        )
    }

    /// 本次执行参数：自动识别变量、环境值预填、手动增删，以及 raw JSON 覆盖。
    fn http_import_params_section(
        &self,
        draft: &HttpImportDraft,
        request: &fluxdb_core::SavedHttpRequest,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let has_body = http_import_request_has_json_body(request);
        let active_tab = if has_body {
            draft.params_tab
        } else {
            HttpImportParamsTab::Variables
        };
        let tab_button = |tab: HttpImportParamsTab,
                          label: SharedString,
                          selector: &'static str,
                          selected: bool,
                          colors: UiColors,
                          cx: &mut Context<Self>| {
            div()
                .id(selector)
                .debug_selector(move || selector.to_string())
                .h(px(22.))
                .px_1p5()
                .rounded(px(3.))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_size(ui_text_size(10.5))
                .text_color(if selected { colors.text } else { colors.muted })
                .when(selected, |this| {
                    this.bg(colors.panel_bg)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .shadow_sm()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(draft) = this.http_import_modal.as_mut() {
                            draft.params_tab = tab;
                        }
                        cx.notify();
                    }),
                )
                .child(label)
        };
        let tabs = div()
            .flex()
            .gap_0p5()
            .p_0p5()
            .rounded(px(4.))
            .bg(colors.panel_alt)
            .child(tab_button(
                HttpImportParamsTab::Variables,
                tr("app.http.import_params_variables"),
                "http-import-params-tab:variables",
                active_tab == HttpImportParamsTab::Variables,
                colors,
                cx,
            ))
            .when(has_body, |this| {
                this.child(tab_button(
                    HttpImportParamsTab::Body,
                    tr("app.http.import_params_body"),
                    "http-import-params-tab:body",
                    active_tab == HttpImportParamsTab::Body,
                    colors,
                    cx,
                ))
            });

        let header = div()
            .h(px(28.))
            .px_2()
            .border_b_1()
            .border_color(colors.border_soft)
            .bg(colors.panel_bg)
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .text_size(ui_text_size(11.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr("app.http.import_params_title")),
            )
            .child(
                div()
                    .h(px(17.))
                    .px_1()
                    .rounded(px(3.))
                    .bg(colors.panel_alt)
                    .text_size(ui_text_size(9.5))
                    .text_color(colors.muted)
                    .flex()
                    .items_center()
                    .child(tr("app.http.import_params_run_only")),
            )
            .child(div().flex_1())
            .child(tabs)
            .when(
                active_tab == HttpImportParamsTab::Variables,
                |this| {
                    this.child(
                        agent_surface::surface_button(
                            "http-import-params-add",
                            tr("app.http.import_params_add"),
                            |this, window, cx| {
                                this.http_import_add_param_row(window, cx);
                            },
                            cx,
                        )
                        .debug_selector(|| "http-import-params-add".to_string())
                        .xsmall()
                        .ghost(),
                    )
                },
            );

        let panel = if active_tab == HttpImportParamsTab::Body {
            let border_color = if draft.body_override_error.is_some() {
                colors.danger
            } else {
                colors.border
            };
            div()
                .p_2()
                .debug_selector(|| "http-import-params-body".to_string())
                .child(
                    div()
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(border_color)
                        .bg(colors.input_bg)
                        .font_family(crate::PLATFORM_MONOSPACE_FONT)
                        .child(Textarea::new(&draft.body_override).h(px(78.))),
                )
        } else {
            let mut rows = div().flex().flex_col();
            if draft.param_rows.is_empty() {
                rows = rows.child(
                    div()
                        .px_2()
                        .py_3()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.http.import_params_empty")),
                );
            }
            for (index, row) in draft.param_rows.iter().enumerate() {
                let source = match row.source {
                    HttpImportVarSource::Url => tr("app.http.import_params_source_url"),
                    HttpImportVarSource::Header => tr("app.http.import_params_source_header"),
                    HttpImportVarSource::Body => tr("app.http.import_params_source_body"),
                    HttpImportVarSource::Custom => tr("app.http.import_params_source_custom"),
                };
                let key = if let Some(name) = &row.name {
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .font_family(crate::PLATFORM_MONOSPACE_FONT)
                        .text_size(ui_text_size(10.5))
                        .child(SharedString::from(format!("{{{{{name}}}}}")))
                } else if let Some(name_input) = &row.name_input {
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h(px(26.))
                        .px_1()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.input_bg)
                        .flex()
                        .items_center()
                        .child(
                            Input::new(name_input)
                                .h(px(24.))
                                .border_0()
                                .bg(gpui::transparent_black()),
                        )
                } else {
                    div()
                };
                let mut row_el = div()
                    .py_1()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when(index > 0, |this| {
                        this.border_t_1().border_color(colors.border_soft)
                    })
                    .child(
                        div()
                            .w(px(178.))
                            .flex_none()
                            .min_w(px(0.))
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().flex_1().min_w(px(0.)).child(key))
                            .child(
                                div()
                                    .flex_none()
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(colors.border)
                                    .bg(colors.panel_bg)
                                    .px_1()
                                    .py_0p5()
                                    .text_size(ui_text_size(9.))
                                    .text_color(colors.muted)
                                    .child(source),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(26.))
                            .px_1()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.input_bg)
                            .flex()
                            .items_center()
                            .child(
                                Input::new(&row.value_input)
                                    .h(px(24.))
                                    .border_0()
                                    .bg(gpui::transparent_black()),
                            ),
                    );
                if row.source == HttpImportVarSource::Custom {
                    let remove_selector = format!("http-import-param-remove:{index}");
                    row_el = row_el.child(
                        Button::new(SharedString::from(format!(
                            "http-import-param-remove-{index}"
                        )))
                        .debug_selector(move || remove_selector.clone())
                        .xsmall()
                        .ghost()
                        .tooltip(tr("app.http.import_params_delete"))
                        .child(app_icon(AppIcon::Trash, 12., colors.muted))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.http_import_remove_param_row(index, cx);
                        })),
                    );
                }
                rows = rows.child(row_el);
            }
            rows
        };

        let body_error = (active_tab == HttpImportParamsTab::Body)
            .then(|| draft.body_override_error.clone())
            .flatten();

        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_alt)
                    .overflow_hidden()
                    .child(header)
                    .child(panel),
            )
            .when_some(body_error, |this, error| {
                this.child(
                    div()
                        .text_size(ui_text_size(10.5))
                        .text_color(colors.danger)
                        .child(SharedString::from(error)),
                )
            })
    }

    fn http_import_modal(&mut self, colors: UiColors, cx: &mut Context<Self>) -> Div {
        let Some(draft) = self.http_import_modal.clone() else {
            return div();
        };
        let owner = cx.entity();
        let is_curl = draft.format == HttpImportFormat::Curl;
        let is_custom = draft.format == HttpImportFormat::Custom;

        // 左栏：格式导航（图标 + 名称）。
        let mut rail = div()
            .w(px(158.))
            .flex_none()
            .p(px(8.))
            .bg(colors.panel_alt)
            .border_r_1()
            .border_color(colors.border_soft)
            .flex()
            .flex_col()
            .gap(px(2.));
        for format in [
            HttpImportFormat::OpenApi,
            HttpImportFormat::Swagger,
            HttpImportFormat::Postman,
            HttpImportFormat::Curl,
            HttpImportFormat::Har,
            HttpImportFormat::YApi,
            HttpImportFormat::Custom,
        ] {
            rail = rail.child(self.http_import_format_card(
                format,
                draft.format == format,
                colors,
                cx,
            ));
        }

        let preview_bundle = self
            .http_import_preview
            .as_ref()
            .and_then(|preview| preview.bundle.as_ref().ok());
        let preview_failed = self
            .http_import_preview
            .as_ref()
            .is_some_and(|preview| preview.bundle.is_err());
        let new_folder_name = draft.folder_name.read(cx).value().trim().to_string();
        let preview_counts = preview_bundle
            .map(|bundle| {
                http_import_preview_counts(bundle, draft.folder_strategy, &new_folder_name)
            });

        let hint_row = |text: String, tone: gpui::Rgba| {
            div()
                .flex()
                .items_start()
                .gap(px(6.))
                .child(app_icon_box(AppIcon::Info, 13., 13., tone))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(ui_text_size(11.5))
                        .text_color(tone)
                        .child(SharedString::from(text)),
                )
        };

        // 来源区：文件 / cURL / 自定义脚本数据来源。
        let source_title = if is_curl {
            tr("app.http.import_curl_text")
        } else if is_custom {
            tr("app.http.import_data_source")
        } else {
            tr("app.http.import_file")
        };
        let source_label = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .text_size(ui_text_size(12.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(source_title),
            )
            .child(div().flex_1())
            .when(is_curl, |this| {
                this.child(
                    div()
                        .text_size(ui_text_size(11.5))
                        .text_color(colors.muted)
                        .child(tr("app.http.import_curl_single")),
                )
            });

        let selected_request = draft.request_id.as_ref().and_then(|id| {
            self.http_saved_requests
                .iter()
                .find(|request| &request.id == id && !request.is_websocket())
                .cloned()
        });
        let params_section = (is_custom
            && draft.data_source == HttpImportDataSource::Request)
        .then_some(selected_request.as_ref())
        .flatten()
        .map(|request| self.http_import_params_section(&draft, request, colors, cx));

        let mut source_section = div().flex().flex_col().gap(px(8.)).child(source_label);
        if is_custom {
            let source_tab = |source: HttpImportDataSource,
                              label: SharedString,
                              selector: &'static str,
                              selected: bool,
                              colors: UiColors,
                              cx: &mut Context<Self>| {
                div()
                    .id(selector)
                    .debug_selector(move || selector.to_string())
                    .h(px(24.))
                    .px(px(11.))
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(ui_text_size(12.))
                    .text_color(if selected { colors.text } else { colors.muted })
                    .when(selected, |this| {
                        this.bg(colors.panel_bg)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .shadow_sm()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(draft) = this.http_import_modal.as_mut() {
                                draft.data_source = source;
                                draft.confirm_run = false;
                                draft.request_picker_anchor = None;
                            }
                            this.http_import_persist_defaults(cx);
                            cx.notify();
                        }),
                    )
                    .child(label)
            };
            let tabs = div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .child(source_tab(
                    HttpImportDataSource::File,
                    tr("app.http.import_source_file"),
                    "http-import-source:file",
                    draft.data_source == HttpImportDataSource::File,
                    colors,
                    cx,
                ))
                .child(source_tab(
                    HttpImportDataSource::Request,
                    tr("app.http.import_source_request"),
                    "http-import-source:request",
                    draft.data_source == HttpImportDataSource::Request,
                    colors,
                    cx,
                ));
            source_section = source_section.child(tabs);
            match draft.data_source {
                HttpImportDataSource::File => {
                    source_section = source_section.child(self.http_import_file_row(
                        &draft,
                        draft.format,
                        colors,
                        cx,
                    ));
                }
                HttpImportDataSource::Request => {
                    let request_content = if let Some(request) = &selected_request {
                        let method =
                            HttpMethod::parse(&request.method).unwrap_or(HttpMethod::Get);
                        let method_color = http_method_color(method, colors);
                        let env_name = self
                            .http_import_request_environment(request)
                            .and_then(|id| {
                                self.controller
                                    .state()
                                    .settings
                                    .http_environments
                                    .iter()
                                    .find(|env| env.id == id)
                                    .map(|env| env.name.clone())
                            })
                            .unwrap_or_else(|| tr("app.http.import_request_no_env").to_string());
                        div()
                            .debug_selector(|| "http-import-request".to_string())
                            .min_h(px(46.))
                            .px_3()
                            .py(px(6.))
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.panel_bg)
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .cursor_pointer()
                            .hover(move |style| style.border_color(colors.muted))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                                    if let Some(draft) = this.http_import_modal.as_mut() {
                                        draft.request_picker_anchor =
                                            if draft.request_picker_anchor.is_some() {
                                                None
                                            } else {
                                                Some(event.position)
                                            };
                                        draft.folder_picker_anchor = None;
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(16.))
                                    .min_w(px(38.))
                                    .px(px(5.))
                                    .rounded(px(4.))
                                    .bg(method_color.opacity(0.12))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(ui_text_size(9.5))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(method_color)
                                    .child(SharedString::from(method.as_str().to_string())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(ui_text_size(12.5))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(SharedString::from(request.name.clone())),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(SharedString::from(request.url.clone())),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(96.))
                                    .truncate()
                                    .rounded(px(4.))
                                    .bg(colors.panel_alt)
                                    .px(px(6.))
                                    .py(px(2.))
                                    .text_size(ui_text_size(10.5))
                                    .text_color(colors.muted)
                                    .child(SharedString::from(env_name)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(ui_text_size(11.5))
                                    .text_color(colors.info)
                                    .child(tr("app.http.import_request_change")),
                            )
                    } else {
                        div()
                            .debug_selector(|| "http-import-request-pick".to_string())
                            .h(px(46.))
                            .px_3()
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.panel_bg)
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .cursor_pointer()
                            .hover(move |style| style.border_color(colors.muted))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                                    if let Some(draft) = this.http_import_modal.as_mut() {
                                        draft.request_picker_anchor =
                                            if draft.request_picker_anchor.is_some() {
                                                None
                                            } else {
                                                Some(event.position)
                                            };
                                        draft.folder_picker_anchor = None;
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(app_icon_box(AppIcon::Globe, 14., 14., colors.muted))
                            .child(
                                div()
                                    .text_size(ui_text_size(12.))
                                    .text_color(colors.muted)
                                    .child(tr("app.http.import_request_pick")),
                            )
                    };
                    source_section = source_section.child(request_content);
                }
            }
        } else if is_curl {
            source_section = source_section.child(
                div()
                    .debug_selector(|| "http-import-curl-text".to_string())
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.input_bg)
                    .overflow_hidden()
                    .font_family(crate::PLATFORM_MONOSPACE_FONT)
                    .child(Textarea::new(&draft.curl_text).h(px(96.))),
            );
        } else {
            source_section = source_section.child(self.http_import_file_row(
                &draft,
                draft.format,
                colors,
                cx,
            ));
        }

        let source_hint = match draft.format {
            HttpImportFormat::OpenApi => tr("app.http.import_hint_openapi").to_string(),
            HttpImportFormat::Swagger => tr("app.http.import_hint_swagger").to_string(),
            HttpImportFormat::Postman => tr("app.http.import_hint_postman").to_string(),
            HttpImportFormat::Curl => tr("app.http.import_hint_curl").to_string(),
            HttpImportFormat::YApi => tr("app.http.import_hint_yapi").to_string(),
            HttpImportFormat::Custom => String::new(),
            HttpImportFormat::Har => match preview_bundle {
                Some(bundle)
                    if (draft.har_only_xhr || draft.har_skip_static)
                        && (bundle.har_skipped_static > 0 || bundle.har_skipped_non_xhr > 0) =>
                {
                    tr("app.http.import_hint_har_filtered")
                        .replace("%{static}", &bundle.har_skipped_static.to_string())
                        .replace("%{non_xhr}", &bundle.har_skipped_non_xhr.to_string())
                }
                _ => tr("app.http.import_hint_har").to_string(),
            },
        };
        if !source_hint.is_empty() {
            source_section = source_section.child(hint_row(source_hint, colors.muted));
        }

        // 选项区：自定义脚本选择 / OpenAPI 接口地址 / HAR 过滤。
        let mut options = div().flex().flex_col().gap(px(8.));
        let mut show_options = false;
        if is_custom {
            show_options = true;
            let import_scripts: Vec<(String, String)> = self
                .http_scripts
                .iter()
                .filter(|script| script.kind == fluxdb_core::HttpScriptKind::Import)
                .map(|script| (script.id.clone(), script.name.clone()))
                .collect();
            let script_text = match draft.script.as_ref() {
                Some(HttpImportScriptSource::File(path)) => path.display().to_string(),
                Some(HttpImportScriptSource::Library { id }) => self
                    .http_scripts
                    .iter()
                    .find(|script| {
                        &script.id == id && script.kind == fluxdb_core::HttpScriptKind::Import
                    })
                    .map(|script| {
                        format!(
                            "{} · {}",
                            tr("app.http.import_script_library"),
                            script.name
                        )
                    })
                    .unwrap_or_else(|| tr("app.http.import_script_missing").to_string()),
                None => tr("app.http.import_no_script").to_string(),
            };
            let has_script = draft.script.is_some();
            let entries = import_scripts.clone();
            let has_entries = !entries.is_empty();
            let owner_for_menu = owner.clone();
            let library_button = Button::new("http-import-choose-library")
                .debug_selector(|| "http-import-choose-library".to_string())
                .label(tr("app.http.import_script_library"))
                .small()
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                    let mut menu = menu.min_w(px(240.));
                    for (script_id, name) in entries.clone() {
                        let owner = owner_for_menu.clone();
                        let click_id = script_id.clone();
                        let item_selector = format!("http-import-script-library:{script_id}");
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
                                    .child(app_icon_box(
                                        AppIcon::FileSql,
                                        14.,
                                        11.,
                                        colors.muted,
                                    ))
                                    .child(
                                        div()
                                            .text_size(ui_text_size(12.))
                                            .child(name.clone()),
                                    )
                            })
                            .on_click(move |_, _, cx| {
                                let script_id = click_id.clone();
                                owner.update(cx, |this, cx| {
                                    if let Some(draft) = this.http_import_modal.as_mut() {
                                        draft.script =
                                            Some(HttpImportScriptSource::Library {
                                                id: script_id,
                                            });
                                    }
                                    this.http_import_persist_defaults(cx);
                                    cx.notify();
                                });
                            }),
                        );
                    }
                    if !has_entries {
                        menu = menu.item(PopupMenuItem::element(move |_, _| {
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_2()
                                .child(app_icon_box(
                                    AppIcon::FileSql,
                                    14.,
                                    11.,
                                    colors.muted,
                                ))
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.))
                                        .text_color(colors.muted)
                                        .child(tr("app.http.script_library_import_empty_title")),
                                )
                        }));
                    }
                    let owner = owner_for_menu.clone();
                    menu.separator().item(
                        PopupMenuItem::element(move |_, _| {
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_2()
                                .child(app_icon_box(
                                    AppIcon::List,
                                    14.,
                                    11.,
                                    colors.muted,
                                ))
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.))
                                        .child(tr("app.http.script_library_manage")),
                                )
                        })
                        .on_click(move |_, window, cx| {
                            owner.update(cx, |this, cx| {
                                this.http_script_library_open_modal(
                                    fluxdb_core::HttpScriptKind::Import,
                                    window,
                                    cx,
                                );
                            });
                        }),
                    )
                });
            let script_row = div()
                .min_h(px(36.))
                .px(px(10.))
                .py(px(4.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_none()
                        .text_size(ui_text_size(11.5))
                        .text_color(colors.muted)
                        .child(tr("app.http.import_script_file")),
                )
                .child(
                    div()
                        .debug_selector(|| "http-import-script-file".to_string())
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(ui_text_size(11.5))
                        .text_color(if has_script {
                            colors.text
                        } else {
                            colors.muted
                        })
                        .child(SharedString::from(script_text)),
                )
                .child(
                    Button::new("http-import-choose-script")
                        .debug_selector(|| "http-import-choose-script".to_string())
                        .label(tr("app.http.import_choose_script"))
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.http_import_choose_script(cx))),
                )
                .child(library_button);
            options = options.child(script_row);
        }
        if draft.format == HttpImportFormat::OpenApi
            && let Some(bundle) = preview_bundle
            && !bundle.server_urls.is_empty()
        {
            show_options = true;
            let server_urls = bundle.server_urls.clone();
            let current_url = server_urls
                .get(draft.server_index)
                .or_else(|| server_urls.first())
                .cloned()
                .unwrap_or_default();
            let selected_index = draft.server_index;
            let owner_for_menu = owner.clone();
            let server_button = Button::new("http-import-server-select")
                .debug_selector(|| "http-import-server-select".to_string())
                .label(
                    tr("app.http.import_opt_servers_count")
                        .replace("%{count}", &server_urls.len().to_string()),
                )
                .small()
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                    let mut menu = menu.min_w(px(300.));
                    for (index, url) in server_urls.iter().enumerate() {
                        let owner = owner_for_menu.clone();
                        let url_text = url.clone();
                        let item_selector = format!("http-import-server-option:{index}");
                        let selected_mark = index == selected_index;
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
                                    .py_1p5()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .truncate()
                                            .text_size(ui_text_size(11.5))
                                            .child(SharedString::from(url_text.clone())),
                                    )
                                    .when(selected_mark, |this| {
                                        this.child(app_icon(AppIcon::Check, 12., colors.info))
                                    })
                            })
                            .on_click(move |_, _, cx| {
                                owner.update(cx, |this, cx| {
                                    if let Some(draft) = this.http_import_modal.as_mut() {
                                        draft.server_index = index;
                                    }
                                    this.http_import_refresh_preview(cx);
                                    cx.notify();
                                });
                            }),
                        );
                    }
                    menu
                });
            let server_row = div()
                .min_h(px(36.))
                .px(px(11.))
                .py(px(4.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .flex()
                .items_center()
                .gap(px(9.))
                .child(
                    div()
                        .flex_none()
                        .text_size(ui_text_size(11.5))
                        .text_color(colors.muted)
                        .child(tr("app.http.import_opt_base_url")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .font_family(crate::PLATFORM_MONOSPACE_FONT)
                        .text_size(ui_text_size(11.5))
                        .child(SharedString::from(current_url)),
                )
                .child(server_button);
            options = options.child(server_row);
        }
        if draft.format == HttpImportFormat::Har {
            show_options = true;
            let har_check = |label: SharedString,
                             checked: bool,
                             selector: &'static str,
                             which_xhr: bool,
                             colors: UiColors,
                             cx: &mut Context<Self>| {
                div()
                    .id(selector)
                    .debug_selector(move || selector.to_string())
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(draft) = this.http_import_modal.as_mut() {
                                if which_xhr {
                                    draft.har_only_xhr = !draft.har_only_xhr;
                                } else {
                                    draft.har_skip_static = !draft.har_skip_static;
                                }
                            }
                            this.http_import_refresh_preview(cx);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .size(px(15.))
                            .flex_none()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(if checked { colors.text } else { colors.border })
                            .bg(if checked { colors.text } else { colors.panel_bg })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(checked, |this| {
                                this.child(app_icon(AppIcon::Check, 10., colors.panel_bg))
                            }),
                    )
                    .child(
                        div()
                            .text_size(ui_text_size(12.5))
                            .child(label),
                    )
            };
            options = options
                .child(har_check(
                    tr("app.http.import_har_only_xhr"),
                    draft.har_only_xhr,
                    "http-import-har-only-xhr",
                    true,
                    colors,
                    cx,
                ))
                .child(har_check(
                    tr("app.http.import_har_skip_static"),
                    draft.har_skip_static,
                    "http-import-har-skip-static",
                    false,
                    colors,
                    cx,
                ));
        }
        let options_section = show_options.then(|| {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(ui_text_size(12.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(tr("app.http.import_options")),
                )
                .child(options)
        });

        // 导入到：目标文件夹 + 目录策略 + 结果提示 + 可展开预览。
        let target_label = match draft.folder.as_deref() {
            None => tr("app.http.import_folder_root").to_string(),
            Some(id) => {
                let path = http_folder_path(&self.http_folders, Some(id));
                if path.is_empty() {
                    tr("app.http.import_folder_root").to_string()
                } else {
                    path.replace('/', " / ")
                }
            }
        };
        let is_root_target = draft.folder.is_none()
            || http_folder_path(&self.http_folders, draft.folder.as_deref()).is_empty();
        let target_row = div()
            .id("http-import-target")
            .debug_selector(|| "http-import-target".to_string())
            .h(px(36.))
            .px(px(11.))
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border_soft)
            .bg(colors.panel_alt)
            .hover(move |style| style.border_color(colors.border))
            .flex()
            .items_center()
            .gap(px(8.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    if let Some(draft) = this.http_import_modal.as_mut() {
                        let opening = draft.folder_picker_anchor.is_none();
                        draft.folder_picker_anchor = if opening {
                            Some(event.position)
                        } else {
                            None
                        };
                        draft.request_picker_anchor = None;
                        if opening {
                            draft
                                .folder_search
                                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
                        }
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(ui_text_size(12.))
                    .text_color(colors.muted)
                    .child(tr("app.http.import_target")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w(px(0.))
                    .child(app_icon(
                        if is_root_target {
                            AppIcon::Home
                        } else {
                            AppIcon::Folder
                        },
                        14.,
                        colors.muted,
                    ))
                    .child(
                        div()
                            .truncate()
                            .text_size(ui_text_size(12.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(SharedString::from(target_label.clone())),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .text_size(ui_text_size(11.5))
                    .text_color(colors.info)
                    .child(tr("app.http.import_target_change")),
            );

        let place_option = |strategy: HttpImportFolderStrategy,
                            label: SharedString,
                            selector: &'static str,
                            selected: bool,
                            colors: UiColors,
                            cx: &mut Context<Self>| {
            div()
                .id(selector)
                .debug_selector(move || selector.to_string())
                .flex_1()
                .min_w(px(0.))
                .h(px(28.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(ui_text_size(12.))
                .text_color(if selected { colors.text } else { colors.muted })
                .when(selected, |this| {
                    this.bg(colors.panel_bg)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .shadow_sm()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(draft) = this.http_import_modal.as_mut() {
                            draft.folder_strategy = strategy;
                            draft.folder_picker_anchor = None;
                        }
                        this.http_import_persist_defaults(cx);
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .size(px(12.))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected { colors.info } else { colors.border })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(selected, |this| {
                            this.child(div().size(px(6.)).rounded_full().bg(colors.info))
                        }),
                )
                .child(label)
        };
        let place_seg = (!is_curl).then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border_soft)
                .bg(colors.panel_alt)
                .child(place_option(
                    HttpImportFolderStrategy::Document,
                    tr("app.http.import_folder_document"),
                    "http-import-folder:document",
                    draft.folder_strategy == HttpImportFolderStrategy::Document,
                    colors,
                    cx,
                ))
                .child(place_option(
                    HttpImportFolderStrategy::CurrentFolder,
                    tr("app.http.import_place_flat"),
                    "http-import-folder:current",
                    draft.folder_strategy == HttpImportFolderStrategy::CurrentFolder,
                    colors,
                    cx,
                ))
                .child(place_option(
                    HttpImportFolderStrategy::NewFolder,
                    tr("app.http.import_folder_new"),
                    "http-import-folder:new",
                    draft.folder_strategy == HttpImportFolderStrategy::NewFolder,
                    colors,
                    cx,
                ))
        });

        let preview_toggle = preview_bundle.map(|_| {
            let label = if draft.preview_open {
                tr("app.http.import_preview_hide")
            } else {
                tr("app.http.import_preview_show")
            };
            div()
                .id("http-import-preview-toggle")
                .debug_selector(|| "http-import-preview-toggle".to_string())
                .text_size(ui_text_size(12.))
                .text_color(colors.info)
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if let Some(draft) = this.http_import_modal.as_mut() {
                            draft.preview_open = !draft.preview_open;
                            draft.folder_picker_anchor = None;
                        }
                        cx.notify();
                    }),
                )
                .child(label)
        });

        let result_hint = if let Some((count, folders)) = preview_counts {
            let description = if is_curl {
                tr("app.http.import_result_curl").to_string()
            } else {
                match draft.folder_strategy {
                    HttpImportFolderStrategy::Document => tr("app.http.import_result_document")
                        .replace("%{folders}", &folders.to_string()),
                    HttpImportFolderStrategy::CurrentFolder => {
                        tr("app.http.import_result_flat").to_string()
                    }
                    HttpImportFolderStrategy::NewFolder => {
                        tr("app.http.import_result_new").to_string()
                    }
                }
            };
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .flex_wrap()
                    .text_size(ui_text_size(11.5))
                    .text_color(colors.muted)
                    .child(SharedString::from(description))
                    .child(div().size(px(3.)).rounded_full().bg(colors.border))
                    .child(SharedString::from(
                        tr("app.http.import_result_requests")
                            .replace("%{count}", &count.to_string()),
                    )),
            )
        } else if preview_failed {
            Some(
                div()
                    .text_size(ui_text_size(11.5))
                    .text_color(colors.danger)
                    .child(tr("app.http.import_footer_invalid")),
            )
        } else {
            None
        };

        let preview_panel = (draft.preview_open)
            .then_some(preview_bundle)
            .flatten()
            .map(|bundle| {
                let (count, folders) = http_import_preview_counts(
                    bundle,
                    draft.folder_strategy,
                    &new_folder_name,
                );
                let layout = match draft.folder_strategy {
                    HttpImportFolderStrategy::Document => tr("app.http.import_preview_layout_document"),
                    HttpImportFolderStrategy::CurrentFolder => tr("app.http.import_preview_layout_flat"),
                    HttpImportFolderStrategy::NewFolder => tr("app.http.import_preview_layout_new"),
                };
                let mut summary_parts: Vec<String> = Vec::new();
                if folders > 0 {
                    summary_parts.push(
                        tr("app.http.import_preview_folders")
                            .replace("%{count}", &folders.to_string()),
                    );
                }
                summary_parts.push(
                    tr("app.http.import_result_requests")
                        .replace("%{count}", &count.to_string()),
                );
                summary_parts.push(layout.to_string());
                let summary = summary_parts.join(" · ");
                let groups = http_import_preview_groups(
                    bundle,
                    draft.folder_strategy,
                    &new_folder_name,
                );
                let mut body = div()
                    .id("http-import-preview-body")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .py(px(4.))
                    .flex()
                    .flex_col();
                let mut shown = 0usize;
                for (folder, indices) in groups {
                    if !folder.is_empty() {
                        body = body.child(
                            div()
                                .h(px(26.))
                                .px_3()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(app_icon(AppIcon::Folder, 13., colors.muted))
                                .child(
                                    div()
                                        .text_size(ui_text_size(12.))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(SharedString::from(folder)),
                                )
                                .child(
                                    div()
                                        .text_size(ui_text_size(11.))
                                        .text_color(colors.muted)
                                        .child(SharedString::from(indices.len().to_string())),
                                ),
                        );
                    }
                    for index in indices {
                        if shown >= 80 {
                            break;
                        }
                        let request = &bundle.requests[index];
                        let method =
                            HttpMethod::parse(&request.method).unwrap_or(HttpMethod::Get);
                        let method_color = http_method_color(method, colors);
                        let path = http_import_request_display_path(&request.url);
                        body = body.child(
                            div()
                                .h(px(26.))
                                .px_3()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_none()
                                        .h(px(16.))
                                        .min_w(px(38.))
                                        .px(px(5.))
                                        .rounded(px(4.))
                                        .bg(method_color.opacity(0.12))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(ui_text_size(9.5))
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(method_color)
                                        .child(SharedString::from(
                                            request.method.to_ascii_uppercase(),
                                        )),
                                )
                                .child(
                                    div()
                                        .max_w(px(230.))
                                        .truncate()
                                        .text_size(ui_text_size(12.))
                                        .child(SharedString::from(request.name.clone())),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(ui_text_size(11.))
                                        .text_color(colors.muted)
                                        .child(SharedString::from(path)),
                                ),
                        );
                        shown += 1;
                    }
                    if shown >= 80 {
                        break;
                    }
                }
                if shown < bundle.requests.len() {
                    body = body.child(
                        div()
                            .h(px(26.))
                            .px_3()
                            .flex()
                            .items_center()
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .child(SharedString::from(
                                tr("app.http.import_preview_more")
                                    .replace("%{count}", &(bundle.requests.len() - shown).to_string()),
                            )),
                    );
                }
                let mut panel = div()
                    .debug_selector(|| "http-import-preview".to_string())
                    .rounded(colors.radius_lg)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_bg)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(32.))
                            .px(px(11.))
                            .border_b_1()
                            .border_color(colors.border_soft)
                            .bg(colors.panel_alt)
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(ui_text_size(12.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(tr("app.http.import_preview")),
                            )
                            .child(
                                div()
                                    .text_size(ui_text_size(11.5))
                                    .text_color(colors.muted)
                                    .child(SharedString::from(summary)),
                            ),
                    )
                    .child(body);
                if !bundle.warnings.is_empty() {
                    panel = panel.child(
                        div()
                            .px_3()
                            .py_2()
                            .border_t_1()
                            .border_color(colors.border_soft)
                            .flex()
                            .items_start()
                            .gap(px(6.))
                            .text_size(ui_text_size(11.5))
                            .text_color(colors.warning)
                            .child(app_icon_box(AppIcon::Info, 13., 13., colors.warning))
                            .child(
                                div()
                                    .flex_1()
                                    .child(SharedString::from(bundle.warnings.join(" · "))),
                            ),
                    );
                }
                panel
            });

        let target_section = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(ui_text_size(12.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr("app.http.import_destination")),
                    )
                    .child(div().flex_1())
                    .when_some(preview_toggle, |this, toggle| this.child(toggle)),
            )
            .child(target_row)
            .when_some(place_seg, |this, seg| this.child(seg))
            .when(
                !is_curl && draft.folder_strategy == HttpImportFolderStrategy::NewFolder,
                |this| {
                    this.child(
                        div()
                            .debug_selector(|| "http-import-folder-name".to_string())
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.input_bg)
                            .child(
                                Input::new(&draft.folder_name)
                                    .h(px(34.))
                                    .border_0()
                                    .bg(gpui::transparent_black()),
                            ),
                    )
                },
            )
            .when_some(result_hint, |this, hint| this.child(hint))
            .when_some(preview_panel, |this, panel| this.child(panel));

        let mut pane = div()
            .id("http-import-content")
            .flex_1()
            .min_w(px(0.))
            .overflow_y_scroll()
            .px(px(20.))
            .py(px(16.))
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(source_section);
        if let Some(section) = options_section {
            pane = pane.child(section);
        }
        pane = pane.child(target_section);
        if let Some(section) = params_section {
            pane = pane.child(section);
        }

        // 自定义导入的已有请求选择器。
        let request_picker = draft.request_picker_anchor.map(|anchor| {
            let query = draft.request_search.read(cx).value().trim().to_lowercase();
            let entries: Vec<(String, String, HttpMethod, String, String, String)> = self
                .http_saved_requests
                .iter()
                .filter(|request| !request.is_websocket())
                .filter_map(|request| {
                    let folder = http_folder_path(&self.http_folders, request.folder_id.as_deref());
                    let method = HttpMethod::parse(&request.method).unwrap_or(HttpMethod::Get);
                    let haystack = format!(
                        "{} {} {} {}",
                        request.name,
                        request.url,
                        folder,
                        method.as_str()
                    )
                    .to_lowercase();
                    if !query.is_empty() && !haystack.contains(&query) {
                        return None;
                    }
                    Some((
                        request.id.clone(),
                        request.name.clone(),
                        method,
                        request.url.clone(),
                        folder,
                        request.method.clone(),
                    ))
                })
                .collect();
            let mut rows = div()
                .id("http-import-request-list")
                .debug_selector(|| "http-import-request-list".to_string())
                .max_h(px(238.))
                .overflow_y_scroll()
                .p_1()
                .flex()
                .flex_col()
                .gap_0p5();
            if entries.is_empty() {
                rows = rows.child(
                    div()
                        .px_2()
                        .py_4()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.http.import_request_empty")),
                );
            }
            for (id, name, method, url, folder, raw_method) in entries {
                let selector = format!("http-import-request-option:{id}");
                let click_id = id.clone();
                let search = draft.request_search.clone();
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("http-import-request-row:{id}")))
                        .debug_selector({
                            let selector = selector.clone();
                            move || selector.clone()
                        })
                        .h(px(46.))
                        .px_2()
                        .rounded(colors.radius * 0.5)
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.http_import_select_request(click_id.clone(), window, cx);
                                search.update(cx, |input, cx| {
                                    input.set_value(String::new(), window, cx)
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .w(px(42.))
                                .text_size(ui_text_size(10.5))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(http_method_color(method, colors))
                                .child(SharedString::from(raw_method)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(ui_text_size(12.))
                                        .child(SharedString::from(name)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(ui_text_size(10.5))
                                        .text_color(colors.muted)
                                        .child(SharedString::from(if folder.is_empty() {
                                            url
                                        } else {
                                            format!("{folder} · {url}")
                                        })),
                                ),
                        ),
                );
            }
            let popup = div()
                .w(px(420.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow_md()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .p_2()
                        .border_b_1()
                        .border_color(colors.border_soft)
                        .bg(colors.panel_alt)
                        .child(
                            div()
                                .h(px(28.))
                                .px_2()
                                .rounded(colors.radius)
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.input_bg)
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(app_icon(AppIcon::Search, 13., colors.muted))
                                .child(
                                    Input::new(&draft.request_search)
                                        .h(px(26.))
                                        .border_0()
                                        .bg(gpui::transparent_black()),
                                ),
                        ),
                )
                .child(rows)
                .debug_selector(|| "http-import-request-picker".to_string());
            deferred(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .position(point(anchor.x, anchor.y + px(4.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(popup),
            )
            .with_priority(2)
        });

        // 目标文件夹选择浮层：搜索 + 根目录 + 文件夹树。
        let folder_picker = draft.folder_picker_anchor.map(|anchor| {
            let query = draft.folder_search.read(cx).value().trim().to_lowercase();
            let entries = http_folder_picker_entries(&self.http_folders);
            let selected_folder = draft.folder.clone();
            let folder_row = |id: Option<String>,
                              name: String,
                              path_hint: Option<String>,
                              depth: usize,
                              icon: AppIcon,
                              selected: bool,
                              colors: UiColors,
                              cx: &mut Context<Self>| {
                let selector = match id.as_deref() {
                    Some(id) => format!("http-import-folder-option:{id}"),
                    None => "http-import-folder-option:root".to_string(),
                };
                let click_id = id.clone();
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector.clone())
                    .w_full()
                    .h(px(30.))
                    .px_2()
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(colors.hover))
                    .hover(move |style| style.bg(colors.hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(draft) = this.http_import_modal.as_mut() {
                                draft.folder = click_id.clone();
                                draft.folder_picker_anchor = None;
                            }
                            cx.notify();
                        }),
                    )
                    .child(div().w(px((depth * 14) as f32)).flex_none())
                    .child(app_icon(icon, 13., colors.muted))
                    .child(
                        div()
                            .truncate()
                            .text_size(ui_text_size(12.5))
                            .child(SharedString::from(name)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(ui_text_size(11.))
                            .text_color(colors.muted)
                            .when_some(path_hint, |this, hint| this.child(SharedString::from(hint))),
                    )
                    .when(selected, |this| {
                        this.child(app_icon(AppIcon::Check, 13., colors.info))
                    })
            };
            let mut rows = div()
                .id("http-import-folder-list")
                .debug_selector(|| "http-import-folder-list".to_string())
                .max_h(px(196.))
                .overflow_y_scroll()
                .p(px(2.))
                .flex()
                .flex_col()
                .gap(px(2.));
            if query.is_empty() {
                rows = rows
                    .child(folder_row(
                        None,
                        tr("app.http.import_folder_root").to_string(),
                        None,
                        0,
                        AppIcon::Home,
                        selected_folder.is_none(),
                        colors,
                        cx,
                    ))
                    .child(
                        div()
                            .h(px(1.))
                            .mx_1()
                            .my(px(3.))
                            .bg(colors.border_soft),
                    );
                for (id, name, _path, depth) in entries {
                    let selected = selected_folder.as_deref() == Some(id.as_str());
                    rows = rows.child(folder_row(
                        Some(id),
                        name,
                        None,
                        depth,
                        AppIcon::Folder,
                        selected,
                        colors,
                        cx,
                    ));
                }
            } else {
                let hits: Vec<_> = entries
                    .into_iter()
                    .filter(|(_, name, path, _)| {
                        name.to_lowercase().contains(&query)
                            || path.to_lowercase().contains(&query)
                    })
                    .collect();
                if hits.is_empty() {
                    rows = rows.child(
                        div()
                            .py(px(14.))
                            .w_full()
                            .text_center()
                            .text_size(ui_text_size(12.))
                            .text_color(colors.muted)
                            .child(tr("app.http.import_folder_empty")),
                    );
                }
                for (id, name, path, _depth) in hits {
                    let parent = path
                        .rsplit_once('/')
                        .map(|(parent, _)| parent.replace('/', " / "));
                    let selected = selected_folder.as_deref() == Some(id.as_str());
                    rows = rows.child(folder_row(
                        Some(id),
                        name,
                        parent,
                        0,
                        AppIcon::Folder,
                        selected,
                        colors,
                        cx,
                    ));
                }
            }
            let popup = div()
                .w(px(482.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow_md()
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        if let Some(draft) = this.http_import_modal.as_mut() {
                            draft.folder_picker_anchor = None;
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .child(
                    div().p(px(6.)).child(
                        div()
                            .h(px(30.))
                            .px(px(9.))
                            .mb(px(5.))
                            .rounded(colors.radius)
                            .border_1()
                            .border_color(colors.border)
                            .bg(colors.panel_bg)
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(app_icon(AppIcon::Search, 13., colors.muted))
                            .child(
                                Input::new(&draft.folder_search)
                                    .h(px(26.))
                                    .border_0()
                                    .bg(gpui::transparent_black()),
                            ),
                    ),
                )
                .child(rows)
                .debug_selector(|| "http-import-folder-popover".to_string());
            deferred(
                anchored()
                    .anchor(Anchor::TopLeft)
                    .position(point(anchor.x, anchor.y + px(4.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(popup),
            )
            .with_priority(2)
        });

        let header = div()
            .flex_none()
            .px(px(18.))
            .pt(px(14.))
            .pb(px(13.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .text_size(ui_text_size(15.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(tr("app.http.import_title")),
            )
            .child(div().flex_1())
            .child(
                div()
                    .debug_selector(|| "http-import-close".to_string())
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded(colors.radius)
                    .hover(move |style| style.bg(colors.hover))
                    .child(app_icon(AppIcon::Close, 14., colors.muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.http_import_close(cx)),
                    ),
            );

        let folder_name_missing = draft.folder_strategy == HttpImportFolderStrategy::NewFolder
            && draft.folder_name.read(cx).value().trim().is_empty();
        let import_disabled = folder_name_missing
            || if draft.format == HttpImportFormat::Curl {
                draft.curl_text.read(cx).value().trim().is_empty()
            } else if draft.format == HttpImportFormat::Custom
                && draft.data_source == HttpImportDataSource::Request
            {
                draft.request_id.is_none() || draft.script.is_none()
            } else {
                draft.file.is_none()
                    || (draft.format == HttpImportFormat::Custom && draft.script.is_none())
            };
        let confirm_hint = draft.confirm_run.then(|| {
            let method = selected_request
                .as_ref()
                .map(|request| request.method.clone())
                .unwrap_or_default();
            div()
                .mx(px(18.))
                .mb(px(12.))
                .px(px(8.))
                .py(px(6.))
                .rounded(colors.radius)
                .bg(colors.warning.opacity(0.12))
                .text_size(ui_text_size(11.))
                .text_color(colors.warning)
                .child(
                    tr("app.http.import_request_confirm")
                        .replace("%{method}", &method.to_uppercase()),
                )
        });
        let footer_summary: SharedString = if let Some((count, _)) = preview_counts {
            tr("app.http.import_footer_summary")
                .replace("%{count}", &count.to_string())
                .replace("%{target}", &target_label)
                .into()
        } else if preview_failed {
            tr("app.http.import_footer_invalid")
        } else if is_custom {
            tr("app.http.import_footer_script")
                .replace("%{target}", &target_label)
                .into()
        } else {
            tr("app.http.import_footer_empty")
        };
        let footer = div()
            .h(px(56.))
            .flex_none()
            .px(px(18.))
            .border_t_1()
            .border_color(colors.border_soft)
            .flex()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(ui_text_size(12.))
                    .text_color(colors.muted)
                    .child(footer_summary),
            )
            .child(
                Button::new("http-import-cancel")
                    .debug_selector(|| "http-import-cancel".to_string())
                    .label(tr("app.common.cancel"))
                    .small()
                    .on_click(cx.listener(|this, _, _, cx| this.http_import_close(cx))),
            )
            .child(
                Button::new("http-import-run")
                    .debug_selector(|| "http-import-run".to_string())
                    .label(tr("app.http.import"))
                    .small()
                    .primary()
                    .disabled(import_disabled)
                    .on_click(cx.listener(|this, _, _, cx| this.http_import_run(cx))),
            );

        let body = div()
            .flex_1()
            .min_h(px(0.))
            .border_t_1()
            .border_color(colors.border_soft)
            .flex()
            .child(rail)
            .child(pane);

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .debug_selector(|| "http-import-modal".to_string())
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
                    .w(px(680.))
                    .max_h(gpui::relative(0.88))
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
                    .when(
                        draft.request_picker_anchor.is_some() || draft.folder_picker_anchor.is_some(),
                        |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .occlude()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(draft) = this.http_import_modal.as_mut() {
                                                draft.request_picker_anchor = None;
                                                draft.folder_picker_anchor = None;
                                            }
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    ),
                            )
                        },
                    )
                    .child(header)
                    .child(body)
                    .when_some(confirm_hint, |this, hint| this.child(hint))
                    .child(footer),
            )
            .when_some(request_picker, |this, popup| this.child(popup))
            .when_some(folder_picker, |this, popup| this.child(popup))
    }

    fn http_cookie_modal(
        &mut self,
        colors: UiColors,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(draft) = self.http_cookie_modal.clone() else {
            return div();
        };
        let title = if draft.editing_id.is_some() {
            tr("app.http.cookie_edit")
        } else {
            tr("app.http.cookie_add")
        };
        let field = |label: SharedString, entity: &Entity<InputState>, selector: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(label),
                )
                .child(
                    div()
                        .debug_selector(move || selector.to_string())
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.input_bg)
                        .child(Input::new(entity).h(px(30.)).border_0().bg(gpui::transparent_black())),
                )
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .debug_selector(|| "http-cookie-modal".to_string())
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
                    .w(px(520.))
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
                                    .child(title),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "http-cookie-close".to_string())
                                    .size(px(24.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .rounded(colors.radius)
                                    .hover(move |style| style.bg(colors.hover))
                                    .child(app_icon(AppIcon::Close, 14., colors.muted))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.http_cookie_cancel(cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(field(
                                tr("app.http.cookie_domain"),
                                &draft.domain,
                                "http-cookie-domain",
                            ))
                            .child(field(
                                tr("app.http.cookie_path"),
                                &draft.path,
                                "http-cookie-path",
                            ))
                            .child(field(
                                tr("app.http.cookie_name"),
                                &draft.name,
                                "http-cookie-name",
                            ))
                            .child(field(
                                tr("app.http.cookie_value"),
                                &draft.value,
                                "http-cookie-value",
                            ))
                            .child(
                                div()
                                    .debug_selector(|| "http-cookie-secure".to_string())
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Checkbox::new("http-cookie-secure-checkbox")
                                            .checked(draft.secure)
                                            .on_click(cx.listener(|this, checked, _, cx| {
                                                if let Some(modal) =
                                                    this.http_cookie_modal.as_mut()
                                                {
                                                    modal.secure = *checked;
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_text_size(12.))
                                            .child(tr("app.http.cookie_secure")),
                                    ),
                            ),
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
                                agent_surface::surface_button(
                                    "http-cookie-cancel",
                                    tr("app.common.cancel"),
                                    |this, _, cx| this.http_cookie_cancel(cx),
                                    cx,
                                )
                                .small(),
                            )
                            .child(
                                Button::new("http-cookie-save")
                                    .debug_selector(|| "http-cookie-save".to_string())
                                    .label(tr("app.http.save"))
                                    .small()
                                    .primary()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.http_cookie_save(cx)
                                    })),
                            ),
                    ),
            )
    }

    fn http_case_dialog(&self, colors: UiColors, cx: &mut Context<Self>) -> Div {
        let Some(dialog) = self.http_case_dialog.clone() else {
            return div();
        };
        let radio = |kind: HttpCaseKind, active: bool, selector: &'static str| {
            Radio::new(selector)
                .debug_selector(move || selector.to_string())
                .label(kind.label())
                .checked(active)
                .on_change(cx.listener(move |this, checked, _, cx| {
                    if *checked {
                        if let Some(dialog) = this.http_case_dialog.as_mut() {
                            dialog.kind = kind;
                        }
                        cx.notify();
                    }
                }))
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .debug_selector(|| "http-case-dialog".to_string())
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
                    .w(px(480.))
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
                                    .child(tr("app.http.case_dialog_title")),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "http-case-close".to_string())
                                    .size(px(24.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .rounded(colors.radius)
                                    .hover(move |style| style.bg(colors.hover))
                                    .child(app_icon(AppIcon::Close, 14., colors.muted))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                        this.http_case_dialog_cancel(cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .p_4()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(tr("app.http.case_name")),
                                    )
                                    .child(
                                        div()
                                            .debug_selector(|| "http-case-name".to_string())
                                            .rounded(colors.radius)
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.input_bg)
                                            .child(
                                                Input::new(&dialog.name_input)
                                                    .h(px(32.))
                                                    .border_0()
                                                    .bg(gpui::transparent_black()),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(tr("app.http.case_type")),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_4()
                                            .child(radio(
                                                HttpCaseKind::Debug,
                                                dialog.kind == HttpCaseKind::Debug,
                                                "http-case-type-debug",
                                            ))
                                            .child(radio(
                                                HttpCaseKind::Test,
                                                dialog.kind == HttpCaseKind::Test,
                                                "http-case-type-test",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Checkbox::new("http-case-save-response")
                                            .debug_selector(|| {
                                                "http-case-save-response".to_string()
                                            })
                                            .checked(dialog.save_response)
                                            .disabled(!dialog.has_response)
                                            .on_click(cx.listener(
                                                |this, checked, _, cx| {
                                                    if let Some(dialog) =
                                                        this.http_case_dialog.as_mut()
                                                    {
                                                        dialog.save_response = *checked;
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_text_size(12.))
                                            .child(tr("app.http.case_save_response")),
                                    ),
                            ),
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
                                agent_surface::surface_button(
                                    "http-case-cancel",
                                    tr("app.common.cancel"),
                                    |this, _, cx| this.http_case_dialog_cancel(cx),
                                    cx,
                                )
                                .small(),
                            )
                            .child(
                                Button::new("http-case-confirm")
                                    .debug_selector(|| "http-case-confirm".to_string())
                                    .label(tr("app.http.save"))
                                    .small()
                                    .primary()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.http_case_save(cx)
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
        let input = self
            .http_auth_inputs
            .entry((tab_id, field))
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(label)
                        .default_value(default.to_string())
                })
            })
            .clone();
        if !self
            .http_auth_value_subscriptions
            .contains_key(&(tab_id, field))
        {
            let subscription = cx.subscribe_in(
                &input,
                window,
                move |this: &mut NavicatMain, _input, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.http_oauth2_status.remove(&tab_id);
                        this.http_mark_dirty(tab_id, cx);
                    }
                },
            );
            self.http_auth_value_subscriptions
                .insert((tab_id, field), subscription);
        }
        input
    }

    /// 启动 OAuth 2.0 授权码流程：绑定回调端口、打开系统浏览器，后台等待回调。
    fn http_oauth2_authorize(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let config = self.http_auth_config(tab_id, cx);
        let pending = match fluxdb_app::http_oauth2_begin_authorization(&config.fields) {
            Ok(pending) => pending,
            Err(message) => {
                self.show_message(message, AppMessageKind::Error, cx);
                return;
            }
        };
        let url = pending.authorization_url().to_string();
        let transport = self
            .http_request_transport(tab_id)
            .effective(&self.controller.state().settings.http_network);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(previous) = self.http_oauth2_cancel.insert(tab_id, cancel.clone()) {
            previous.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.http_oauth2_status
            .insert(tab_id, tr("app.http.auth.oauth2_authorizing").to_string());
        cx.open_url(&url);
        let task = self.spawn_background_task(
            move || fluxdb_app::http_oauth2_finish_authorization(pending, &transport, &cancel),
            move |this, result, cx| {
                this.http_oauth2_tasks.remove(&tab_id);
                this.http_oauth2_cancel.remove(&tab_id);
                match result {
                    Ok(()) => {
                        this.http_oauth2_status.insert(
                            tab_id,
                            tr("app.http.auth.oauth2_authorized").to_string(),
                        );
                        this.show_message(
                            tr("app.http.auth.oauth2_authorized"),
                            AppMessageKind::Success,
                            cx,
                        );
                    }
                    Err(message) => {
                        this.http_oauth2_status
                            .insert(tab_id, tr("app.http.auth.oauth2_failed").to_string());
                        this.show_message(message, AppMessageKind::Error, cx);
                    }
                }
            },
            cx,
        );
        self.http_oauth2_tasks.insert(tab_id, task);
        cx.notify();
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
        let input = self
            .http_auth_textareas
            .entry((tab_id, field))
            .or_insert_with(|| {
                cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .rows(4)
                        .placeholder(label)
                        .default_value(default.to_string())
                })
            })
            .clone();
        if !self
            .http_auth_value_subscriptions
            .contains_key(&(tab_id, field))
        {
            let subscription = cx.subscribe_in(
                &input,
                window,
                move |this: &mut NavicatMain, _input, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.http_oauth2_status.remove(&tab_id);
                        this.http_mark_dirty(tab_id, cx);
                    }
                },
            );
            self.http_auth_value_subscriptions
                .insert((tab_id, field), subscription);
        }
        input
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
    /// 请求自身保存的鉴权配置，不展开父级继承；保存时用它避免把父级凭据复制进请求。
    fn http_request_auth_config(&self, tab_id: TabId, cx: &App) -> HttpAuthConfig {
        let kind = self
            .http_auth_kind
            .get(&tab_id)
            .copied()
            .unwrap_or(HttpAuthKind::Inherit);
        let mut config = HttpAuthConfig::new(kind);
        for spec in http_auth_field_specs(kind) {
            config.fields.insert(
                spec.key.to_string(),
                self.http_auth_value(tab_id, spec.key, cx),
            );
        }
        config
    }

    fn http_auth_config(&self, tab_id: TabId, cx: &App) -> HttpAuthConfig {
        // 新草稿与旧记录（未存 auth_kind）默认继承父级。
        let kind = self
            .http_auth_kind
            .get(&tab_id)
            .copied()
            .unwrap_or(HttpAuthKind::Inherit);
        // 本请求选了「继承」时，从最近到最外层找第一个明确配置的文件夹鉴权。
        if kind == HttpAuthKind::Inherit {
            for folder_id in self.http_tab_inheritance_chain(tab_id).iter().rev() {
                let Some(settings) = self.http_folder_settings.get(folder_id) else {
                    continue;
                };
                let folder_kind = http_folder_auth_kind(settings);
                if folder_kind == HttpAuthKind::Inherit {
                    continue;
                }
                let mut config = HttpAuthConfig::new(folder_kind);
                for spec in http_auth_field_specs(folder_kind) {
                    config.fields.insert(
                        spec.key.to_string(),
                        settings
                            .auth_fields
                            .get(spec.key)
                            .cloned()
                            .unwrap_or_else(|| spec.default.to_string()),
                    );
                }
                return config;
            }
            return HttpAuthConfig::new(HttpAuthKind::None);
        }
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
        let mut pre_scripts = self.http_script_selections_for_save(tab_id, false);
        let mut post_scripts = self.http_script_selections_for_save(tab_id, true);
        let pre_source = self.http_script_source(tab_id, false, cx);
        let post_source = self.http_script_source(tab_id, true, cx);
        // 顺序条目与源码一起落盘；旧数据首次保存时补上内联脚本条目。
        normalize_http_script_selections(&mut pre_scripts, &pre_source);
        normalize_http_script_selections(&mut post_scripts, &post_source);
        let body_kind = *self.http_body_kinds.entry(tab_id).or_default();
        let body_language = *self.http_body_languages.entry(tab_id).or_default();
        let body_fields = self.http_body_all_fields(tab_id, cx);
        let auth = self.http_request_auth_config(tab_id, cx);
        let transport = self.http_request_transport(tab_id);
        let path_params = self.http_path_params_for_save(tab_id, &url_text, cx);
        let saved = fluxdb_core::SavedHttpRequest {
            id: id.clone(),
            name,
            kind: String::new(),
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
            path_params,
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
        self.http_clear_dirty(tab_id, cx);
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

    /// 在指定文件夹（`None` = 最外层）新建 WebSocket 草稿；首次保存时才落树。
    fn open_websocket_in_folder(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        let event = self.dispatch(AppCommand::OpenWebSocket, cx);
        if let AppEvent::TabOpened(tab_id) = &event {
            self.http_pending_folders.insert(*tab_id, folder.clone());
            if let Some(folder) = &folder {
                self.http_folder_collapsed.remove(folder);
                self.http_collections_open = true;
            }
            self.http_focus_folder = folder;
        }
        self.apply_app_event(&event, cx);
        self.show_connection_browser = true;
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
        self.http_clear_dirty(tab_id, cx);
        self.show_connection_browser = true;
        cx.notify();
    }

    /// 用已保存记录补齐空白标签；只填核心请求状态，输入实体在首次渲染时按状态创建。
    fn fill_blank_http_tab_from_saved(
        &mut self,
        tab_id: TabId,
        saved: &fluxdb_core::SavedHttpRequest,
        cx: &mut Context<Self>,
    ) {
        let method = HttpMethod::parse(&saved.method).unwrap_or(HttpMethod::Get);
        self.dispatch(
            AppCommand::UpdateHttpRequest {
                tab_id,
                method,
                url: saved.url.clone(),
                headers: saved.headers.clone(),
                body: saved.body.clone(),
            },
            cx,
        );
        self.dispatch(
            AppCommand::SetHttpRequestName {
                tab_id,
                name: Some(saved.name.clone()),
            },
            cx,
        );
        self.dispatch(
            AppCommand::SetHttpRequestHost {
                tab_id,
                host_override: saved.host_override.clone(),
            },
            cx,
        );
        self.dispatch(
            AppCommand::SetHttpTransportSettings {
                tab_id,
                transport: saved.transport.clone(),
            },
            cx,
        );
        self.http_body_kinds
            .insert(tab_id, HttpBodyKind::parse(&saved.body_kind));
        self.http_body_languages
            .insert(tab_id, HttpRawLanguage::parse(&saved.body_language));
        // 脚本库条目与内联源码随记录保存；空白标签复用时要一并补齐，
        // 否则脚本分区显示为空，下一次保存还会覆盖已落盘的内容。
        let mut pre_scripts = saved.pre_request_scripts.clone();
        let mut post_scripts = saved.post_response_scripts.clone();
        normalize_http_script_selections(&mut pre_scripts, &saved.pre_request_source);
        normalize_http_script_selections(&mut post_scripts, &saved.post_response_source);
        self.http_pre_script_selections.insert(tab_id, pre_scripts);
        self.http_post_script_selections.insert(tab_id, post_scripts);
        self.http_clear_dirty(tab_id, cx);
    }

    /// 把已保存请求完整载入指定 HTTP 标签页（新建或显式覆盖时复用）。
    ///
    /// 会先覆盖 URL、请求头、正文、参数/路径/鉴权/脚本与保存绑定，再清除脏标记；
    /// 调用方随后可在同一标签上叠加临时参数。
    fn load_http_saved_request_into_tab(
        &mut self,
        tab_id: TabId,
        saved: &fluxdb_core::SavedHttpRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let method = HttpMethod::parse(&saved.method).unwrap_or(HttpMethod::Get);
        self.dispatch(
            AppCommand::UpdateHttpRequest {
                tab_id,
                method,
                url: saved.url.clone(),
                headers: saved.headers.clone(),
                body: saved.body.clone(),
            },
            cx,
        );
        self.dispatch(
            AppCommand::SetHttpRequestName {
                tab_id,
                name: Some(saved.name.clone()),
            },
            cx,
        );
        self.dispatch(
            AppCommand::SetHttpRequestHost {
                tab_id,
                host_override: saved.host_override.clone(),
            },
            cx,
        );
        self.dispatch(
            AppCommand::SetHttpTransportSettings {
                tab_id,
                transport: saved.transport.clone(),
            },
            cx,
        );
        self.http_tab_saved_id.insert(tab_id, saved.id.clone());
        self.http_focus_folder = saved.folder_id.clone();

        // 路径变量原值随记录加密保存；先清掉旧标签遗留值再回填。
        self.http_path_param_values
            .retain(|(owner, _), _| *owner != tab_id);
        for param in &saved.path_params {
            self.http_path_param_values
                .insert((tab_id, param.name.clone()), param.clone());
            if let Some((input, _)) = self
                .http_path_param_inputs
                .get(&(tab_id, param.name.clone()))
                .cloned()
            {
                input.update(cx, |input, cx| {
                    input.set_value(param.value.clone(), window, cx)
                });
            }
        }

        let request = HttpRequestState {
            method,
            url: saved.url.clone(),
            host_override: saved.host_override.clone(),
            headers: saved.headers.clone(),
            body: saved.body.clone(),
            ..HttpRequestState::new()
        };
        let (url_input, headers_input, body_input) =
            self.http_request_inputs(tab_id, &request, window, cx);
        url_input.update(cx, |input, cx| {
            input.set_value(saved.url.clone(), window, cx)
        });
        headers_input.update(cx, |input, cx| {
            input.set_value(saved.headers.clone(), window, cx)
        });
        body_input.update(cx, |editor, cx| {
            editor.set_value(saved.body.clone(), window, cx)
        });
        if !http_url_is_absolute(&saved.url) {
            let host_input = self.http_host_input(tab_id, &request, window, cx);
            let host = saved
                .host_override
                .clone()
                .unwrap_or_else(|| self.http_env_base_url(self.http_active_environment.as_deref()));
            host_input.update(cx, |input, cx| input.set_value(host, window, cx));
        }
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
                    is_file: false,
                    description: String::new(),
                })
                .collect();
        }
        self.http_replace_body_rows(tab_id, &body_fields, window, cx);
        // 鉴权配置随记录加密保存；打开时回填类型与表单值。
        let auth_kind = if saved.auth_kind.trim().is_empty() {
            HttpAuthKind::Inherit
        } else {
            HttpAuthKind::from_str(&saved.auth_kind)
        };
        self.http_auth_kind.insert(tab_id, auth_kind);
        self.http_oauth2_status.remove(&tab_id);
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
        let mut pre_scripts = saved.pre_request_scripts.clone();
        let mut post_scripts = saved.post_response_scripts.clone();
        normalize_http_script_selections(&mut pre_scripts, &saved.pre_request_source);
        normalize_http_script_selections(&mut post_scripts, &saved.post_response_source);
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
        self.http_reload_param_rows(tab_id, &url_input, window, cx);
        let header_count = Self::http_parse_header_rows(&saved.headers).len();
        self.http_header_row_counts.insert(tab_id, header_count);
        let _ = self.http_header_rows(tab_id, &headers_input, window, cx);
        self.http_reload_header_rows(tab_id, &headers_input, window, cx);
        self.http_clear_dirty(tab_id, cx);
        self.save_workspace_snapshot();
        self.show_connection_browser = true;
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
        // WebSocket 记录复用同一张加密表与侧边栏，打开时走各自的工作台。
        if saved.is_websocket() {
            self.open_websocket_saved_request(&saved, cx);
            return;
        }
        if let Some(tab_id) = self
            .http_tab_saved_id
            .iter()
            .find(|(_, id)| id.as_str() == saved_id)
            .map(|(tab_id, _)| *tab_id)
        {
            let blank = self
                .controller
                .state()
                .tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| {
                    matches!(
                        &tab.kind,
                        TabKind::HttpRequest(request) if http_request_is_blank(request)
                    )
                });
            if blank {
                self.fill_blank_http_tab_from_saved(tab_id, &saved, cx);
                self.save_workspace_snapshot();
            }
            self.dispatch(AppCommand::ActivateTab(tab_id), cx);
            self.http_focus_folder = saved.folder_id.clone();
            self.show_connection_browser = true;
            cx.notify();
            return;
        }
        let event = self.dispatch(AppCommand::OpenHttpRequest, cx);
        let AppEvent::TabOpened(tab_id) = event else {
            return;
        };
        self.load_http_saved_request_into_tab(tab_id, &saved, window, cx);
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
        let mut tab_ids: Vec<TabId> = self
            .http_tab_saved_id
            .iter()
            .filter(|(_, id)| id.as_str() == saved_id)
            .map(|(tab_id, _)| *tab_id)
            .collect();
        tab_ids.extend(
            self.websocket_tab_saved_id
                .iter()
                .filter(|(_, id)| id.as_str() == saved_id)
                .map(|(tab_id, _)| *tab_id),
        );
        self.http_tab_saved_id.retain(|_, id| id != saved_id);
        self.websocket_tab_saved_id.retain(|_, id| id != saved_id);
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
            if let Err(error) = self.storage.delete_http_folder_settings(id) {
                tracing::warn!(error = %error, "删除 API 文件夹设置失败");
            }
            self.http_folder_settings.remove(id);
            self.http_folder_collapsed.remove(id);
        }
        if self
            .http_folder_settings_modal
            .as_ref()
            .is_some_and(|modal| folder_ids.contains(&modal.folder_id))
        {
            self.http_folder_settings_modal = None;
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
        let copy_name = self.http_copy_folder_name(&original.name, parent.as_deref());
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
                name: if folder.id == *folder_id {
                    copy_name.clone()
                } else {
                    folder.name.clone()
                },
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
        // 共享配置随文件夹一起复制，凭据仍只留在加密存储。
        for (old_id, new_id) in &id_map {
            let Some(settings) = self.http_folder_settings.get(old_id).cloned() else {
                continue;
            };
            if let Err(error) = self.storage.save_http_folder_settings(new_id, &settings) {
                tracing::warn!(error = %error, "复制 API 文件夹设置失败");
                continue;
            }
            self.http_folder_settings.insert(new_id.clone(), settings);
        }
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

    /// 复制文件夹的名称：原名 + copy；同父级已存在时追加序号。
    fn http_copy_folder_name(&self, base: &str, parent: Option<&str>) -> String {
        let mut index = 1;
        loop {
            let mut candidate = tr("app.http.copy_suffix").replace("%{name}", base);
            if index > 1 {
                candidate.push_str(&format!(" {index}"));
            }
            if self.http_child_folder_id(parent, &candidate, &[]).is_none() {
                return candidate;
            }
            index += 1;
        }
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

    /// 打开清空历史确认弹框；真正删除只由确认按钮触发。
    fn request_clear_http_history(&mut self, cx: &mut Context<Self>) {
        if !self.http_history.is_empty() {
            self.http_history_clear_confirm = true;
            cx.notify();
        }
    }

    fn cancel_clear_http_history(&mut self, cx: &mut Context<Self>) {
        self.http_history_clear_confirm = false;
        cx.notify();
    }

    fn confirm_clear_http_history(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.storage.clear_http_history() {
            // 删除失败时保留弹框，让用户能看到错误并重试。
            self.show_message(
                tr("app.http.history_clear_failed"),
                AppMessageKind::Error,
                cx,
            );
            tracing::warn!(error = %error, "清空 HTTP 历史失败");
            return;
        }
        self.http_history.clear();
        self.http_history_clear_confirm = false;
        self.show_message(tr("app.http.history_cleared"), AppMessageKind::Info, cx);
        cx.notify();
    }

    fn http_history_clear_modal(&self, colors: UiColors, cx: &mut Context<Self>) -> Div {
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.cancel_clear_http_history(cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .w(px(420.))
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
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .px_5()
                            .pt_4()
                            .pb_3()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(ui_text_size(17.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(tr("app.http.history_clear_title")),
                            )
                            .child(
                                div()
                                    .size(px(28.))
                                    .rounded(colors.radius)
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .hover(move |style| style.bg(colors.hover))
                                    .child(app_icon(AppIcon::Close, 15., colors.muted))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.cancel_clear_http_history(cx);
                                            cx.stop_propagation();
                                        }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .px_5()
                            .pb_4()
                            .text_size(ui_text_size(13.))
                            .text_color(colors.muted)
                            .child(tr("app.http.history_clear_message")),
                    )
                    .child(div().h(px(1.)).bg(colors.border_soft))
                    .child(
                        div()
                            .h(px(58.))
                            .px_5()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                agent_surface::surface_button(
                                    "http-history-clear-cancel",
                                    tr("app.common.cancel"),
                                    |this, _, cx| {
                                        this.cancel_clear_http_history(cx);
                                        cx.stop_propagation();
                                    },
                                    cx,
                                )
                                .debug_selector(|| "http-history-clear-cancel".into())
                                .w(px(78.)),
                            )
                            .child(
                                Button::new("http-history-clear-confirm")
                                    .debug_selector(|| "http-history-clear-confirm".into())
                                    .label(tr("app.http.history_clear_confirm"))
                                    .danger()
                                    .w(px(96.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.confirm_clear_http_history(cx);
                                        cx.stop_propagation();
                                    })),
                            ),
                    ),
            )
    }

    /// 打开新增/编辑 Cookie 弹框；编辑时保留原过期时间与 secure 标记。
    fn http_cookie_edit_open(
        &mut self,
        cookie: Option<fluxdb_core::HttpCookie>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 任何增删改都会改变列表，先取消可能残留的清空确认。
        self.http_cookies_clear_armed = false;
        let (editing_id, domain, path, name, value, secure, expires_at_ms) = match cookie {
            Some(cookie) => (
                Some(cookie.id),
                cookie.domain,
                cookie.path,
                cookie.name,
                cookie.value,
                cookie.secure,
                cookie.expires_at_ms,
            ),
            None => (
                None,
                String::new(),
                "/".to_string(),
                String::new(),
                String::new(),
                false,
                0,
            ),
        };
        self.http_cookie_modal = Some(HttpCookieDraft {
            editing_id,
            expires_at_ms,
            secure,
            domain: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("app.http.cookie_domain_hint"))
            }),
            path: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("app.http.cookie_path_hint"))
            }),
            name: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("app.http.cookie_name_hint"))
            }),
            value: cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("app.http.cookie_value_hint"))
            }),
        });
        let Some(draft) = self.http_cookie_modal.as_ref() else {
            return;
        };
        draft
            .domain
            .update(cx, |input, cx| input.set_value(domain, window, cx));
        draft
            .path
            .update(cx, |input, cx| input.set_value(path, window, cx));
        draft
            .name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        draft
            .value
            .update(cx, |input, cx| input.set_value(value, window, cx));
        cx.notify();
    }

    fn http_cookie_cancel(&mut self, cx: &mut Context<Self>) {
        self.http_cookie_modal = None;
        cx.notify();
    }

    fn http_cookie_save(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.http_cookie_modal.clone() else {
            return;
        };
        let domain = draft
            .domain
            .read(cx)
            .value()
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let name = draft.name.read(cx).value().trim().to_string();
        let value = draft.value.read(cx).value().to_string();
        let mut path = draft.path.read(cx).value().trim().to_string();
        if path.is_empty() {
            path = "/".to_string();
        }
        if !path.starts_with('/') {
            path.insert(0, '/');
        }
        // 空域名/名字无法匹配请求；换行会破坏 Cookie 请求头。
        if domain.is_empty()
            || name.is_empty()
            || [&domain, &name, &value, &path]
                .iter()
                .any(|part| part.contains(['\r', '\n']))
        {
            self.show_message(
                tr("app.http.cookie_invalid"),
                AppMessageKind::Error,
                cx,
            );
            return;
        }
        let cookie = fluxdb_core::HttpCookie {
            id: format!("{domain}|{path}|{name}"),
            domain,
            path,
            name,
            value,
            expires_at_ms: draft.expires_at_ms,
            secure: draft.secure,
        };
        if let Err(error) = self.storage.save_http_cookie(&cookie) {
            self.show_message(tr("app.http.save_failed"), AppMessageKind::Error, cx);
            tracing::warn!(error = %error, "保存 HTTP Cookie 失败");
            return;
        }
        if let Some(old_id) = draft.editing_id.as_deref()
            && old_id != cookie.id
        {
            if let Err(error) = self.storage.delete_http_cookie(old_id) {
                tracing::warn!(error = %error, "删除被重命名的 HTTP Cookie 失败");
            }
            self.http_cookies.retain(|item| item.id != old_id);
        }
        self.http_cookies.retain(|item| item.id != cookie.id);
        self.http_cookies.push(cookie);
        self.http_cookies.sort_by(|left, right| left.id.cmp(&right.id));
        self.http_cookie_modal = None;
        self.show_message(tr("app.http.cookie_saved"), AppMessageKind::Info, cx);
        cx.notify();
    }

    fn delete_http_cookie(&mut self, cookie_id: &str, cx: &mut Context<Self>) {
        self.http_cookies_clear_armed = false;
        if let Err(error) = self.storage.delete_http_cookie(cookie_id) {
            tracing::warn!(error = %error, "删除 HTTP Cookie 失败");
            return;
        }
        self.http_cookies.retain(|cookie| cookie.id != cookie_id);
        cx.notify();
    }

    /// 打开导出弹框；集合菜单默认勾选全部 HTTP 请求，
    /// 文件夹菜单只默认勾选该文件夹（含子文件夹）下的请求。
    fn http_export_open(
        &mut self,
        window: &mut Window,
        folder: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.export_search_placeholder"))
        });
        self._http_export_search_subscription = Some(cx.subscribe(
            &search,
            |_: &mut NavicatMain, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        let selected: BTreeSet<String> = match folder {
            Some(folder_id) => self
                .http_export_folder_request_ids(folder_id)
                .into_iter()
                .collect(),
            None => self
                .http_saved_requests
                .iter()
                .filter(|request| !request.is_websocket())
                .map(|request| request.id.clone())
                .collect(),
        };
        // 文件夹导出时展开其祖先链，让默认勾选项直接可见。
        let expanded = folder
            .map(|folder_id| {
                http_folder_chain(&self.http_folders, Some(folder_id))
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect()
            })
            .unwrap_or_default();
        self.http_export_modal = Some(HttpExportDraft {
            format: HttpExportFormat::OpenApi31,
            file_format: HttpExportFileFormat::Json,
            folder: folder.map(str::to_string),
            selected,
            expanded,
            dropdown_open: true,
            search,
        });
        cx.notify();
    }

    fn http_export_close(&mut self, cx: &mut Context<Self>) {
        self.http_export_modal = None;
        self._http_export_search_subscription = None;
        cx.notify();
    }

    /// 按勾选与格式生成文档并写入用户选择的文件；只写结构与参数名，
    /// 请求头、参数值、正文与鉴权凭据都不会进入文档。
    fn http_export_run(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.http_export_modal.clone() else {
            return;
        };
        let requests: Vec<fluxdb_core::SavedHttpRequest> = self
            .http_saved_requests
            .iter()
            .filter(|request| !request.is_websocket() && draft.selected.contains(&request.id))
            .cloned()
            .collect();
        if requests.is_empty() {
            return;
        }
        let title = self.http_export_title(draft.folder.as_deref());
        let mut document = match draft.format {
            HttpExportFormat::OpenApi31 => export_openapi_31(&self.http_folders, &requests, &title),
            HttpExportFormat::OpenApi30 => export_openapi_3(&self.http_folders, &requests, &title),
            HttpExportFormat::Swagger2 => export_swagger_2(&self.http_folders, &requests, &title),
            HttpExportFormat::Postman => export_postman(&self.http_folders, &requests, &title),
            HttpExportFormat::Html => export_html(&self.http_folders, &requests, &title),
        };
        if draft.format.supports_file_format() && draft.file_format == HttpExportFileFormat::Yaml {
            document = export_yaml(&document).unwrap_or(document);
        }
        let suggested = Self::http_export_suggested_name(&title, draft.format, draft.file_format);
        let receiver = cx.prompt_for_new_path(&default_data_export_directory(), Some(&suggested));
        self.http_export_modal = None;
        self._http_export_search_subscription = None;
        self._file_picker_task = Some(cx.spawn(async move |view, cx| {
            let result = receiver.await;
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| match result {
                    Ok(Ok(Some(path))) => match std::fs::write(&path, document.as_bytes()) {
                        Ok(()) => this.show_message(
                            tr("app.http.exported")
                                .replace("%{path}", &path.display().to_string()),
                            AppMessageKind::Success,
                            cx,
                        ),
                        Err(error) => {
                            tracing::warn!(error = %error, "写入 HTTP 导出文件失败");
                            this.show_message(
                                tr("app.http.export_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                    },
                    // 用户取消：不写文件，安静收尾。
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => {
                        this.show_message(
                            tr("app.http.export_failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.show_message(
                            tr("app.http.export_failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                });
            });
        }));
        cx.notify();
    }

    /// 建议文件名：集合名 + 格式 + 时间戳；HTML 固定 .html，其余按 JSON/YAML。
    fn http_export_suggested_name(
        title: &str,
        format: HttpExportFormat,
        file_format: HttpExportFileFormat,
    ) -> String {
        let extension = if format == HttpExportFormat::Html {
            "html"
        } else if format.supports_file_format() && file_format == HttpExportFileFormat::Yaml {
            "yaml"
        } else {
            "json"
        };
        let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        format!(
            "{}-{}-{timestamp}.{extension}",
            safe_data_export_filename_segment(title),
            format.as_str()
        )
    }

    /// 文档标题：文件夹导出用文件夹名，集合导出用首个顶层文件夹名。
    fn http_export_title(&self, folder: Option<&str>) -> String {
        folder
            .and_then(|folder_id| http_folder_by_id(&self.http_folders, folder_id))
            .map(|folder| folder.name.clone())
            .or_else(|| {
                self.http_folders
                    .iter()
                    .find(|folder| folder.parent_id.is_none())
                    .map(|folder| folder.name.clone())
            })
            .unwrap_or_else(|| "FluxDB API".to_string())
    }

    /// 文件夹（含子文件夹）下的全部 HTTP 请求 id。
    fn http_export_folder_request_ids(&self, folder_id: &str) -> Vec<String> {
        self.http_saved_requests
            .iter()
            .filter(|request| !request.is_websocket())
            .filter(|request| {
                request
                    .folder_id
                    .as_deref()
                    .is_some_and(|id| http_folder_in_subtree(&self.http_folders, folder_id, id))
            })
            .map(|request| request.id.clone())
            .collect()
    }

    /// 搜索命中的请求；匹配名称、URL 或所在文件夹路径。
    fn http_export_visible_requests(&self, query: &str) -> BTreeSet<String> {
        let query = query.trim().to_lowercase();
        self.http_saved_requests
            .iter()
            .filter(|request| !request.is_websocket())
            .filter(|request| {
                query.is_empty()
                    || request.name.to_lowercase().contains(&query)
                    || request.url.to_lowercase().contains(&query)
                    || http_folder_path(&self.http_folders, request.folder_id.as_deref())
                        .to_lowercase()
                        .contains(&query)
            })
            .map(|request| request.id.clone())
            .collect()
    }

    fn http_export_tree_rows(
        &self,
        level: Option<(&str, usize)>,
        draft: &HttpExportDraft,
        visible: &BTreeSet<String>,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let parent = level.map(|(id, _)| id);
        let depth = level.map_or(1, |(_, depth)| depth);
        let mut rows = Vec::new();
        let mut folders: Vec<&fluxdb_core::HttpFolder> = self
            .http_folders
            .iter()
            .filter(|folder| folder.parent_id.as_deref() == parent)
            .collect();
        folders.sort_by_key(|folder| folder.sort_order);
        for folder in folders {
            let ids = self.http_export_folder_request_ids(&folder.id);
            if !ids.iter().any(|id| visible.contains(id)) {
                continue;
            }
            let selected_count = ids
                .iter()
                .filter(|id| draft.selected.contains(*id))
                .count();
            let checked = !ids.is_empty() && selected_count == ids.len();
            let partial = selected_count > 0 && !checked;
            let open = draft.expanded.contains(&folder.id);
            let folder_id = folder.id.clone();
            let expand_id = folder_id.clone();
            let toggle_ids = ids.clone();
            let row_selector = format!("http-export-folder:{}", folder.id);
            let twisty_selector = format!("http-export-expand:{}", folder.id);
            let checkbox_selector = format!("http-export-check:folder:{}", folder.id);
            rows.push(
                div()
                    .id(SharedString::from(row_selector.clone()))
                    .debug_selector(move || row_selector.clone())
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl(px(8. + depth as f32 * 18.))
                    .pr_2()
                    .rounded(colors.radius)
                    .cursor_pointer()
                    .hover(move |style| style.bg(colors.hover))
                    .child(
                        div()
                            .id(SharedString::from(twisty_selector.clone()))
                            .debug_selector(move || twisty_selector.clone())
                            .size(px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(3.))
                            .hover(move |style| style.bg(colors.border_soft))
                            .child(app_icon(
                                if open {
                                    AppIcon::ChevronDown
                                } else {
                                    AppIcon::ChevronRight
                                },
                                12.,
                                colors.muted,
                            ))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(draft) = this.http_export_modal.as_mut()
                                        && !draft.expanded.remove(&folder_id)
                                    {
                                        draft.expanded.insert(folder_id.clone());
                                    }
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                    .child(http_export_checkbox(
                        checkbox_selector,
                        checked,
                        partial,
                        colors,
                        cx,
                        move |this, cx| {
                            if let Some(draft) = this.http_export_modal.as_mut() {
                                for id in &toggle_ids {
                                    if checked {
                                        draft.selected.remove(id);
                                    } else {
                                        draft.selected.insert(id.clone());
                                    }
                                }
                            }
                            cx.notify();
                        },
                    ))
                    .child(app_icon(AppIcon::Folder, 14., colors.muted))
                    .child(
                        div()
                            .text_size(ui_text_size(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(SharedString::from(folder.name.clone())),
                    )
                    .child(
                        div()
                            .text_size(ui_text_size(10.5))
                            .text_color(colors.muted)
                            .child(SharedString::from(format!("({})", ids.len()))),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(draft) = this.http_export_modal.as_mut()
                                && !draft.expanded.remove(&expand_id)
                            {
                                draft.expanded.insert(expand_id.clone());
                            }
                            cx.notify();
                        }),
                    ),
            );
            if open {
                rows.extend(self.http_export_tree_rows(
                    Some((folder.id.as_str(), depth + 1)),
                    draft,
                    visible,
                    colors,
                    cx,
                ));
            }
        }
        let mut requests: Vec<&fluxdb_core::SavedHttpRequest> = self
            .http_saved_requests
            .iter()
            .filter(|request| request.folder_id.as_deref() == parent && !request.is_websocket())
            .collect();
        requests.sort_by_key(|request| request.sort_order);
        for request in requests {
            if !visible.contains(&request.id) {
                continue;
            }
            let request_id = request.id.clone();
            let selected = draft.selected.contains(&request_id);
            let method = request.method.to_ascii_uppercase();
            let method_color = match method.as_str() {
                "GET" => colors.success,
                "POST" | "PATCH" => colors.warning,
                "PUT" => colors.info,
                "DELETE" => colors.danger,
                _ => colors.muted,
            };
            let row_selector = format!("http-export-request:{}", request.id);
            let checkbox_selector = format!("http-export-check:request:{}", request.id);
            let toggle_id = request_id.clone();
            let path = http_export_request_path(&request.url);
            rows.push(
                div()
                    .id(SharedString::from(row_selector.clone()))
                    .debug_selector(move || row_selector.clone())
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl(px(38. + depth as f32 * 18.))
                    .pr_2()
                    .rounded(colors.radius)
                    .cursor_pointer()
                    .hover(move |style| style.bg(colors.hover))
                    .child(http_export_checkbox(
                        checkbox_selector,
                        selected,
                        false,
                        colors,
                        cx,
                        move |this, cx| {
                            if let Some(draft) = this.http_export_modal.as_mut() {
                                if selected {
                                    draft.selected.remove(&toggle_id);
                                } else {
                                    draft.selected.insert(toggle_id.clone());
                                }
                            }
                            cx.notify();
                        },
                    ))
                    .child(
                        div()
                            .w(px(42.))
                            .flex_none()
                            .text_size(ui_text_size(10.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(method_color)
                            .child(SharedString::from(method)),
                    )
                    .child(
                        div()
                            .max_w(px(180.))
                            .truncate()
                            .text_size(ui_text_size(12.))
                            .child(SharedString::from(request.name.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(ui_text_size(10.5))
                            .text_color(colors.muted)
                            .child(SharedString::from(path)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(draft) = this.http_export_modal.as_mut() {
                                if selected {
                                    draft.selected.remove(&request_id);
                                } else {
                                    draft.selected.insert(request_id.clone());
                                }
                            }
                            cx.notify();
                        }),
                    ),
            );
        }
        rows
    }

    fn http_export_format_card(
        &self,
        format: HttpExportFormat,
        selected: bool,
        colors: UiColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (label, icon, icon_color) = match format {
            HttpExportFormat::OpenApi31 => ("OpenAPI 3.1", AppIcon::OpenApi, rgb(0x6ba539)),
            HttpExportFormat::OpenApi30 => ("OpenAPI 3.0", AppIcon::OpenApi, rgb(0x6ba539)),
            HttpExportFormat::Swagger2 => ("Swagger 2.0", AppIcon::Swagger, rgb(0x79b52b)),
            HttpExportFormat::Postman => ("Postman", AppIcon::Postman, rgb(0xff6c37)),
            HttpExportFormat::Html => ("HTML", AppIcon::Html5, rgb(0xe34f26)),
        };
        let selector = format!("http-export-format:{}", format.as_str());
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .flex_1()
            .min_w(px(0.))
            .h(px(66.))
            .relative()
            .rounded(colors.radius_lg)
            .border_1()
            .border_color(if selected { colors.info } else { colors.border })
            .bg(if selected {
                colors.panel_alt
            } else {
                colors.input_bg
            })
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .cursor_pointer()
            .hover(move |style| style.border_color(colors.muted))
            .child(app_icon(icon, 22., icon_color))
            .child(
                div()
                    .text_size(ui_text_size(11.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(label),
            )
            .when(selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(6.))
                        .right(px(6.))
                        .size(px(14.))
                        .rounded_full()
                        .bg(colors.info)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(app_icon(AppIcon::Check, 9., colors.panel_bg)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(draft) = this.http_export_modal.as_mut() {
                        draft.format = format;
                        if !format.supports_file_format() {
                            draft.file_format = HttpExportFileFormat::Json;
                        }
                    }
                    cx.notify();
                }),
            )
    }

    /// 打开导入弹框；文件夹菜单打开时导入内容挂到该文件夹下。
    fn http_import_open(
        &mut self,
        window: &mut Window,
        folder: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self._http_import_task = None;
        let request_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.import_request_search"))
        });
        self._http_import_search_subscription = Some(cx.subscribe(
            &request_search,
            |_: &mut NavicatMain, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        let folder_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.import_folder_search"))
        });
        self._http_import_folder_search_subscription = Some(cx.subscribe(
            &folder_search,
            |_: &mut NavicatMain, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        let body_override = cx.new(|cx| TextareaState::new(window, cx).rows(4));
        self._http_import_body_subscription = Some(cx.subscribe(
            &body_override,
            |this: &mut NavicatMain, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(draft) = this.http_import_modal.as_mut()
                {
                    draft.body_override_error = None;
                    cx.notify();
                }
            },
        ));
        let curl_text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
                .placeholder(tr("app.http.import_curl_placeholder"))
        });
        self._http_import_curl_subscription = Some(cx.subscribe(
            &curl_text,
            |this: &mut NavicatMain, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.http_import_refresh_preview(cx);
                    cx.notify();
                }
            },
        ));
        let folder_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.import_folder_name_placeholder"))
        });
        self._http_import_folder_subscription = Some(cx.subscribe(
            &folder_name,
            |_: &mut NavicatMain, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            },
        ));
        self.http_import_preview = None;
        self.http_import_modal = Some(HttpImportDraft {
            format: HttpImportFormat::OpenApi,
            folder: folder.map(str::to_string),
            folder_strategy: HttpImportFolderStrategy::Document,
            folder_name,
            file: None,
            curl_text,
            script: None,
            data_source: HttpImportDataSource::File,
            request_id: None,
            request_picker_anchor: None,
            request_search,
            folder_picker_anchor: None,
            folder_search,
            server_index: 0,
            har_only_xhr: true,
            har_skip_static: true,
            preview_open: false,
            confirm_run: false,
            params_tab: HttpImportParamsTab::Variables,
            param_rows: Vec::new(),
            body_override,
            body_override_initial: String::new(),
            body_override_error: None,
        });
        cx.notify();
    }

    /// 切到自定义导入时恢复上次的数据来源、请求、脚本与目录策略；失效引用直接清空。
    fn http_import_restore_custom_defaults(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let defaults = self
            .controller
            .state()
            .settings
            .http_import_defaults
            .clone();
        let source = match defaults.source.as_str() {
            "request" => HttpImportDataSource::Request,
            _ => HttpImportDataSource::File,
        };
        let strategy = match defaults.folder_strategy.as_str() {
            "new" => HttpImportFolderStrategy::NewFolder,
            "current" => HttpImportFolderStrategy::CurrentFolder,
            _ => HttpImportFolderStrategy::Document,
        };
        let request_id = defaults.request_id.filter(|id| {
            self.http_saved_requests
                .iter()
                .any(|request| &request.id == id && !request.is_websocket())
        });
        let script = defaults
            .script_id
            .filter(|id| {
                self.http_scripts.iter().any(|script| {
                    &script.id == id && script.kind == fluxdb_core::HttpScriptKind::Import
                })
            })
            .map(|id| HttpImportScriptSource::Library { id })
            .or_else(|| {
                defaults
                    .script_path
                    .filter(|path| std::path::Path::new(path).is_file())
                    .map(|path| HttpImportScriptSource::File(path.into()))
            });
        let folder_name = self.http_import_modal.as_mut().map(|draft| {
            draft.data_source = source;
            draft.folder_strategy = strategy;
            draft.request_id = request_id.clone();
            draft.script = script;
            draft.folder_name.clone()
        });
        if let Some(input) = folder_name
            && !defaults.folder_name.is_empty()
        {
            input.update(cx, |input, cx| input.set_value(defaults.folder_name, window, cx));
        }
        if let Some(request_id) = request_id {
            self.http_import_select_request(request_id, window, cx);
        }
        cx.notify();
    }

    /// 持久化导入弹框的选择；变量、Body 覆盖、请求头和凭据一律不落库。
    fn http_import_persist_defaults(&mut self, cx: &mut Context<Self>) {
        let defaults = {
            let Some(draft) = self.http_import_modal.as_ref() else {
                return;
            };
            // 只记自定义导入，避免普通格式导入覆盖上次的自定义配置。
            if draft.format != HttpImportFormat::Custom {
                return;
            }
            let (script_id, script_path) = match draft.script.as_ref() {
                Some(HttpImportScriptSource::Library { id }) => (Some(id.clone()), None),
                Some(HttpImportScriptSource::File(path)) => {
                    (None, Some(path.display().to_string()))
                }
                None => (None, None),
            };
            fluxdb_core::HttpImportDefaults {
                source: http_import_source_key(draft.data_source).to_string(),
                request_id: draft.request_id.clone(),
                script_id,
                script_path,
                folder_strategy: http_import_folder_strategy_key(draft.folder_strategy)
                    .to_string(),
                folder_name: draft.folder_name.read(cx).value().trim().to_string(),
            }
        };
        let mut settings = self.controller.state().settings.clone();
        if settings.http_import_defaults == defaults {
            return;
        }
        settings.http_import_defaults = defaults;
        let _ = self.controller.dispatch(AppCommand::SaveSettings(settings));
        let _ = self
            .storage
            .save_settings(&self.controller.state().settings);
    }

    fn http_import_close(&mut self, cx: &mut Context<Self>) {
        self.http_import_persist_defaults(cx);
        self._http_import_task = None;
        self.http_import_modal = None;
        self.http_import_preview = None;
        self._http_import_search_subscription = None;
        self._http_import_folder_search_subscription = None;
        self._http_import_body_subscription = None;
        self._http_import_curl_subscription = None;
        self._http_import_folder_subscription = None;
        cx.notify();
    }

    fn http_import_parse_options(draft: &HttpImportDraft) -> fluxdb_app::HttpImportParseOptions {
        fluxdb_app::HttpImportParseOptions {
            server_index: draft.server_index,
            har_only_xhr: draft.har_only_xhr,
            har_skip_static: draft.har_skip_static,
        }
    }

    /// 选中导入文件后重置 OpenAPI server 选择并刷新预览。
    fn http_import_set_file(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if let Some(draft) = self.http_import_modal.as_mut() {
            draft.file = Some(path);
            draft.server_index = 0;
            draft.confirm_run = false;
        }
        self.http_import_refresh_preview(cx);
    }

    /// 按当前来源与选项重新解析预览；自定义脚本涉及执行，不在此处预览。
    fn http_import_refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.http_import_modal.as_ref() else {
            self.http_import_preview = None;
            return;
        };
        let format = draft.format;
        if format == HttpImportFormat::Custom {
            self.http_import_preview = None;
            return;
        }
        let options = Self::http_import_parse_options(draft);
        let fallback = tr("app.http.import_untitled_folder").to_string();
        let bundle = if format == HttpImportFormat::Curl {
            let text = draft.curl_text.read(cx).value().to_string();
            if text.trim().is_empty() {
                None
            } else {
                Some(fluxdb_app::parse_http_import_with_options(
                    &text, &fallback, options,
                ))
            }
        } else if let Some(path) = draft.file.clone() {
            let result = std::fs::read_to_string(&path)
                .map_err(|error| format!("读取文件失败: {error}"))
                .and_then(|text| {
                    fluxdb_app::parse_http_import_with_options(&text, &fallback, options)
                });
            Some(result)
        } else {
            None
        };
        self.http_import_preview = bundle.map(|bundle| HttpImportPreviewState { bundle });
        cx.notify();
    }

    /// 选择本地导入文件；解析仍按内容自动识别，类型只影响界面提示。
    fn http_import_choose_file(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("app.http.import_choose_file")),
        });
        self._file_picker_task = Some(cx.spawn(async move |view, cx| {
            let result = receiver.await;
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next() {
                                this.http_import_set_file(path, cx);
                            }
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => {
                            this.show_message(
                                tr("app.http.import_choose_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                        Err(error) => {
                            this.show_message(
                                tr("app.http.import_choose_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        }));
        cx.notify();
    }

    /// 选择自定义导入的 JS 转换脚本。
    fn http_import_choose_script(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("app.http.import_choose_script")),
        });
        self._file_picker_task = Some(cx.spawn(async move |view, cx| {
            let result = receiver.await;
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.into_iter().next()
                                && let Some(draft) = this.http_import_modal.as_mut()
                            {
                                draft.script = Some(HttpImportScriptSource::File(path));
                            }
                            this.http_import_persist_defaults(cx);
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => {
                            this.show_message(
                                tr("app.http.import_choose_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                        Err(error) => {
                            this.show_message(
                                tr("app.http.import_choose_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        }));
        cx.notify();
    }

    /// 选中已有请求时重建本次参数：自动识别的变量用环境值预填，缺失则留空。
    fn http_import_select_request(
        &mut self,
        request_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(saved) = self
            .http_saved_requests
            .iter()
            .find(|request| request.id == request_id && !request.is_websocket())
            .cloned()
        else {
            return;
        };
        let env_values = self
            .http_import_request_environment(&saved)
            .map(|id| self.http_env_values_for_send(&id))
            .unwrap_or_default();
        let specs = self.http_import_param_specs(&saved);
        let mut rows = Vec::with_capacity(specs.len());
        for spec in specs {
            let value = env_values.get(&spec.name).cloned().unwrap_or_default();
            let value_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(tr("app.http.import_params_value_placeholder"))
                    .default_value(value)
            });
            rows.push(HttpImportVarRow {
                name: Some(spec.name),
                name_input: None,
                value_input,
                source: spec.source,
            });
        }
        let has_json_body = http_import_request_has_json_body(&saved);
        let body_text = if has_json_body {
            saved.body.clone()
        } else {
            String::new()
        };
        let body_override = self
            .http_import_modal
            .as_ref()
            .map(|draft| draft.body_override.clone());
        if let Some(draft) = self.http_import_modal.as_mut() {
            draft.request_id = Some(request_id);
            draft.request_picker_anchor = None;
            draft.confirm_run = false;
            draft.param_rows = rows;
            draft.body_override_initial = body_text.clone();
            draft.body_override_error = None;
            draft.params_tab = if draft.param_rows.is_empty() && has_json_body {
                HttpImportParamsTab::Body
            } else {
                HttpImportParamsTab::Variables
            };
        }
        if let Some(body_override) = body_override {
            body_override.update(cx, |input, cx| input.set_value(body_text, window, cx));
        }
        self.http_import_persist_defaults(cx);
        cx.notify();
    }

    /// 扫描 URL、继承后的请求头和正文里的 `{{name}}`；动态变量不进入本次参数。
    fn http_import_param_specs(
        &self,
        saved: &fluxdb_core::SavedHttpRequest,
    ) -> Vec<HttpImportParamSpec> {
        let chain = self.http_folder_inheritance_chain(saved.folder_id.as_deref());
        let headers = self.http_inherited_headers_for(&chain, &saved.headers);
        let mut seen = BTreeSet::new();
        let mut specs = Vec::new();
        let mut push = |text: &str, source: HttpImportVarSource| {
            for (_, name) in http_template_spans(text) {
                let name = name.trim();
                if name.is_empty()
                    || fluxdb_app::http_is_dynamic_variable(name)
                    || !seen.insert(name.to_string())
                {
                    continue;
                }
                specs.push(HttpImportParamSpec {
                    name: name.to_string(),
                    source,
                });
            }
        };
        push(&saved.url, HttpImportVarSource::Url);
        push(&headers, HttpImportVarSource::Header);
        push(&saved.body, HttpImportVarSource::Body);
        for field in saved.body_fields.iter().filter(|field| field.enabled) {
            push(&field.value, HttpImportVarSource::Body);
        }
        for param in &saved.path_params {
            push(&param.value, HttpImportVarSource::Url);
        }
        specs
    }

    /// 添加一条自定义本次参数；变量名与值都只存在弹框草稿里。
    fn http_import_add_param_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("app.http.import_params_name_placeholder"))
        });
        let value_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("app.http.import_params_value_placeholder"))
        });
        if let Some(draft) = self.http_import_modal.as_mut() {
            draft.param_rows.push(HttpImportVarRow {
                name: None,
                name_input: Some(name_input),
                value_input,
                source: HttpImportVarSource::Custom,
            });
            draft.params_tab = HttpImportParamsTab::Variables;
        }
        cx.notify();
    }

    fn http_import_remove_param_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(draft) = self.http_import_modal.as_mut()
            && index < draft.param_rows.len()
        {
            draft.param_rows.remove(index);
        }
        cx.notify();
    }

    /// 读取本次参数与 Body 覆盖；空值保留，不做必填校验。
    fn http_import_overrides(
        &self,
        draft: &HttpImportDraft,
        cx: &Context<Self>,
    ) -> HttpImportOverrides {
        HttpImportOverrides {
            vars: draft
                .param_rows
                .iter()
                .filter_map(|row| {
                    let name = row.name(cx);
                    (!name.is_empty()).then(|| (name, row.value(cx)))
                })
                .collect(),
            body_override: {
                let text = draft.body_override.read(cx).value().to_string();
                if text == draft.body_override_initial {
                    String::new()
                } else {
                    text
                }
            },
        }
    }

    /// Body 覆盖只接受 JSON 对象；语法错误时切回 Body 面板并把错误留在行内。
    fn http_import_validate_body_override(
        &mut self,
        saved: &fluxdb_core::SavedHttpRequest,
        overrides: &HttpImportOverrides,
        cx: &mut Context<Self>,
    ) -> bool {
        let text = overrides.body_override.trim();
        if text.is_empty() {
            if let Some(draft) = self.http_import_modal.as_mut() {
                draft.body_override_error = None;
            }
            return true;
        }
        let error = if !http_import_request_has_json_body(saved) {
            Some(tr("app.http.import_body_not_json_request").to_string())
        } else {
            match serde_json::from_str::<serde_json::Value>(text) {
                Ok(serde_json::Value::Object(_)) => None,
                Ok(_) => Some(tr("app.http.import_body_not_object").to_string()),
                Err(error) => Some(
                    tr("app.http.import_body_invalid")
                        .replace("%{error}", &error.to_string()),
                ),
            }
        };
        if let Some(error) = error {
            if let Some(draft) = self.http_import_modal.as_mut() {
                draft.params_tab = HttpImportParamsTab::Body;
                draft.body_override_error = Some(error);
            }
            cx.notify();
            false
        } else {
            if let Some(draft) = self.http_import_modal.as_mut() {
                draft.body_override_error = None;
            }
            true
        }
    }

    /// 读取所选文件并导入；成功后关闭弹框，失败保留以便重选。
    fn http_import_run(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.http_import_modal.clone() else {
            return;
        };
        let new_folder = if draft.folder_strategy == HttpImportFolderStrategy::NewFolder {
            let name = draft.folder_name.read(cx).value().trim().to_string();
            if name.is_empty() {
                self.show_message(
                    tr("app.http.import_folder_name_required"),
                    AppMessageKind::Warning,
                    cx,
                );
                return;
            }
            Some(name)
        } else {
            None
        };
        let placement = HttpImportPlacement {
            target_folder: draft.folder.clone(),
            strategy: draft.folder_strategy,
            new_folder,
        };
        self.http_import_persist_defaults(cx);
        if draft.format == HttpImportFormat::Custom {
            let Some(source) = draft.script.clone() else {
                self.show_message(
                    tr("app.http.import_script_missing"),
                    AppMessageKind::Warning,
                    cx,
                );
                return;
            };
            let script = match source {
                HttpImportScriptSource::File(path) => HttpImportScriptPayload::File(path),
                HttpImportScriptSource::Library { id } => {
                    let Some(script) = self.http_scripts.iter().find(|script| {
                        script.id == id && script.kind == fluxdb_core::HttpScriptKind::Import
                    }) else {
                        // 脚本可能在弹框打开后被删除。
                        self.show_message(
                            tr("app.http.import_script_missing"),
                            AppMessageKind::Warning,
                            cx,
                        );
                        return;
                    };
                    HttpImportScriptPayload::Source(script.source.clone())
                }
            };
            match draft.data_source {
                HttpImportDataSource::File => {
                    let Some(path) = draft.file else {
                        return;
                    };
                    self.http_import_run_custom(path, script, placement, cx);
                }
                HttpImportDataSource::Request => {
                    let Some(saved) = draft.request_id.as_ref().and_then(|id| {
                        self.http_saved_requests
                            .iter()
                            .find(|request| &request.id == id && !request.is_websocket())
                            .cloned()
                    }) else {
                        self.show_message(
                            tr("app.http.import_request_missing"),
                            AppMessageKind::Warning,
                            cx,
                        );
                        return;
                    };
                    let overrides = self.http_import_overrides(&draft, cx);
                    if !self.http_import_validate_body_override(&saved, &overrides, cx) {
                        return;
                    }
                    let method = HttpMethod::parse(&saved.method).unwrap_or(HttpMethod::Get);
                    // 非查询请求可能产生副作用，要求再次点击确认。
                    if !matches!(method, HttpMethod::Get | HttpMethod::Head)
                        && !draft.confirm_run
                    {
                        if let Some(draft) = self.http_import_modal.as_mut() {
                            draft.confirm_run = true;
                        }
                        cx.notify();
                        return;
                    }
                    if let Some(draft) = self.http_import_modal.as_mut() {
                        draft.confirm_run = false;
                    }
                    self.http_import_run_saved(saved, script, overrides, placement, cx);
                }
            }
            return;
        }
        if draft.format == HttpImportFormat::Curl {
            let text = draft.curl_text.read(cx).value().to_string();
            if text.trim().is_empty() {
                self.show_message(
                    tr("app.http.import_curl_empty"),
                    AppMessageKind::Warning,
                    cx,
                );
                return;
            }
            let options = Self::http_import_parse_options(&draft);
            if self.http_import_requests(&text, &placement, &options, cx) {
                self.http_import_modal = None;
                self.http_import_preview = None;
                cx.notify();
            }
            return;
        }
        let Some(ref path) = draft.file else {
            return;
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(error = %error, "读取 HTTP 导入文件失败");
                self.show_message(
                    tr("app.http.import_read_failed")
                        .replace("%{error}", &error.to_string()),
                    AppMessageKind::Error,
                    cx,
                );
                return;
            }
        };
        let options = Self::http_import_parse_options(&draft);
        if self.http_import_requests(&text, &placement, &options, cx) {
            self.http_import_modal = None;
            self.http_import_preview = None;
            cx.notify();
        }
    }

    /// 已保存请求的前置脚本：文件夹继承在前，内联脚本与脚本库条目按保存顺序执行。
    fn http_import_saved_pre_sources(
        &self,
        saved: &fluxdb_core::SavedHttpRequest,
        chain: &[String],
    ) -> Vec<String> {
        let mut sources: Vec<String> = chain
            .iter()
            .filter_map(|folder_id| self.http_folder_settings.get(folder_id))
            .map(|settings| settings.pre_request_source.clone())
            .filter(|source| !source.trim().is_empty())
            .collect();
        let mut selections = saved.pre_request_scripts.clone();
        normalize_http_script_selections(&mut selections, &saved.pre_request_source);
        let mut inline_listed = false;
        for selection in selections {
            if !selection.enabled {
                continue;
            }
            if selection.script_id.is_empty() {
                inline_listed = true;
                if !saved.pre_request_source.trim().is_empty() {
                    sources.push(saved.pre_request_source.clone());
                }
            } else if let Some(script) = self.http_scripts.iter().find(|script| {
                script.id == selection.script_id
                    && script.kind == fluxdb_core::HttpScriptKind::Request
            }) {
                sources.push(script.source.clone());
            }
        }
        if !inline_listed && !saved.pre_request_source.trim().is_empty() {
            sources.insert(0, saved.pre_request_source.clone());
        }
        sources
    }

    /// 已保存请求的鉴权：自身配置优先；`inherit` 时从最近文件夹向外找第一个显式配置。
    fn http_import_saved_auth_config(
        &self,
        saved: &fluxdb_core::SavedHttpRequest,
        chain: &[String],
    ) -> HttpAuthConfig {
        let kind = if saved.auth_kind.trim().is_empty() {
            HttpAuthKind::Inherit
        } else {
            HttpAuthKind::from_str(&saved.auth_kind)
        };
        if kind == HttpAuthKind::Inherit {
            for folder_id in chain.iter().rev() {
                let Some(settings) = self.http_folder_settings.get(folder_id) else {
                    continue;
                };
                let folder_kind = http_folder_auth_kind(settings);
                if folder_kind == HttpAuthKind::Inherit {
                    continue;
                }
                let mut config = HttpAuthConfig::new(folder_kind);
                for spec in http_auth_field_specs(folder_kind) {
                    config.fields.insert(
                        spec.key.to_string(),
                        settings
                            .auth_fields
                            .get(spec.key)
                            .cloned()
                            .unwrap_or_else(|| spec.default.to_string()),
                    );
                }
                return config;
            }
            return HttpAuthConfig::new(HttpAuthKind::None);
        }
        let mut config = HttpAuthConfig::new(kind);
        for spec in http_auth_field_specs(kind) {
            config.fields.insert(
                spec.key.to_string(),
                saved
                    .auth_fields
                    .get(spec.key)
                    .cloned()
                    .unwrap_or_else(|| spec.default.to_string()),
            );
        }
        config
    }

    /// 把已保存请求展开成一次可执行快照：环境、文件夹继承、Cookie、全局参数、
    /// 鉴权和传输设置与工作台发送保持一致；不修改已保存记录。
    fn http_import_saved_request_plan(
        &mut self,
        saved: &fluxdb_core::SavedHttpRequest,
        overrides: &HttpImportOverrides,
    ) -> Result<HttpImportRequestPlan, String> {
        let method = HttpMethod::parse(&saved.method).unwrap_or(HttpMethod::Get);
        let env_id = self.http_import_request_environment(saved);
        let env_vars = env_id
            .as_deref()
            .map(|id| self.http_env_values_for_send(id))
            .unwrap_or_default();
        let chain = self.http_folder_inheritance_chain(saved.folder_id.as_deref());
        let mut vars = self.http_inherited_folder_variables_for(&chain);
        vars.extend(env_vars);
        // 本次执行参数最后写入，同名变量覆盖环境/文件夹值；空值也按用户输入生效。
        vars.extend(overrides.vars.iter().cloned());

        let raw_url = saved.url.trim().to_string();
        if raw_url.is_empty() {
            return Err(tr("app.http.import_request_url_missing").to_string());
        }
        let target = if http_url_is_absolute(&raw_url) {
            raw_url.clone()
        } else {
            let host = saved
                .host_override
                .clone()
                .unwrap_or_else(|| self.http_env_base_url(env_id.as_deref()));
            if host.trim().is_empty() {
                return Err(tr("app.http.host_missing").to_string());
            }
            http_join_host_path(&host, &raw_url)
        };

        let body_kind = HttpBodyKind::parse(&saved.body_kind);
        let body_language = HttpRawLanguage::parse(&saved.body_language);
        let fields: Vec<fluxdb_core::HttpBodyField> = saved
            .body_fields
            .iter()
            .filter(|field| field.enabled)
            .cloned()
            .collect();
        let (mut url, mut headers, mut body_text, wire_body) = {
            let mut dynamic_cache = std::collections::BTreeMap::new();
            let mut resolve = |text: &str| {
                let env_resolved = resolve_http_env_template_lossy(text, &vars);
                fluxdb_app::resolve_http_dynamic_variables(&env_resolved, &mut dynamic_cache)
            };
            let path_names = http_path_variable_names(&target);
            let mut path_values = std::collections::BTreeMap::new();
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
                path_values.insert(name.clone(), http_encode_path_segment(&resolve(&value)));
            }
            if !missing.is_empty() {
                return Err(tr("app.http.path_variables_missing")
                    .replace("%{names}", &missing.join(", ")));
            }
            let url = resolve(&http_apply_path_variables(&target, &path_values));
            let headers = resolve(&self.http_inherited_headers_for(&chain, &saved.headers));
            let pairs = fields
                .iter()
                .map(|field| (field.name.clone(), field.value.clone()))
                .collect::<Vec<_>>();
            let (body_text, content_type) =
                http_body_payload(body_kind, body_language, &saved.body, &pairs);
            let mut headers = headers;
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
            let body_text = resolve(&body_text);
            let wire_body = if (body_kind == HttpBodyKind::FormData
                && fields.iter().any(|field| field.is_file))
                || body_kind == HttpBodyKind::Binary
            {
                let mut resolved_fields = fields.clone();
                for field in &mut resolved_fields {
                    if !field.is_file {
                        field.value = resolve(&field.value);
                    }
                }
                let boundary = headers.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if !name.trim().eq_ignore_ascii_case("content-type") {
                        return None;
                    }
                    value
                        .trim()
                        .strip_prefix("multipart/form-data; boundary=")
                        .map(str::to_string)
                });
                let (bytes, _) = http_body_wire_payload(
                    body_kind,
                    body_language,
                    &body_text,
                    &resolved_fields,
                    boundary.as_deref(),
                )?;
                Some(bytes)
            } else {
                None
            };
            (url, headers, body_text, wire_body)
        };

        let transport = saved
            .transport
            .effective(&self.controller.state().settings.http_network);
        if transport.use_cookie_jar {
            let cookie_header = crate::http_cookie_header(&url, &self.http_cookies);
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
        }
        let global_params = resolve_http_global_params(&self.http_global_params, &vars);
        let body_before_global_params = body_text.clone();
        (url, headers, body_text) =
            fluxdb_app::apply_http_global_params(&url, &headers, &body_text, &global_params);
        if !overrides.body_override.trim().is_empty() {
            body_text = fluxdb_app::merge_http_json_body(&body_text, &overrides.body_override)
                .map_err(http_import_body_override_error)?;
            // 预填正文可能仍含 `{{name}}`；合并后统一展开，避免覆盖回未解析值。
            let mut dynamic_cache = std::collections::BTreeMap::new();
            body_text = fluxdb_app::resolve_http_dynamic_variables(
                &resolve_http_env_template_lossy(&body_text, &vars),
                &mut dynamic_cache,
            );
        }
        let body = wire_body
            .filter(|_| body_text == body_before_global_params)
            .unwrap_or_else(|| body_text.clone().into_bytes());
        let auth = Some(self.http_import_saved_auth_config(saved, &chain));
        let pre_sources = self.http_import_saved_pre_sources(saved, &chain);
        Ok(HttpImportRequestPlan {
            method,
            url,
            headers,
            body_text,
            body,
            vars,
            auth,
            transport,
            pre_sources,
        })
    }

    /// 执行「已有请求」数据源：先跑它保存的前置脚本，再后台发请求并把响应正文交给转换脚本。
    fn http_import_run_saved(
        &mut self,
        saved: fluxdb_core::SavedHttpRequest,
        script: HttpImportScriptPayload,
        overrides: HttpImportOverrides,
        placement: HttpImportPlacement,
        cx: &mut Context<Self>,
    ) {
        let plan = match self.http_import_saved_request_plan(&saved, &overrides) {
            Ok(plan) => plan,
            Err(message) => {
                self.show_message(message, AppMessageKind::Warning, cx);
                return;
            }
        };
        let file_name = format!("{}.json", saved.name);
        if plan.pre_sources.is_empty() {
            self.http_import_execute_saved(plan, script, file_name, placement, cx);
            return;
        }
        let sources = plan.pre_sources.clone();
        let before_headers = parse_http_header_lines(&plan.headers);
        let input = fluxdb_http_script::ScriptInput {
            method: plan.method.as_str().to_string(),
            url: plan.url.clone(),
            body: plan.body_text.clone(),
            headers: before_headers.clone(),
            variables: plan.vars.clone(),
            response: None,
        };
        let libraries = self.http_script_libraries();
        let script_http = http_script_http_executor(plan.transport.clone());
        let next = plan.clone();
        let task = self.spawn_background_task(
            move || {
                fluxdb_http_script::run_scripts_with_libraries_and_http(
                    &sources,
                    &input,
                    &libraries,
                    Some(script_http),
                )
            },
            move |this, result, cx| {
                this._http_import_task = None;
                match result {
                    Ok(output) => {
                        let mut plan = next;
                        plan.headers =
                            apply_http_js_headers(&plan.headers, &before_headers, &output.headers);
                        plan.method = HttpMethod::parse(&output.method).unwrap_or(plan.method);
                        if !output.url.trim().is_empty() {
                            plan.url = output.url;
                        }
                        plan.body = if output.body == plan.body_text {
                            plan.body.clone()
                        } else {
                            output.body.clone().into_bytes()
                        };
                        plan.body_text = output.body;
                        this.http_import_execute_saved(
                            plan,
                            script,
                            file_name,
                            placement,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.show_message(
                            tr("app.http.scripts_error")
                                .replace("%{message}", error.message()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            },
            cx,
        );
        self._http_import_task = Some(task);
        cx.notify();
    }

    /// 后台执行请求并转换；非 2xx、截断或空正文都给出明确错误。
    fn http_import_execute_saved(
        &mut self,
        plan: HttpImportRequestPlan,
        script: HttpImportScriptPayload,
        file_name: String,
        placement: HttpImportPlacement,
        cx: &mut Context<Self>,
    ) {
        let fallback = tr("app.http.import_untitled_folder").to_string();
        let work_fallback = fallback.clone();
        let task = self.spawn_background_task(
            move || -> Result<fluxdb_app::HttpImportBundle, HttpImportRequestFailure> {
                let script = match script {
                    HttpImportScriptPayload::File(path) => std::fs::read_to_string(&path)
                        .map_err(|error| {
                            HttpImportRequestFailure::Script(format!(
                                "读取转换脚本失败: {error}"
                            ))
                        })?,
                    HttpImportScriptPayload::Source(source) => source,
                };
                let response = fluxdb_app::execute_http_request(
                    plan.method,
                    &plan.url,
                    &plan.headers,
                    &plan.body,
                    HTTP_USER_AGENT,
                    &[],
                    plan.auth.as_ref(),
                    plan.transport,
                )
                .map_err(|error| HttpImportRequestFailure::Request(error.message))?;
                if response.truncated {
                    return Err(HttpImportRequestFailure::Truncated);
                }
                if !(200..300).contains(&response.status) {
                    return Err(HttpImportRequestFailure::Status(response.status));
                }
                if response.body.trim().is_empty() {
                    return Err(HttpImportRequestFailure::Empty);
                }
                fluxdb_app::parse_custom_http_import(
                    &script,
                    &response.body,
                    &file_name,
                    &work_fallback,
                )
                .map_err(HttpImportRequestFailure::Script)
            },
            move |this, result, cx| {
                this._http_import_task = None;
                match result {
                    Ok(bundle) => {
                        if this.http_import_bundle(bundle, &placement, cx) {
                            this.http_import_modal = None;
                            this.http_import_preview = None;
                        }
                    }
                    Err(HttpImportRequestFailure::Script(error)) => {
                        tracing::warn!(%error, "已有请求转换导入失败");
                        this.show_message(
                            tr("app.http.import_script_error").replace("%{error}", &error),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                    Err(failure) => {
                        let message = match failure {
                            HttpImportRequestFailure::Status(status) => tr(
                                "app.http.import_request_status",
                            )
                            .replace("%{status}", &status.to_string()),
                            HttpImportRequestFailure::Truncated => {
                                tr("app.http.import_request_truncated").to_string()
                            }
                            HttpImportRequestFailure::Empty => {
                                tr("app.http.import_request_empty_body").to_string()
                            }
                            HttpImportRequestFailure::Request(error) => {
                                tr("app.http.import_request_failed")
                                    .replace("%{error}", &error)
                            }
                            HttpImportRequestFailure::Script(_) => unreachable!(),
                        };
                        tracing::warn!(%message, "已有请求导入失败");
                        this.show_message(message, AppMessageKind::Error, cx);
                    }
                }
                cx.notify();
            },
            cx,
        );
        self._http_import_task = Some(task);
        cx.notify();
    }

    /// 自定义导入在后台读取文件并执行 JS，避免最长 5 秒的转换阻塞 UI。
    fn http_import_run_custom(
        &mut self,
        path: std::path::PathBuf,
        script: HttpImportScriptPayload,
        placement: HttpImportPlacement,
        cx: &mut Context<Self>,
    ) {
        let fallback = tr("app.http.import_untitled_folder").to_string();
        let work_fallback = fallback.clone();
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let task = self.spawn_background_task(
            move || -> Result<fluxdb_app::HttpImportBundle, String> {
                let text = std::fs::read_to_string(&path)
                    .map_err(|error| format!("读取数据文件失败: {error}"))?;
                let script = match script {
                    HttpImportScriptPayload::File(path) => std::fs::read_to_string(&path)
                        .map_err(|error| format!("读取脚本文件失败: {error}"))?,
                    HttpImportScriptPayload::Source(source) => source,
                };
                fluxdb_app::parse_custom_http_import(&script, &text, &file_name, &work_fallback)
            },
            move |this, result, cx| {
                this._http_import_task = None;
                match result {
                    Ok(bundle) => {
                        if this.http_import_bundle(bundle, &placement, cx) {
                            this.http_import_modal = None;
                            this.http_import_preview = None;
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "自定义脚本导入失败");
                        this.show_message(
                            tr("app.http.import_script_error").replace("%{error}", &error),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                }
                cx.notify();
            },
            cx,
        );
        self._http_import_task = Some(task);
        cx.notify();
    }

    /// 自动识别文件内容，按目录策略写入目标文件夹，绝不覆盖已有数据。
    /// 返回是否导入成功。
    fn http_import_requests(
        &mut self,
        text: &str,
        placement: &HttpImportPlacement,
        options: &fluxdb_app::HttpImportParseOptions,
        cx: &mut Context<Self>,
    ) -> bool {
        if text.trim().is_empty() {
            self.show_message(tr("app.http.import_empty"), AppMessageKind::Warning, cx);
            return false;
        }
        let fallback = tr("app.http.import_untitled_folder").to_string();
        let bundle = match fluxdb_app::parse_http_import_with_options(text, &fallback, *options) {
            Ok(bundle) => bundle,
            Err(error) => {
                tracing::warn!(%error, "解析 HTTP 导入内容失败");
                self.show_message(tr("app.http.import_invalid"), AppMessageKind::Error, cx);
                return false;
            }
        };
        self.http_import_bundle(bundle, placement, cx)
    }

    /// 把解析后的 bundle 写入存储；自定义脚本与自动识别共用这一段落库逻辑。
    fn http_import_bundle(
        &mut self,
        mut bundle: fluxdb_app::HttpImportBundle,
        placement: &HttpImportPlacement,
        cx: &mut Context<Self>,
    ) -> bool {
        apply_http_import_folder_strategy(&mut bundle, placement);
        let format = bundle.format.map(|format| format.label()).unwrap_or("HTTP");
        let target_folder = placement.target_folder.as_deref();
        let mut folder_paths: Vec<Vec<String>> = bundle
            .folders
            .iter()
            .map(|folder| folder.path.clone())
            .chain(
                bundle
                    .requests
                    .iter()
                    .map(|request| request.folder_path.clone()),
            )
            .filter(|path| !path.is_empty())
            .collect();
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
        // 没有目录结构的导入（如单条 cURL）直接放到目标文件夹/集合根，不臆造文件夹。
        let mut created_folders: Vec<fluxdb_core::HttpFolder> = Vec::new();
        let mut created_requests: Vec<fluxdb_core::SavedHttpRequest> = Vec::new();
        let mut path_ids: BTreeMap<String, String> = BTreeMap::new();
        let mut roots: BTreeMap<String, String> = BTreeMap::new();
        for top in &top_names {
            // 同父级已有同名文件夹时合并进去，不新建、不改名。
            let root_id = self
                .http_child_folder_id(target_folder, top, &created_folders)
                .unwrap_or_else(|| {
                    let root = fluxdb_core::HttpFolder {
                        id: http_new_id("http-folder"),
                        parent_id: target_folder.map(str::to_string),
                        name: top.clone(),
                        sort_order: self.http_next_sibling_order(target_folder)
                            + created_folders
                                .iter()
                                .filter(|folder| folder.parent_id.as_deref() == target_folder)
                                .count() as i64,
                    };
                    let id = root.id.clone();
                    created_folders.push(root);
                    id
                });
            roots.insert(top.clone(), root_id);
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
                let existing = self.http_child_folder_id(
                    Some(parent.as_str()),
                    &path[end - 1],
                    &created_folders,
                );
                let folder_id = match existing {
                    Some(id) => id,
                    None => {
                        let folder = fluxdb_core::HttpFolder {
                            id: http_new_id("http-folder"),
                            parent_id: Some(parent.clone()),
                            name: path[end - 1].clone(),
                            sort_order: created_folders
                                .iter()
                                .filter(|folder| {
                                    folder.parent_id.as_deref() == Some(parent.as_str())
                                })
                                .count() as i64,
                        };
                        let id = folder.id.clone();
                        created_folders.push(folder);
                        id
                    }
                };
                path_ids.insert(key, folder_id.clone());
                parent = folder_id;
            }
        }
        // 无目录的请求只落到导入目标；目标为空时落集合根，不能借用第一个 tag 目录。
        let empty_folder_id = target_folder.map(str::to_string);
        let mut request_orders: BTreeMap<String, i64> = BTreeMap::new();
        let mut requests = bundle.requests;
        requests.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.cmp(&b.name))
        });
        for request in requests {
            let folder_id = if request.folder_path.is_empty() {
                empty_folder_id.clone()
            } else {
                let key = request.folder_path.join("/");
                path_ids
                    .get(&key)
                    .cloned()
                    .or_else(|| {
                        request
                            .folder_path
                            .first()
                            .and_then(|top| roots.get(top).cloned())
                    })
                    .or_else(|| empty_folder_id.clone())
            };
            let local_path = match folder_id.as_deref() {
                Some(folder_id) => http_folder_path(&created_folders, Some(folder_id)),
                None => String::new(),
            };
            let collection = match target_folder {
                Some(target) => {
                    let base = http_folder_path(&self.http_folders, Some(target));
                    match (base.is_empty(), local_path.is_empty()) {
                        (true, _) => local_path,
                        (false, true) => base,
                        (false, false) => format!("{base}/{local_path}"),
                    }
                }
                None => local_path,
            };
            let order = request_orders
                .entry(folder_id.clone().unwrap_or_default())
                .or_insert(0);
            let sort_order = *order;
            *order += 1;
            created_requests.push(fluxdb_core::SavedHttpRequest {
                id: http_new_id("http-saved"),
                name: if request.name.trim().is_empty() {
                    tr("app.http.untitled_request").to_string()
                } else {
                    request.name
                },
                kind: String::new(),
                method: request.method,
                url: request.url,
                host_override: None,
                headers: request
                    .headers
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                body: request.body,
                body_kind: request.body_kind,
                body_language: request.body_language,
                body_fields: request.body_fields,
                path_params: request.path_params,
                collection,
                folder_id,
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
                return false;
            }
        }
        for request in &created_requests {
            if let Err(error) = self.storage.save_http_saved_request(request) {
                tracing::warn!(error = %error, "导入 API 请求失败");
                rollback();
                self.show_message(tr("app.http.import_failed"), AppMessageKind::Error, cx);
                return false;
            }
        }
        let imported_count = created_requests.len();
        self.http_folders.extend(created_folders);
        self.http_saved_requests.extend(created_requests);
        self.http_collections_open = true;
        self.show_message(
            tr("app.http.imported")
                .replace("%{format}", format)
                .replace("%{count}", &imported_count.to_string()),
            AppMessageKind::Info,
            cx,
        );
        cx.notify();
        true
    }

    /// 同一父级下按名称查找已有文件夹；导入时复用，实现同名文件夹合并。
    fn http_child_folder_id(
        &self,
        parent: Option<&str>,
        name: &str,
        created: &[fluxdb_core::HttpFolder],
    ) -> Option<String> {
        self.http_folders
            .iter()
            .chain(created.iter())
            .find(|folder| folder.parent_id.as_deref() == parent && folder.name == name)
            .map(|folder| folder.id.clone())
    }

    /// 把响应正文按原始字节另存为本地文件；截断时只写入已保留部分。
    fn save_http_response(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        let Some((bytes, request_url, content_type)) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => request.response.as_ref().map(|response| {
                    (
                        response.body_raw.clone(),
                        request.url.clone(),
                        response
                            .headers
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                            .map(|(_, value)| value.to_ascii_lowercase())
                            .unwrap_or_default(),
                    )
                }),
                _ => None,
            })
        else {
            return;
        };
        let extension = if content_type.contains("json") {
            "json"
        } else if content_type.contains("html") {
            "html"
        } else if content_type.starts_with("text/") {
            "txt"
        } else {
            "bin"
        };
        // 文件名取 URL 最后一段；去掉路径分隔符等不适合做文件名的字符。
        let stem = request_url
            .split(['?', '#'])
            .next()
            .and_then(|url| url.trim_end_matches('/').rsplit('/').next())
            .map(|segment| {
                segment
                    .chars()
                    .map(|ch| {
                        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                            ch
                        } else {
                            '_'
                        }
                    })
                    .collect::<String>()
            })
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| "response".to_string());
        let suggested = format!("{stem}.{extension}");
        let receiver = cx.prompt_for_new_path(&default_data_export_directory(), Some(&suggested));
        self._file_picker_task = Some(cx.spawn(async move |view, cx| {
            let result = receiver.await;
            let _ = cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| match result {
                    Ok(Ok(Some(path))) => match std::fs::write(&path, &bytes) {
                        Ok(()) => this.show_message(
                            tr("app.http.response_saved")
                                .replace("%{path}", &path.display().to_string()),
                            AppMessageKind::Success,
                            cx,
                        ),
                        Err(error) => {
                            tracing::warn!(error = %error, "保存 HTTP 响应失败");
                            this.show_message(
                                tr("app.http.response_save_failed")
                                    .replace("%{error}", &error.to_string()),
                                AppMessageKind::Error,
                                cx,
                            );
                        }
                    },
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => {
                        this.show_message(
                            tr("app.http.response_save_failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.show_message(
                            tr("app.http.response_save_failed")
                                .replace("%{error}", &error.to_string()),
                            AppMessageKind::Error,
                            cx,
                        );
                    }
                });
            });
        }));
        cx.notify();
    }

    fn http_tab_response(&self, tab_id: TabId) -> Option<HttpResponseState> {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => request.response.clone(),
                _ => None,
            })
    }

    /// 打开保存用例弹框。用例必须挂在已保存请求下，未保存时提示先保存接口。
    fn http_case_dialog_open(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.http_tab_saved_id.contains_key(&tab_id) {
            self.show_message(tr("app.http.case_need_saved"), AppMessageKind::Warning, cx);
            return;
        }
        let has_response = self.http_tab_response(tab_id).is_some();
        let name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.case_name_placeholder"))
        });
        self.http_case_dialog = Some(HttpCaseDialog {
            tab_id,
            name_input,
            kind: HttpCaseKind::Debug,
            save_response: has_response,
            has_response,
        });
        cx.notify();
    }

    fn http_case_dialog_cancel(&mut self, cx: &mut Context<Self>) {
        self.http_case_dialog = None;
        cx.notify();
    }

    fn http_case_save(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.http_case_dialog.clone() else {
            return;
        };
        let name = dialog.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.show_message(
                tr("app.http.case_name_required"),
                AppMessageKind::Warning,
                cx,
            );
            return;
        }
        let Some(request_id) = self.http_tab_saved_id.get(&dialog.tab_id).cloned() else {
            self.show_message(tr("app.http.case_need_saved"), AppMessageKind::Warning, cx);
            self.http_case_dialog = None;
            cx.notify();
            return;
        };
        // 未勾选「同时保存响应」时只记录用例元信息，不保留响应正文。
        let response = dialog
            .save_response
            .then(|| self.http_tab_response(dialog.tab_id))
            .flatten();
        let example = fluxdb_core::SavedHttpExample {
            id: http_history_id(),
            request_id,
            name,
            created_at_ms: http_now_ms(),
            case_kind: dialog.kind.as_str().to_string(),
            save_response: response.is_some(),
            status: response.as_ref().map(|response| response.status).unwrap_or(0),
            reason: response
                .as_ref()
                .map(|response| response.reason.clone())
                .unwrap_or_default(),
            headers: response
                .as_ref()
                .map(|response| response.headers.clone())
                .unwrap_or_default(),
            body: response
                .as_ref()
                .map(|response| response.body.clone())
                .unwrap_or_default(),
            body_bytes: response
                .as_ref()
                .map(|response| response.body_bytes)
                .unwrap_or(0),
            truncated: response
                .as_ref()
                .is_some_and(|response| response.truncated),
            elapsed_ms: response
                .as_ref()
                .map(|response| response.elapsed_ms)
                .unwrap_or(0),
        };
        if let Err(error) = self.storage.save_http_example(&example) {
            tracing::warn!(error = %error, "保存 HTTP 用例失败");
            self.show_message(tr("app.http.case_save_failed"), AppMessageKind::Error, cx);
            return;
        }
        self.http_examples.insert(0, example);
        self.http_case_dialog = None;
        self.http_example_delete_armed = None;
        self.show_message(tr("app.http.case_saved"), AppMessageKind::Success, cx);
        cx.notify();
    }

    /// 点击侧边栏用例：打开所属请求，有响应快照时恢复响应视图。
    fn open_http_case(
        &mut self,
        case_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(example) = self
            .http_examples
            .iter()
            .find(|example| example.id == case_id)
            .cloned()
        else {
            return;
        };
        self.open_http_saved_request(&example.request_id, window, cx);
        if !example.save_response {
            return;
        }
        let Some(tab_id) = self
            .http_tab_saved_id
            .iter()
            .find(|(_, id)| id.as_str() == example.request_id)
            .map(|(tab_id, _)| *tab_id)
        else {
            return;
        };
        self.restore_http_example(tab_id, example.id, cx);
    }

    /// 把用例保存的响应恢复到当前标签页；只替换响应视图，不改请求内容与历史。
    fn restore_http_example(
        &mut self,
        tab_id: TabId,
        example_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(example) = self
            .http_examples
            .iter()
            .find(|example| example.id == example_id)
            .cloned()
        else {
            return;
        };
        let body_raw = example.body.as_bytes().to_vec();
        let response = HttpResponseState {
            status: example.status,
            reason: example.reason,
            headers: example.headers,
            body: example.body,
            body_raw,
            body_bytes: example.body_bytes,
            truncated: example.truncated,
            elapsed_ms: example.elapsed_ms,
            ..Default::default()
        };
        let event = self.dispatch(
            AppCommand::FinishHttpRequest {
                tab_id,
                outcome: Ok(response),
            },
            cx,
        );
        self.apply_app_event(&event, cx);
        self.http_response_section
            .insert(tab_id, HttpResponseSection::Body);
        self.http_example_delete_armed = None;
        cx.notify();
    }

    /// 删除用例需要点两次：第一次只进入确认态，避免误删唯一快照。
    fn delete_http_example(&mut self, example_id: String, cx: &mut Context<Self>) {
        if self.http_example_delete_armed.as_deref() != Some(example_id.as_str()) {
            self.http_example_delete_armed = Some(example_id);
            cx.notify();
            return;
        }
        if let Err(error) = self.storage.delete_http_example(&example_id) {
            tracing::warn!(error = %error, "删除 HTTP 用例失败");
            self.show_message(tr("app.http.case_delete_failed"), AppMessageKind::Error, cx);
            return;
        }
        self.http_examples
            .retain(|example| example.id != example_id);
        self.http_example_delete_armed = None;
        cx.notify();
    }

    /// 第一次点击只进入确认态，第二次才真正清空 Cookie jar。
    fn arm_or_clear_http_cookies(&mut self, cx: &mut Context<Self>) {
        if self.http_cookies.is_empty() {
            self.http_cookies_clear_armed = false;
            cx.notify();
            return;
        }
        if !self.http_cookies_clear_armed {
            self.http_cookies_clear_armed = true;
            cx.notify();
            return;
        }
        self.http_cookies_clear_armed = false;
        self.clear_http_cookies(cx);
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
        // 环境是全局选择：回放历史不改当前环境。
        let request = HttpRequestState {
            method,
            url: record.url.clone(),
            headers: record.headers.clone(),
            body: record.body.clone(),
            ..HttpRequestState::new()
        };
        let (url_input, headers_input, body_input) =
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
                body_raw: record.response_body.as_bytes().to_vec(),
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
        self.http_clear_dirty(tab_id, cx);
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
                            name: Some(name.clone()),
                        },
                        cx,
                    );
                    self.apply_app_event(&event, cx);
                } else if let Some(tab_id) = self
                    .websocket_tab_saved_id
                    .iter()
                    .find(|(_, id)| id.as_str() == target.id)
                    .map(|(tab_id, _)| *tab_id)
                {
                    let event = self.dispatch(
                        AppCommand::SetWebSocketName {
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
        if let Some(cancel) = self.http_stream_cancel.remove(&tab_id) {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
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
                TabKind::HttpRequest(request) => Some(request.transport.clone()),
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

    /// 代理 / 客户端证书路径输入框；失焦或回车写入传输设置。
    fn http_transport_text_input(
        &mut self,
        tab_id: TabId,
        field: HttpTransportText,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let transport = self.http_request_transport(tab_id);
        let (value, placeholder) = match field {
            HttpTransportText::ProxyUrl => (
                transport.proxy_url,
                tr("app.http.settings_proxy_placeholder"),
            ),
            HttpTransportText::ClientCert => (
                transport.client_cert_path,
                tr("app.http.settings_client_cert_placeholder"),
            ),
            HttpTransportText::ClientKey => (
                transport.client_key_path,
                tr("app.http.settings_client_key_placeholder"),
            ),
        };
        let input = self
            .http_transport_text_inputs
            .entry((tab_id, field))
            .or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .submit_on_enter(true)
                        .placeholder(placeholder)
                        .default_value(value)
                })
            })
            .clone();
        if !self
            .http_transport_text_subscriptions
            .contains_key(&(tab_id, field))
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
                    let value = input.read(cx).value().trim().to_string();
                    this.http_set_transport(
                        tab_id,
                        move |transport| match field {
                            HttpTransportText::ProxyUrl => transport.proxy_url = value,
                            HttpTransportText::ClientCert => transport.client_cert_path = value,
                            HttpTransportText::ClientKey => transport.client_key_path = value,
                        },
                        cx,
                    );
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        input.update(cx, |input, cx| input.focus(window, cx));
                    }
                },
            );
            self.http_transport_text_subscriptions
                .insert((tab_id, field), subscription);
        }
        input
    }

    /// 追加一次脚本执行的日志；控制台按标签保留最近 500 条，避免脚本循环刷屏。
    fn push_http_script_logs(
        &mut self,
        tab_id: TabId,
        post: bool,
        logs: Vec<fluxdb_http_script::ScriptLog>,
    ) {
        if logs.is_empty() {
            return;
        }
        const LIMIT: usize = 500;
        let entries = self.http_script_logs.entry(tab_id).or_default();
        entries.extend(logs.into_iter().map(|log| HttpScriptLogEntry {
            post,
            level: log.level,
            message: log.message,
        }));
        if entries.len() > LIMIT {
            let excess = entries.len() - LIMIT;
            entries.drain(..excess);
        }
    }

    fn send_http_request(
        &mut self,
        tab_id: TabId,
        url: &Entity<InputState>,
        headers: &Entity<TextareaState>,
        body: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        self.http_cancelled_requests.remove(&tab_id);
        // 参数表格没有显式「应用」按钮：发送时始终以表格为准重建查询串。
        self.http_apply_params(tab_id, url, window, cx);
        let Some((draft_url, host_override, target_url)) =
            self.http_resolve_request_target(tab_id, url, window, cx)
        else {
            return Err("http_page_send_failed");
        };
        // 每次发送重建控制台，前置与后置脚本共享这一次执行顺序。
        self.http_script_logs.remove(&tab_id);
        let (_url, mut headers, body_text) = self.http_draft(tab_id, url, headers, body, cx);
        let url = target_url;
        let (method, transport) = self
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::HttpRequest(request) => Some((request.method, request.transport.clone())),
                _ => None,
            })
            .unwrap_or((
                HttpMethod::Get,
                fluxdb_core::HttpTransportSettings::default(),
            ));
        // 请求可继承全局网络配置；这里解析一次，预请求脚本与正式发送共用。
        let transport =
            transport.effective(&self.controller.state().settings.http_network);
        // 请求体类型决定真正上线的正文与 Content-Type；GET/HEAD 等不发送正文。
        let body_kind = *self.http_body_kinds.entry(tab_id).or_default();
        let body_language = *self.http_body_languages.entry(tab_id).or_default();
        let body_fields = self
            .http_body_all_fields(tab_id, cx)
            .into_iter()
            .filter(|field| field.enabled)
            .collect::<Vec<_>>();
        let body_pairs = body_fields
            .iter()
            .map(|field| (field.name.clone(), field.value.clone()))
            .collect::<Vec<_>>();
        let (body, content_type) =
            http_body_payload(body_kind, body_language, &body_text, &body_pairs);
        // 文件上传需要和预览共用同一个 boundary，后续按同一 boundary 拼字节。
        let multipart_boundary = content_type.as_deref().and_then(|content_type| {
            content_type
                .strip_prefix("multipart/form-data; boundary=")
                .map(str::to_string)
        });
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
        // 父级共享请求头只参与本次发送，不回写编辑区。
        let headers = self.http_inherited_headers(tab_id, &headers);
        // 预请求脚本：模板替换后运行，脚本看到真实值（加密正文时不能把 `{{var}}` 一起加密）。
        // 后台线程执行：超时上限 2s 时不再卡住 UI。
        let mut pre_sources = self.http_folder_script_sources(tab_id, false);
        // 请求自身的脚本按列表顺序执行：自定义脚本与脚本库条目共用一条顺序。
        pre_sources.extend(self.http_script_sources(tab_id, false, cx));
        let (url, headers, body, vars) = match self.resolve_http_env_for_send(
            tab_id,
            &url,
            &headers,
            &body,
            &std::collections::BTreeMap::new(),
        ) {
            Ok(resolved) => resolved,
            Err(missing) => {
                self.show_message(
                    tr("app.http.path_variables_missing")
                        .replace("%{names}", &missing.join(", ")),
                    AppMessageKind::Warning,
                    cx,
                );
                return Err("http_page_send_failed");
            }
        };
        // 表单文件段按原始字节上传；文本字段和发送串使用同一套变量替换结果。
        let wire_body = if (body_kind == HttpBodyKind::FormData
            && body_fields.iter().any(|field| field.is_file))
            || body_kind == HttpBodyKind::Binary
        {
            let mut fields = body_fields.clone();
            for field in &mut fields {
                if !field.is_file {
                    field.value = resolve_http_env_template_lossy(&field.value, &vars);
                }
            }
            match http_body_wire_payload(
                body_kind,
                body_language,
                &body,
                &fields,
                multipart_boundary.as_deref(),
            ) {
                Ok((bytes, _)) => Some(bytes),
                Err(message) => {
                    self.show_message(message, AppMessageKind::Error, cx);
                    return Err("http_page_send_failed");
                }
            }
        } else {
            None
        };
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
                wire_body,
                transport,
                cx,
            );
            return Ok(());
        }
        let libraries = self.http_script_libraries();
        let script_http = http_script_http_executor(transport.clone());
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
                Ok(mut output) => {
                    this.push_http_script_logs(tab_id, false, std::mem::take(&mut output.logs));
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
                    // 脚本改写了正文时无法再把文件段拼回原文，按脚本结果发送。
                    let script_body = output.body;
                    let wire_body = if script_body == body {
                        wire_body
                    } else {
                        None
                    };
                    this.http_send_prepared(
                        tab_id,
                        method,
                        url,
                        headers,
                        script_body,
                        vars,
                        script_vars,
                        wire_body,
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
        Ok(())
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
        wire_body: Option<Vec<u8>>,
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
        let body_before_global_params = body.clone();
        let (url, headers, body) =
            fluxdb_app::apply_http_global_params(&url, &headers, &body, &global_params);
        // 全局参数改写正文后，预先拼好的 multipart 字节不再对应，回退到文本正文。
        let wire_body = wire_body.filter(|_| body == body_before_global_params);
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
        self.http_last_sent_requests.insert(
            tab_id,
            HttpSentRequest {
                method: method.as_str().to_string(),
                url: url.clone(),
                headers: headers.clone(),
                body: body.clone(),
            },
        );
        self.http_pending_history.insert(tab_id, history_record);
        let body = wire_body.unwrap_or_else(|| body.into_bytes());
        let _ = self.dispatch(AppCommand::BeginHttpRequest { tab_id }, cx);
        let auth = Some(self.http_auth_config(tab_id, cx));
        self.spawn_http_stream_request(tab_id, method, url, headers, body, auth, transport, cx);
        cx.notify();
    }

    /// 后台流式执行请求：普通响应只在完成时落一次状态；SSE 按约 60ms 批量把增量正文
    /// 写回标签页，让事件流可见且不阻塞 UI。取消标记在每个正文分片之间检查。
    #[allow(clippy::too_many_arguments)]
    fn spawn_http_stream_request(
        &mut self,
        tab_id: TabId,
        method: HttpMethod,
        url: String,
        headers: String,
        body: Vec<u8>,
        auth: Option<fluxdb_app::HttpAuthConfig>,
        transport: fluxdb_core::HttpTransportSettings,
        cx: &mut Context<Self>,
    ) {
        let user_agent = HTTP_USER_AGENT.to_string();
        let disabled_auto_headers: Vec<String> = self
            .http_auto_header_disabled
            .get(&tab_id)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.http_stream_cancel.insert(tab_id, cancel.clone());

        let task = cx.spawn(async move |view, cx| {
            let (tx, rx) = std::sync::mpsc::channel::<HttpStreamMessage>();
            let thread_tx = tx.clone();
            let thread_cancel = cancel.clone();
            cx.background_executor()
                .spawn(async move {
                    // 只有 SSE 响应才发送正文增量，普通大响应不占用通道。
                    let mut sse = false;
                    let result = fluxdb_app::execute_http_request_streaming(
                        method,
                        &url,
                        &headers,
                        &body,
                        &user_agent,
                        &disabled_auto_headers,
                        auth.as_ref(),
                        transport,
                        &thread_cancel,
                        &mut |event| {
                            match &event {
                                fluxdb_app::HttpStreamEvent::Started {
                                    headers,
                                    ..
                                } => sse = http_headers_are_event_stream(headers),
                                fluxdb_app::HttpStreamEvent::Chunk(_) if !sse => return,
                                _ => {}
                            }
                            let _ = thread_tx.send(HttpStreamMessage::Event(event));
                        },
                    );
                    let _ = thread_tx.send(HttpStreamMessage::Done(result));
                })
                .detach();

            let mut head: Option<(u16, String, Vec<(String, String)>, String)> = None;
            let mut raw: Vec<u8> = Vec::new();
            let mut final_response: Option<HttpResponseState> = None;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(60))
                    .await;
                let mut dirty = false;
                let mut done: Option<Result<(), fluxdb_core::UserFacingError>> = None;
                while let Ok(message) = rx.try_recv() {
                    match message {
                        HttpStreamMessage::Event(fluxdb_app::HttpStreamEvent::Started {
                            status,
                            reason,
                            headers,
                            http_version,
                        }) => {
                            if http_headers_are_event_stream(&headers) {
                                head = Some((status, reason, headers, http_version));
                                dirty = true;
                            }
                        }
                        HttpStreamMessage::Event(fluxdb_app::HttpStreamEvent::Chunk(chunk)) => {
                            let remaining =
                                fluxdb_app::HTTP_RESPONSE_BODY_LIMIT.saturating_sub(raw.len());
                            if remaining > 0 {
                                raw.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                                dirty = true;
                            }
                        }
                        HttpStreamMessage::Event(fluxdb_app::HttpStreamEvent::Finished(
                            response,
                        )) => final_response = Some(response),
                        HttpStreamMessage::Done(result) => done = Some(result),
                    }
                }
                if dirty
                    && let Some((status, reason, headers, http_version)) = &head
                {
                    let partial = HttpResponseState {
                        status: *status,
                        reason: reason.clone(),
                        headers: headers.clone(),
                        body: String::from_utf8_lossy(&raw).into_owned(),
                        body_raw: raw.clone(),
                        body_bytes: raw.len(),
                        truncated: raw.len() >= fluxdb_app::HTTP_RESPONSE_BODY_LIMIT,
                        http_version: http_version.clone(),
                        ..Default::default()
                    };
                    let _ = cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            if this.http_cancelled_requests.contains(&tab_id) {
                                return;
                            }
                            let event = this.dispatch(
                                AppCommand::UpdateHttpResponseStream {
                                    tab_id,
                                    response: partial,
                                },
                                cx,
                            );
                            this.apply_app_event(&event, cx);
                            cx.notify();
                        });
                    });
                }
                let Some(result) = done else {
                    continue;
                };
                let outcome: Result<HttpResponseState, fluxdb_core::UserFacingError> = match result {
                    Ok(()) => final_response.ok_or_else(|| {
                        fluxdb_core::Error::new(
                            fluxdb_core::ErrorKind::Internal,
                            "流式请求结束但缺少响应快照",
                        )
                        .into()
                    }),
                    Err(error) => Err(error),
                };
                let _ = cx.update(|cx| {
                    let Some(view) = view.upgrade() else {
                        return;
                    };
                    view.update(cx, |this, cx| {
                        this.http_stream_cancel.remove(&tab_id);
                        if this.http_cancelled_requests.remove(&tab_id) {
                            return;
                        }
                        let event = AppEvent::HttpRequestFinished {
                            tab_id,
                            result: outcome,
                        };
                        this.apply_app_event(&event, cx);
                    });
                });
                break;
            }
        });
        // 保存任务句柄：替换旧任务会取消上一次发送，同时避免任务被立即 drop。
        self.http_send_tasks.insert(tab_id, task);
    }
}

/// 流式线程回传：协议事件与最终结果分开，最终结果只用一次。
enum HttpStreamMessage {
    Event(fluxdb_app::HttpStreamEvent),
    Done(Result<(), fluxdb_core::UserFacingError>),
}

/// 响应是否为 SSE；只认 Content-Type，避免把普通文本误当事件流增量刷新。
fn http_headers_are_event_stream(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-type")
            && value.to_ascii_lowercase().contains("text/event-stream")
    })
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
mod http_multipart_file_tests {
    use super::*;

    #[test]
    fn multipart_file_payload_keeps_raw_bytes() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("fluxdb-upload-{nanos}.bin"));
        let file_bytes = [0xff, 0x00, b'A', b'B'];
        std::fs::write(&path, file_bytes).expect("write upload file");
        let fields = vec![
            fluxdb_core::HttpBodyField {
                name: "note".into(),
                value: "hi".into(),
                enabled: true,
                is_file: false,
                description: String::new(),
            },
            fluxdb_core::HttpBodyField {
                name: "file".into(),
                value: path.display().to_string(),
                enabled: true,
                is_file: true,
                description: String::new(),
            },
        ];
        let (payload, content_type) = http_body_wire_payload(
            HttpBodyKind::FormData,
            HttpRawLanguage::Json,
            "",
            &fields,
            Some("TESTBOUNDARY"),
        )
        .expect("payload");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            content_type.as_deref(),
            Some("multipart/form-data; boundary=TESTBOUNDARY")
        );
        assert!(
            payload
                .windows(file_bytes.len())
                .any(|window| window == file_bytes)
        );
        let text = String::from_utf8_lossy(&payload);
        assert!(text.contains("name=\"note\""));
        assert!(text.contains("filename=\"fluxdb-upload-"));
        assert!(text.contains("--TESTBOUNDARY--"));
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
