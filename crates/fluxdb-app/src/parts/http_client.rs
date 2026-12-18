// HTTP / API 请求工作台的同步执行层。
//
// 只负责「把一次请求发出去、把响应收敛成可展示快照」；调用方（桌面端）必须放到
// 后台线程执行，避免阻塞 GPUI 主线程。这里不保存任何凭据，请求头只在本次调用内使用。

/// 响应正文展示上限：2 MiB。超出部分丢弃，但保留截断标记与原始字节数。
pub const HTTP_RESPONSE_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// 发送层自动补的请求头；`None` 表示由传输层在发送时计算，界面只展示占位。
///
/// 顺序与 Apifox 的「自动生成的请求头」一致。用户显式设置同名头时保留用户值。
/// `user_agent` 由调用方提供：应用版本属于 UI 层，本 crate 的包版本不代表产品版本。
pub fn http_auto_headers(user_agent: &str) -> Vec<(&str, Option<&str>)> {
    vec![
        ("Cache-Control", Some("no-cache")),
        ("Content-Length", None),
        ("Cookie", None),
        ("Host", None),
        ("User-Agent", Some(user_agent)),
        ("Accept", Some("*/*")),
        ("Accept-Encoding", Some("gzip")),
        ("Connection", Some("keep-alive")),
    ]
}

/// 自动头中不可取消勾选的项：Cache-Control 由产品固定；Host / Content-Length
/// 由 HTTP 协议强制写入，关掉也发不出去，界面不提供假开关。
pub const HTTP_AUTO_HEADERS_LOCKED: &[&str] = &["Cache-Control", "Content-Length", "Host"];

/// 合并自动请求头：只补用户没写的名字，大小写不敏感；被取消勾选的不补。
fn with_auto_headers(
    mut headers: Vec<(String, String)>,
    user_agent: &str,
    disabled: &[String],
) -> Vec<(String, String)> {
    for (name, value) in http_auto_headers(user_agent) {
        let Some(value) = value else {
            continue;
        };
        if disabled.iter().any(|item| item.eq_ignore_ascii_case(name)) {
            continue;
        }
        if !headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            headers.push((name.to_string(), value.to_string()));
        }
    }
    headers
}

fn user_error(message: impl Into<String>) -> UserFacingError {
    UserFacingError::from(Error::new(ErrorKind::Connection, message.into()))
}

/// 传输层错误：`message` 给用户看，`detail` 保留底层原文供排查。
/// 不复用 `From<Error>`，避免标题固定成「连接失败」而掩盖 DNS / TLS 等原因。
fn transport_error(message: String, detail: Option<String>, retryable: bool) -> UserFacingError {
    UserFacingError {
        title: "请求失败".to_string(),
        message,
        detail,
        retryable,
    }
}

/// 把 ureq 的传输错误翻译成可展示原因；DNS 阶段失败单独区分，
/// 避免和 TCP 连接失败混成一句「请检查地址与网络」。
fn transport_error_for(
    error: ureq::Error,
    host_label: &str,
    endpoint: &str,
    dns_error: Option<String>,
) -> UserFacingError {
    match error {
        ureq::Error::Timeout(_) => transport_error("请求超时".to_string(), None, true),
        ureq::Error::HostNotFound => transport_error(
            format!("无法解析主机 {host_label}（DNS 查询失败）"),
            dns_error,
            true,
        ),
        ureq::Error::Io(error) => {
            if let Some(detail) = dns_error {
                transport_error(
                    format!("无法解析主机 {host_label}（DNS 查询失败）"),
                    Some(detail),
                    true,
                )
            } else {
                transport_error(
                    format!("无法连接到 {endpoint}：{error}"),
                    Some(error.to_string()),
                    true,
                )
            }
        }
        ureq::Error::ConnectionFailed => transport_error(
            format!("无法连接到 {endpoint}"),
            Some("connection failed".to_string()),
            true,
        ),
        ureq::Error::Tls(message) => transport_error(
            format!("TLS 握手失败：{message}"),
            Some(message.to_string()),
            false,
        ),
        ureq::Error::InvalidProxyUrl => transport_error(
            "代理地址无效".to_string(),
            Some("invalid proxy url".to_string()),
            false,
        ),
        ureq::Error::BadUri(message) => transport_error(
            format!("请求地址无效：{message}"),
            Some(message.clone()),
            false,
        ),
        ureq::Error::Protocol(error) => transport_error(
            format!("HTTP 协议错误：{error}"),
            Some(error.to_string()),
            true,
        ),
        ureq::Error::Http(error) => transport_error(
            format!("请求构造错误：{error}"),
            Some(error.to_string()),
            false,
        ),
        ureq::Error::RedirectFailed => transport_error(
            "重定向失败：该请求方法不能自动跟随重定向".to_string(),
            Some("redirect failed".to_string()),
            false,
        ),
        other => transport_error(format!("请求失败：{other}"), Some(other.to_string()), false),
    }
}

/// 组装传输层 TLS 配置：可选关闭校验 + 客户端证书（mTLS）。
///
/// 证书与私钥必须成对提供；文件内容只进入内存 TLS 配置，不写入状态或日志。
fn http_tls_config(
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<ureq::tls::TlsConfig, UserFacingError> {
    let mut builder = ureq::tls::TlsConfig::builder();
    if !transport.verify_tls {
        builder = builder.disable_verification(true);
    }
    let cert_path = transport.client_cert_path.trim();
    let key_path = transport.client_key_path.trim();
    if cert_path.is_empty() != key_path.is_empty() {
        return Err(user_error("客户端证书和私钥必须成对配置"));
    }
    if !cert_path.is_empty() {
        let cert_pem = std::fs::read(cert_path)
            .map_err(|error| user_error(format!("客户端证书读取失败：{error}")))?;
        let key_pem = std::fs::read(key_path)
            .map_err(|error| user_error(format!("客户端私钥读取失败：{error}")))?;
        let mut certs = Vec::new();
        for item in ureq::tls::parse_pem(&cert_pem) {
            let item =
                item.map_err(|error| user_error(format!("客户端证书解析失败：{error}")))?;
            if let ureq::tls::PemItem::Certificate(cert) = item {
                certs.push(cert);
            }
        }
        if certs.is_empty() {
            return Err(user_error("客户端证书文件里没有找到证书"));
        }
        let key = ureq::tls::PrivateKey::from_pem(&key_pem)
            .map_err(|error| user_error(format!("客户端私钥解析失败：{error}")))?;
        builder = builder.client_cert(Some(ureq::tls::ClientCert::new_with_certs(&certs, key)));
    }
    Ok(builder.build())
}

fn apply_headers<B>(
    request: ureq::RequestBuilder<B>,
    headers: &[(String, String)],
) -> ureq::RequestBuilder<B> {
    headers.iter().fold(request, |request, (name, value)| {
        request.header(name.as_str(), value.as_str())
    })
}

/// 解析 `Name: Value` 形式的请求头文本。
///
/// 空行与 `#` 注释行忽略；缺少冒号或空名字按行号报错，且**不回显**值，
/// 避免把用户粘贴的令牌写进错误消息。
fn parse_headers(text: &str) -> Result<Vec<(String, String)>, UserFacingError> {
    let mut headers = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(user_error(format!(
                "请求头第 {} 行缺少冒号，应为 Name: Value",
                index + 1
            )));
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            return Err(user_error(format!("请求头第 {} 行名称为空", index + 1)));
        }
        if value.contains('\r') || value.contains('\n') {
            return Err(user_error(format!("请求头第 {} 行包含换行符", index + 1)));
        }
        headers.push((name.to_string(), value.to_string()));
    }
    Ok(headers)
}

fn header_lines(headers: &str) -> Vec<String> {
    headers.lines().map(str::to_string).collect()
}

fn has_header_line(lines: &[String], name: &str) -> bool {
    lines.iter().any(|line| {
        line.split_once(':')
            .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case(name))
    })
}

fn content_type(headers: &str) -> String {
    headers
        .lines()
        .find_map(|line| {
            line.split_once(':').and_then(|(key, value)| {
                key.trim()
                    .eq_ignore_ascii_case("content-type")
                    .then(|| value.trim().to_ascii_lowercase())
            })
        })
        .unwrap_or_default()
}

fn valid_param_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['\r', '\n', ':'])
}

fn valid_param_value(value: &str) -> bool {
    !value.contains(['\r', '\n'])
}

/// 把启用的全局参数合并进一次请求；请求里已有的同名项优先。
///
/// 只处理普通文本请求；Body 仅在 JSON 对象或 `application/x-www-form-urlencoded`
/// 时合并，其它正文类型原样保留。
pub fn apply_http_global_params(
    url: &str,
    headers_text: &str,
    body: &str,
    params: &[fluxdb_core::HttpGlobalParam],
) -> (String, String, String) {
    use fluxdb_core::HttpGlobalParamKind as Kind;

    let active: Vec<&fluxdb_core::HttpGlobalParam> = params
        .iter()
        .filter(|param| {
            param.enabled && valid_param_name(param.name.trim()) && valid_param_value(&param.value)
        })
        .collect();
    if active.is_empty() {
        return (url.to_string(), headers_text.to_string(), body.to_string());
    }

    let mut headers = headers_text.to_string();
    let mut lines = header_lines(headers_text);

    // Header：请求级同名头优先。
    for param in active.iter().filter(|param| param.kind == Kind::Header) {
        let name = param.name.trim();
        if has_header_line(&lines, name) {
            continue;
        }
        lines.push(format!("{name}: {}", param.value));
    }

    // Cookie：并入已有 Cookie 头；没有则新建一行。
    let cookies: Vec<String> = active
        .iter()
        .filter(|param| param.kind == Kind::Cookie)
        .map(|param| format!("{}={}", param.name.trim(), param.value))
        .collect();
    if !cookies.is_empty() {
        if let Some(line) = lines.iter_mut().find(|line| {
            line.split_once(':')
                .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("cookie"))
        }) {
            *line = format!("{}; {}", line.trim_end(), cookies.join("; "));
        } else {
            lines.push(format!("Cookie: {}", cookies.join("; ")));
        }
    }
    if !lines.is_empty() {
        headers = lines.join("\n");
    }

    // Query：追加 URL 中不存在的参数名。
    let mut url = url.to_string();
    let query_params: Vec<&fluxdb_core::HttpGlobalParam> = active
        .iter()
        .copied()
        .filter(|param| param.kind == Kind::Query)
        .collect();
    if !query_params.is_empty()
        && let Ok(mut parsed) = url::Url::parse(&url)
    {
        let existing: std::collections::BTreeSet<String> = parsed
            .query_pairs()
            .map(|(name, _)| name.into_owned())
            .collect();
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in parsed.query_pairs() {
            serializer.append_pair(&name, &value);
        }
        for param in query_params {
            let name = param.name.trim();
            if !existing.contains(name) {
                serializer.append_pair(name, &param.value);
            }
        }
        let query = serializer.finish();
        parsed.set_query((!query.is_empty()).then_some(query.as_str()));
        url = parsed.to_string();
    }

    // Body：只合并 JSON 对象或表单。
    let mut body = body.to_string();
    let body_params: Vec<&fluxdb_core::HttpGlobalParam> = active
        .iter()
        .copied()
        .filter(|param| param.kind == Kind::Body)
        .collect();
    if !body_params.is_empty() && !body.trim().is_empty() {
        let content_type = content_type(&headers);
        let is_form = content_type.contains("application/x-www-form-urlencoded");
        if is_form {
            let existing: std::collections::BTreeSet<String> =
                url::form_urlencoded::parse(body.as_bytes())
                    .map(|(name, _)| name.into_owned())
                    .collect();
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (name, value) in url::form_urlencoded::parse(body.as_bytes()) {
                serializer.append_pair(&name, &value);
            }
            for param in body_params {
                let name = param.name.trim();
                if !existing.contains(name) {
                    serializer.append_pair(name, &param.value);
                }
            }
            body = serializer.finish();
        } else if (content_type.is_empty() || content_type.contains("json"))
            && let Ok(serde_json::Value::Object(mut object)) =
                serde_json::from_str::<serde_json::Value>(&body)
        {
            for param in body_params {
                let name = param.name.trim();
                object
                    .entry(name.to_string())
                    .or_insert_with(|| serde_json::Value::String(param.value.clone()));
            }
            body = serde_json::Value::Object(object).to_string();
        }
    }

    (url, headers, body)
}

fn response_headers(response: &ureq::http::Response<ureq::Body>) -> Vec<(String, String)> {
    response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or("<非 UTF-8>").to_string(),
            )
        })
        .collect()
}

/// 连接阶段信息。ureq 不暴露耗时与地址，只能包一层 resolver / connector 自己记录。
#[derive(Clone, Debug, Default)]
struct HttpConnectInfo {
    dns_ms: u64,
    tcp_ms: u64,
    tls_ms: u64,
    /// 解析出的远端 IP（不含端口）；多次重定向时取最后一跳。
    remote_addr: Option<String>,
    /// DNS 解析失败的底层原文；用于把 io 错误和普通连接失败区分开。
    dns_error: Option<String>,
}

#[derive(Clone, Copy, Debug)]
enum ConnectPhase {
    Dns,
    Tcp,
    Tls,
}

type SharedConnectInfo = std::sync::Arc<std::sync::Mutex<HttpConnectInfo>>;

fn record_timing(info: &SharedConnectInfo, phase: ConnectPhase, started: std::time::Instant) {
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if let Ok(mut current) = info.lock() {
        match phase {
            ConnectPhase::Dns => current.dns_ms = current.dns_ms.saturating_add(ms),
            ConnectPhase::Tcp => current.tcp_ms = current.tcp_ms.saturating_add(ms),
            ConnectPhase::Tls => current.tls_ms = current.tls_ms.saturating_add(ms),
        }
    }
}

/// 取到目标 IP 的本机出口地址。UDP `connect` 只查路由表、不发包；
/// 拿到的端口与真实连接不同，界面只展示 IP。
fn local_ip_for(remote: &str) -> Option<String> {
    let ip: std::net::IpAddr = remote.parse().ok()?;
    let bind = if ip.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let socket = std::net::UdpSocket::bind(bind).ok()?;
    socket.connect((ip, 9)).ok()?;
    Some(socket.local_addr().ok()?.ip().to_string())
}

/// 计时版 DNS resolver：实际解析仍走 ureq 默认实现。
#[derive(Debug)]
struct TimedResolver {
    inner: ureq::unversioned::resolver::DefaultResolver,
    info: SharedConnectInfo,
}

impl ureq::unversioned::resolver::Resolver for TimedResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let started = std::time::Instant::now();
        let result = self.inner.resolve(uri, config, timeout);
        record_timing(&self.info, ConnectPhase::Dns, started);
        if let Err(error) = &result
            && !matches!(error, ureq::Error::Timeout(_))
            && let Ok(mut current) = self.info.lock()
        {
            current.dns_error = Some(error.to_string());
        }
        if let Ok(addrs) = &result
            && let Some(addr) = addrs.iter().next()
            && let Ok(mut current) = self.info.lock()
        {
            current.remote_addr = Some(addr.ip().to_string());
        }
        result
    }
}

/// 计时版 connector：包住 TCP / TLS 两个阶段，连接行为不变。
#[derive(Debug)]
struct TimedConnector<C> {
    inner: C,
    phase: ConnectPhase,
    info: SharedConnectInfo,
}

impl<In, C> ureq::unversioned::transport::Connector<In> for TimedConnector<C>
where
    In: ureq::unversioned::transport::Transport,
    C: ureq::unversioned::transport::Connector<In>,
{
    type Out = C::Out;

    fn connect(
        &self,
        details: &ureq::unversioned::transport::ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let started = std::time::Instant::now();
        let result = self.inner.connect(details, chained);
        record_timing(&self.info, self.phase, started);
        result
    }
}

/// 流式接收事件：`Started` 在响应头到达时给出状态与头；`Chunk` 是原始正文字节增量；
/// `Finished` 携带与普通请求一致的完整快照。正文仍受 2 MiB 上限约束。
pub enum HttpStreamEvent {
    Started {
        status: u16,
        reason: String,
        headers: Vec<(String, String)>,
        http_version: String,
    },
    Chunk(Vec<u8>),
    Finished(HttpResponseState),
}

/// 执行一次 HTTP 请求并返回可展示的响应快照。
///
/// `auth` 在发送线程里换算成请求头：静态签名直接写入；OAuth 2.0 会先取 token；
/// Digest / NTLM 在收到 401 挑战后重发一次。凭据只在本调用内使用。
pub fn execute_http_request(
    method: HttpMethod,
    url: &str,
    headers_text: &str,
    body: &[u8],
    user_agent: &str,
    disabled_auto_headers: &[String],
    auth: Option<&HttpAuthConfig>,
    transport: fluxdb_core::HttpTransportSettings,
) -> Result<HttpResponseState, UserFacingError> {
    execute_http_request_inner(
        method,
        url,
        headers_text,
        body,
        user_agent,
        disabled_auto_headers,
        auth,
        transport,
        None,
        None,
    )
}

/// 流式执行一次 HTTP 请求。SSE（`text/event-stream`）与普通响应用同一套读取路径，
/// 调用方按 Content-Type 决定是否增量展示；`cancel` 在每个正文分片之间检查。
pub fn execute_http_request_streaming(
    method: HttpMethod,
    url: &str,
    headers_text: &str,
    body: &[u8],
    user_agent: &str,
    disabled_auto_headers: &[String],
    auth: Option<&HttpAuthConfig>,
    transport: fluxdb_core::HttpTransportSettings,
    cancel: &std::sync::atomic::AtomicBool,
    on_event: &mut dyn FnMut(HttpStreamEvent),
) -> Result<(), UserFacingError> {
    let response = execute_http_request_inner(
        method,
        url,
        headers_text,
        body,
        user_agent,
        disabled_auto_headers,
        auth,
        transport,
        Some(cancel),
        Some(on_event),
    )?;
    on_event(HttpStreamEvent::Finished(response));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_http_request_inner(
    method: HttpMethod,
    url: &str,
    headers_text: &str,
    body: &[u8],
    user_agent: &str,
    disabled_auto_headers: &[String],
    auth: Option<&HttpAuthConfig>,
    transport: fluxdb_core::HttpTransportSettings,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_event: Option<&mut dyn FnMut(HttpStreamEvent)>,
) -> Result<HttpResponseState, UserFacingError> {
    let prepare_started = std::time::Instant::now();
    let url = url.trim();
    if url.is_empty() {
        return Err(user_error("请先填写请求地址"));
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(user_error("仅支持 http:// 或 https:// 地址"));
    }
    let auth_request = HttpAuthRequest {
        method: method.as_str(),
        url,
        headers: headers_text,
        body,
    };
    let (url, headers_text) = match auth {
        Some(config) => match http_auth_apply(config, &auth_request, &transport).map_err(user_error)? {
            Some((url, headers)) => (url, headers),
            None => (url.to_string(), headers_text.to_string()),
        },
        None => (url.to_string(), headers_text.to_string()),
    };
    let url = url.as_str();
    let mut headers = with_auto_headers(
        parse_headers(&headers_text)?,
        user_agent,
        disabled_auto_headers,
    );
    let disabled = |name: &str| {
        disabled_auto_headers
            .iter()
            .any(|item| item.eq_ignore_ascii_case(name))
    };
    let timeout =
        (transport.timeout_ms > 0).then(|| std::time::Duration::from_millis(transport.timeout_ms));
    let mut config = ureq::Agent::config_builder()
        // 3xx/4xx/5xx 都是有效响应，不能当传输错误吞掉。
        .http_status_as_error(false)
        .max_redirects(if transport.follow_redirects { 5 } else { 0 })
        .timeout_global(timeout);
    let proxy_url = transport.proxy_url.trim();
    if !proxy_url.is_empty() {
        // 代理凭据不允许随普通配置保存；需要认证时请使用免凭据代理入口。
        let parsed = url::Url::parse(proxy_url)
            .map_err(|_| user_error("代理地址格式无效，示例：http://127.0.0.1:8080"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(user_error("代理地址不能包含用户名或密码"));
        }
        if !matches!(
            parsed.scheme(),
            "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
        ) {
            return Err(user_error("代理仅支持 http/https/socks4/socks5 地址"));
        }
        let proxy = ureq::Proxy::new(proxy_url).map_err(|error| {
            user_error(format!("代理地址无效：{}", error))
        })?;
        config = config.proxy(Some(proxy));
    }
    if !transport.verify_tls
        || !transport.client_cert_path.trim().is_empty()
        || !transport.client_key_path.trim().is_empty()
    {
        config = config.tls_config(http_tls_config(&transport)?);
    }
    // ureq 在缺省时会自己补 User-Agent / Accept / Accept-Encoding；
    // 用户取消勾选后必须显式关掉，否则“没勾”仍会发出去。
    if disabled("User-Agent") {
        config = config.user_agent("");
    }
    if disabled("Accept") {
        config = config.accept("");
    }
    if disabled("Accept-Encoding") {
        config = config.accept_encoding("");
    }
    use ureq::unversioned::transport::Connector as _;
    let info: SharedConnectInfo = std::sync::Arc::new(std::sync::Mutex::new(Default::default()));
    let connector = ()
        // 与 ureq 默认 connector 链保持一致（CONNECT 代理 → TCP → TLS），只额外计时。
        .chain(ureq::unversioned::transport::ConnectProxyConnector::default())
        .chain(TimedConnector {
            inner: ureq::unversioned::transport::TcpConnector::default(),
            phase: ConnectPhase::Tcp,
            info: info.clone(),
        })
        .chain(TimedConnector {
            inner: ureq::unversioned::transport::RustlsConnector::default(),
            phase: ConnectPhase::Tls,
            info: info.clone(),
        });
    let resolver = TimedResolver {
        inner: ureq::unversioned::resolver::DefaultResolver::default(),
        info: info.clone(),
    };
    let agent = ureq::Agent::with_parts(config.build(), connector, resolver);

    let send = |url: &str, headers: &[(String, String)]| match method {
        HttpMethod::Get => apply_headers(agent.get(url), headers).call(),
        HttpMethod::Head => apply_headers(agent.head(url), headers).call(),
        HttpMethod::Options => apply_headers(agent.options(url), headers).call(),
        // ponytail: ureq 3 的 delete 构造器不带正文；带正文的 DELETE 等后续有需求
        // 再改用 `agent.run(http::Request)`，当前先按无正文发送。
        HttpMethod::Delete => apply_headers(agent.delete(url), headers).call(),
        HttpMethod::Post => apply_headers(agent.post(url), headers).send(body),
        HttpMethod::Put => apply_headers(agent.put(url), headers).send(body),
        HttpMethod::Patch => apply_headers(agent.patch(url), headers).send(body),
    };
    // 失败原因尽量给到「哪台主机、哪一步」，原始错误放进 detail 供排查。
    let parsed_target = url::Url::parse(url).ok();
    let host_label = parsed_target
        .as_ref()
        .and_then(|parsed| parsed.host_str())
        .unwrap_or(url)
        .to_string();
    let endpoint = parsed_target
        .as_ref()
        .and_then(|parsed| parsed.port_or_known_default())
        .map(|port| format!("{host_label}:{port}"))
        .unwrap_or_else(|| host_label.clone());
    let send_error = |error: ureq::Error| {
        let dns_error = info.lock().ok().and_then(|info| info.dns_error.clone());
        transport_error_for(error, &host_label, &endpoint, dns_error)
    };
    let request_header_bytes = method.as_str().len()
        + 1
        + url.len()
        + 1
        + "HTTP/1.1\r\n".len()
        + headers
            .iter()
            .map(|(name, value)| name.len() + 2 + value.len() + 2)
            .sum::<usize>();
    let request_body_bytes = if matches!(
        method,
        HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch
    ) {
        body.len()
    } else {
        0
    };
    let send_started = std::time::Instant::now();
    let mut response = send(url, &headers).map_err(send_error)?;
    // Digest / NTLM 需要先看到 401 挑战；拿到后带应答头重发一次。
    if response.status().as_u16() == 401
        && let Some(config) = auth
    {
        let challenge = response
            .headers()
            .get("www-authenticate")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        if let Some(challenge) = challenge
            && let Some(value) = http_auth_challenge_response(config, &auth_request, &challenge)
                .map_err(user_error)?
        {
            let retry_text = http_auth_set_header(&headers_text, "Authorization", &value);
            headers = with_auto_headers(
                parse_headers(&retry_text)?,
                user_agent,
                disabled_auto_headers,
            );
            response = send(url, &headers).map_err(send_error)?;
        }
    }
    let wait_ms = u64::try_from(send_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let status = response.status().as_u16();
    let reason = response
        .status()
        .canonical_reason()
        .unwrap_or_default()
        .to_string();
    let http_version = match response.version() {
        ureq::http::Version::HTTP_09 => "HTTP/0.9",
        ureq::http::Version::HTTP_10 => "HTTP/1.0",
        ureq::http::Version::HTTP_11 => "HTTP/1.1",
        ureq::http::Version::HTTP_2 => "HTTP/2",
        ureq::http::Version::HTTP_3 => "HTTP/3",
        _ => "HTTP/?",
    }
    .to_string();
    let headers = response_headers(&response);
    let response_header_bytes = http_version.len()
        + 1
        + status.to_string().len()
        + 1
        + reason.len()
        + 2
        + headers
            .iter()
            .map(|(name, value)| name.len() + 2 + value.len() + 2)
            .sum::<usize>();

    if let Some(event) = on_event.as_deref_mut() {
        event(HttpStreamEvent::Started {
            status,
            reason: reason.clone(),
            headers: headers.clone(),
            http_version: http_version.clone(),
        });
    }
    let cancelled = |cancel: Option<&std::sync::atomic::AtomicBool>| {
        cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
    };
    let download_started = std::time::Instant::now();
    let mut bytes = Vec::new();
    // 只引入 trait，避免与 crate 内其他 `Read` 导入重名。
    use std::io::Read as _;
    let mut reader = response
        .body_mut()
        .with_config()
        .reader()
        .take(HTTP_RESPONSE_BODY_LIMIT as u64 + 1);
    let mut buffer = [0u8; 16 * 1024];
    loop {
        if cancelled(cancel) {
            return Err(UserFacingError::from(Error::new(
                ErrorKind::Cancelled,
                "流式请求已取消",
            )));
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|_| user_error("读取响应正文失败"))?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(event) = on_event.as_deref_mut() {
            event(HttpStreamEvent::Chunk(buffer[..read].to_vec()));
        }
    }
    let download_ms = u64::try_from(download_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let process_started = std::time::Instant::now();
    let body_bytes = bytes.len();
    let truncated = body_bytes > HTTP_RESPONSE_BODY_LIMIT;
    if truncated {
        bytes.truncate(HTTP_RESPONSE_BODY_LIMIT);
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();
    let process_ms = u64::try_from(process_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let prepare_ms =
        u64::try_from(send_started.duration_since(prepare_started).as_millis()).unwrap_or(u64::MAX);
    let elapsed_ms = u64::try_from(prepare_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let connect_info = info.lock().map(|t| t.clone()).unwrap_or_default();
    let remote_addr = connect_info.remote_addr.clone().unwrap_or_default();
    let local_addr = local_ip_for(&remote_addr).unwrap_or_default();

    Ok(HttpResponseState {
        status,
        reason,
        headers,
        body,
        body_raw: bytes,
        body_bytes,
        truncated,
        elapsed_ms,
        prepare_ms,
        wait_ms,
        download_ms,
        process_ms,
        dns_ms: connect_info.dns_ms,
        tcp_ms: connect_info.tcp_ms,
        tls_ms: connect_info.tls_ms,
        local_addr,
        remote_addr,
        request_header_bytes,
        request_body_bytes,
        response_header_bytes,
        http_version,
    })
}

#[cfg(test)]
mod http_client_tests {
    use super::*;

    #[test]
    fn proxy_url_with_credentials_is_rejected() {
        let transport = fluxdb_core::HttpTransportSettings {
            proxy_url: "http://user:pass@127.0.0.1:1".into(),
            ..Default::default()
        };
        let error = execute_http_request(
            HttpMethod::Get,
            "http://127.0.0.1:1/",
            "",
            b"",
            "test",
            &[],
            None,
            transport,
        )
        .expect_err("credentialed proxy must be rejected");
        assert!(error.message.contains("不能包含用户名或密码"), "{error:?}");
    }

    #[test]
    fn client_cert_and_key_must_be_paired() {
        let transport = fluxdb_core::HttpTransportSettings {
            client_cert_path: "/tmp/client.crt".into(),
            ..Default::default()
        };
        let error = execute_http_request(
            HttpMethod::Get,
            "https://127.0.0.1:1/",
            "",
            b"",
            "test",
            &[],
            None,
            transport,
        )
        .expect_err("cert without key must be rejected");
        assert!(error.message.contains("成对配置"), "{error:?}");
    }

    #[test]
    fn invalid_client_cert_pem_is_reported_without_echoing_contents() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-mtls-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let cert = dir.join("client.crt");
        let key = dir.join("client.key");
        std::fs::write(&cert, "not-a-cert").expect("cert");
        std::fs::write(&key, "not-a-key").expect("key");
        let transport = fluxdb_core::HttpTransportSettings {
            client_cert_path: cert.display().to_string(),
            client_key_path: key.display().to_string(),
            ..Default::default()
        };
        let result = http_tls_config(&transport);
        let _ = std::fs::remove_dir_all(&dir);
        let error = result.expect_err("invalid PEM must fail");
        assert!(
            error.message.contains("没有找到证书") || error.message.contains("解析失败"),
            "{error:?}"
        );
        assert!(!error.message.contains("not-a-cert"), "不得回显文件内容");
    }

    #[test]
    fn parses_headers_and_skips_comments() {
        let headers = parse_headers("# comment\nAccept: application/json\n\nX-Test: 1:2")
            .expect("headers parse");
        assert_eq!(
            headers,
            vec![
                ("Accept".to_string(), "application/json".to_string()),
                ("X-Test".to_string(), "1:2".to_string()),
            ]
        );
    }

    #[test]
    fn rejects_header_without_colon_without_echoing_value() {
        let error = parse_headers("X-Test value-without-colon").expect_err("must fail");
        assert!(error.message.contains("第 1 行"));
        assert!(!error.message.contains("value-without-colon"));
    }

    #[test]
    fn rejects_non_http_url() {
        let error = execute_http_request(
            HttpMethod::Get,
            "ftp://example.com",
            "",
            b"",
            "test",
            &[],
            None,
            fluxdb_core::HttpTransportSettings::default(),
        )
        .expect_err("must fail");
        assert!(error.message.contains("http://"));
    }

    #[test]
    fn streaming_emits_started_chunks_and_finished() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .expect("write head");
            for part in [b"data: one\n\n".as_slice(), b"data: two\n\n".as_slice()] {
                stream
                    .write_all(format!("{:X}\r\n", part.len()).as_bytes())
                    .expect("write size");
                stream.write_all(part).expect("write chunk");
                stream.write_all(b"\r\n").expect("write chunk end");
                stream.flush().expect("flush");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            stream.write_all(b"0\r\n\r\n").expect("write end");
        });
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut events = Vec::new();
        let mut body = Vec::new();
        execute_http_request_streaming(
            HttpMethod::Get,
            &format!("http://{addr}/events"),
            "",
            b"",
            "test",
            &[],
            None,
            fluxdb_core::HttpTransportSettings::default(),
            &cancel,
            &mut |event| match event {
                HttpStreamEvent::Started { status, .. } => events.push(format!("start:{status}")),
                HttpStreamEvent::Chunk(chunk) => {
                    body.extend_from_slice(&chunk);
                    events.push("chunk".to_string());
                }
                HttpStreamEvent::Finished(response) => {
                    events.push(format!("end:{}", response.status));
                    assert_eq!(response.body, "data: one\n\ndata: two\n\n");
                }
            },
        )
        .expect("streaming request");
        server.join().expect("server");
        assert_eq!(events.first().map(String::as_str), Some("start:200"));
        assert_eq!(events.last().map(String::as_str), Some("end:200"));
        assert!(events.iter().filter(|event| *event == "chunk").count() >= 2);
        assert_eq!(body, b"data: one\n\ndata: two\n\n");
    }

    #[test]
    fn streaming_stops_when_cancelled() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .expect("write head");
            // 持续写入，直到对端取消关闭连接。
            for _ in 0..50 {
                if stream.write_all(b"5\r\ndata:\r\n").is_err() {
                    break;
                }
                let _ = stream.flush();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let error = execute_http_request_streaming(
            HttpMethod::Get,
            &format!("http://{addr}/events"),
            "",
            b"",
            "test",
            &[],
            None,
            fluxdb_core::HttpTransportSettings::default(),
            &cancel,
            &mut |event| {
                if matches!(event, HttpStreamEvent::Chunk(_)) {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
        )
        .expect_err("cancelled stream must stop");
        server.join().expect("server");
        assert_eq!(error.title, "操作已取消");
    }

    #[test]
    fn keeps_raw_response_bytes_for_binary_bodies() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 3\r\nConnection: close\r\n\r\n",
                )
                .expect("write head");
            stream.write_all(&[0xff, 0x00, b'A']).expect("write body");
        });
        let response = execute_http_request(
            HttpMethod::Get,
            &format!("http://{addr}/"),
            "",
            b"",
            "test",
            &[],
            None,
            fluxdb_core::HttpTransportSettings::default(),
        )
        .expect("request");
        server.join().expect("server");
        assert_eq!(response.body_raw, vec![0xff, 0x00, b'A']);
        assert!(response.body.contains('A'));
        assert!(!response.truncated);
    }

    #[test]
    fn timed_connector_sends_and_records_connect_phase() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .expect("write");
        });
        let response = execute_http_request(
            HttpMethod::Get,
            &format!("http://{addr}/"),
            "",
            b"",
            "test",
            &[],
            None,
            fluxdb_core::HttpTransportSettings::default(),
        )
        .expect("request");
        server.join().expect("server");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, "ok");
        // 明文 http 没有 TLS；TCP 阶段包含在等待（TTFB）里。
        assert_eq!(response.tls_ms, 0);
        assert!(response.wait_ms >= response.tcp_ms);
        assert_eq!(response.remote_addr, "127.0.0.1");
        assert!(!response.local_addr.is_empty());
    }

    fn param(
        kind: fluxdb_core::HttpGlobalParamKind,
        name: &str,
        value: &str,
    ) -> fluxdb_core::HttpGlobalParam {
        fluxdb_core::HttpGlobalParam {
            kind,
            name: name.into(),
            value: value.into(),
            enabled: true,
            description: String::new(),
        }
    }

    #[test]
    fn merges_global_headers_cookies_and_query_without_overriding_request() {
        use fluxdb_core::HttpGlobalParamKind as Kind;
        let params = vec![
            param(Kind::Header, "X-Global", "1"),
            param(Kind::Header, "X-Request", "global"),
            param(Kind::Cookie, "sid", "abc"),
            param(Kind::Query, "locale", "zh"),
            param(Kind::Query, "page", "global"),
        ];
        let (url, headers, _) = apply_http_global_params(
            "https://example.com/api?page=2",
            "X-Request: local",
            "",
            &params,
        );
        assert_eq!(url, "https://example.com/api?page=2&locale=zh");
        assert!(headers.contains("X-Global: 1"));
        assert!(headers.contains("X-Request: local"));
        assert!(!headers.contains("X-Request: global"));
        assert!(headers.contains("Cookie: sid=abc"));
    }

    #[test]
    fn merges_global_body_params_only_for_json_objects_and_forms() {
        use fluxdb_core::HttpGlobalParamKind as Kind;
        let params = vec![
            param(Kind::Body, "token", "abc"),
            param(Kind::Body, "page", "global"),
        ];
        let (_, _, body) = apply_http_global_params(
            "https://example.com",
            "Content-Type: application/json",
            r#"{"page":2}"#,
            &params,
        );
        let value: serde_json::Value = serde_json::from_str(&body).expect("json body");
        assert_eq!(value["token"], "abc");
        assert_eq!(value["page"], 2);

        let (_, _, body) = apply_http_global_params(
            "https://example.com",
            "Content-Type: application/x-www-form-urlencoded",
            "page=2",
            &params,
        );
        assert!(body.contains("page=2"));
        assert!(body.contains("token=abc"));

        let (_, _, body) = apply_http_global_params(
            "https://example.com",
            "Content-Type: text/plain",
            "raw",
            &params,
        );
        assert_eq!(body, "raw");
    }

    #[test]
    fn dns_failure_keeps_host_and_underlying_detail() {
        let error = transport_error_for(
            ureq::Error::Io(std::io::Error::other("lookup failed")),
            "devapi.shining3d.io",
            "devapi.shining3d.io:80",
            Some("io: failed to lookup address information".to_string()),
        );
        assert!(error.message.contains("无法解析主机 devapi.shining3d.io"));
        assert_eq!(
            error.detail.as_deref(),
            Some("io: failed to lookup address information")
        );
    }

    #[test]
    fn transport_errors_are_mapped_without_generic_fallback() {
        let host_not_found =
            transport_error_for(ureq::Error::HostNotFound, "missing.test", "missing.test:80", None);
        assert!(host_not_found.message.contains("无法解析主机 missing.test"));

        let connection = transport_error_for(
            ureq::Error::ConnectionFailed,
            "127.0.0.1",
            "127.0.0.1:1",
            None,
        );
        assert!(connection.message.contains("无法连接到 127.0.0.1:1"));

        let tls = transport_error_for(
            ureq::Error::Tls("certificate verify failed"),
            "example.com",
            "example.com:443",
            None,
        );
        assert!(tls.message.contains("TLS 握手失败"));
        assert!(!tls.retryable);
    }
}
