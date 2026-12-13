// OAuth 2.0 取 token 与授权码回调。
//
// - client_credentials / password：发送时直接请求 Token URL。
// - authorization_code：先在鉴权页点击「授权」，打开系统浏览器并监听
//   `127.0.0.1:<随机端口>/callback`；回调成功后用 code + PKCE 换 token。
// - 取到的 token 只留在本进程内存，按鉴权字段指纹缓存；刷新令牌同样不落盘。
//
// 错误消息不回显响应正文或回调参数，避免把 code / token 带进日志。

use std::net::{TcpListener, TcpStream};
use std::sync::OnceLock as OAuthOnceLock;
use std::sync::atomic::{AtomicBool as OAuthAtomicBool, Ordering as OAuthOrdering};
use std::time::{Duration as OAuthDuration, Instant as OAuthInstant};


/// 等待浏览器回调的上限；超时后自动关闭监听端口。
const OAUTH2_CALLBACK_TIMEOUT: OAuthDuration = OAuthDuration::from_secs(300);
/// Token 端点请求上限，与普通请求一致。
const OAUTH2_TOKEN_TIMEOUT: OAuthDuration = OAuthDuration::from_secs(30);
/// 缓存最多保留的鉴权配置数量，避免反复改字段后无限增长。
const OAUTH2_CACHE_LIMIT: usize = 64;

#[derive(Clone)]
struct HttpOAuth2Token {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<OAuthInstant>,
}

impl HttpOAuth2Token {
    fn valid(&self) -> bool {
        self.expires_at
            .is_none_or(|expires_at| expires_at > OAuthInstant::now() + OAuthDuration::from_secs(30))
    }
}

fn http_oauth2_token_cache() -> &'static std::sync::Mutex<std::collections::HashMap<u64, HttpOAuth2Token>> {
    static CACHE: OAuthOnceLock<std::sync::Mutex<std::collections::HashMap<u64, HttpOAuth2Token>>> = OAuthOnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 鉴权配置指纹：只用于内存缓存定位；字段变化后自动 miss，不复用旧 token。
fn http_oauth2_fingerprint(fields: &BTreeMap<String, String>) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (key, value) in fields {
        key.hash(&mut hasher);
        value.hash(&mut hasher);
    }
    hasher.finish()
}

/// 缓存当前鉴权配置的 token 状态；不暴露 token 本身。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HttpOAuth2TokenStatus {
    Missing,
    Valid,
    Expired,
}

pub fn http_oauth2_token_status(fields: &BTreeMap<String, String>) -> HttpOAuth2TokenStatus {
    let key = http_oauth2_fingerprint(fields);
    let Ok(cache) = http_oauth2_token_cache().lock() else {
        return HttpOAuth2TokenStatus::Missing;
    };
    match cache.get(&key) {
        None => HttpOAuth2TokenStatus::Missing,
        Some(token) if token.valid() => HttpOAuth2TokenStatus::Valid,
        Some(_) => HttpOAuth2TokenStatus::Expired,
    }
}

fn http_oauth2_store_token(fields: &BTreeMap<String, String>, token: HttpOAuth2Token) {
    let key = http_oauth2_fingerprint(fields);
    let Ok(mut cache) = http_oauth2_token_cache().lock() else {
        return;
    };
    if cache.len() >= OAUTH2_CACHE_LIMIT && !cache.contains_key(&key) {
        cache.clear();
    }
    cache.insert(key, token);
}

fn http_oauth2_remove_token(fields: &BTreeMap<String, String>) {
    let key = http_oauth2_fingerprint(fields);
    if let Ok(mut cache) = http_oauth2_token_cache().lock() {
        cache.remove(&key);
    }
}

/// 发送线程里取 access token：优先内存缓存，过期时用刷新令牌续期。
pub(crate) fn http_auth_oauth2_access_token(
    fields: &BTreeMap<String, String>,
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<String, String> {
    let grant = http_oauth2_grant(fields);
    let key = http_oauth2_fingerprint(fields);
    let cached = http_oauth2_token_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&key).cloned());
    if let Some(token) = cached.as_ref() {
        if token.valid() {
            return Ok(token.access_token.clone());
        }
        if let Some(refresh_token) = token.refresh_token.as_deref() {
            match http_oauth2_refresh(fields, refresh_token, transport) {
                Ok(token) => {
                    let access_token = token.access_token.clone();
                    http_oauth2_store_token(fields, token);
                    return Ok(access_token);
                }
                Err(error) => {
                    // 刷新失败可能是 provider 撤销了授权：清掉缓存，提示重新授权。
                    http_oauth2_remove_token(fields);
                    if grant == "authorization_code" {
                        return Err(format!("{error}；请重新点击「授权」"));
                    }
                }
            }
        } else if grant == "authorization_code" {
            http_oauth2_remove_token(fields);
            return Err("OAuth 2.0 授权已过期，请重新点击「授权」".to_string());
        }
    }
    if grant == "authorization_code" {
        return Err("OAuth 2.0 尚未授权，请先在鉴权页点击「授权」".to_string());
    }
    let token = http_oauth2_request_token(fields, transport)?;
    let access_token = token.access_token.clone();
    http_oauth2_store_token(fields, token);
    Ok(access_token)
}

fn http_oauth2_grant(fields: &BTreeMap<String, String>) -> &str {
    let value = fields
        .get(http_auth_keys::GRANT_TYPE)
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    if value.is_empty() {
        "client_credentials"
    } else {
        value
    }
}

fn http_oauth2_field<'a>(fields: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    fields.get(key).map(String::as_str).unwrap_or("").trim()
}

fn http_oauth2_token_agent(
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<ureq::Agent, String> {
    let timeout =
        (transport.timeout_ms > 0).then(|| OAuthDuration::from_millis(transport.timeout_ms));
    let mut config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(if transport.follow_redirects { 5 } else { 0 })
        .timeout_global(Some(timeout.unwrap_or(OAUTH2_TOKEN_TIMEOUT)));
    let proxy_url = transport.proxy_url.trim();
    if !proxy_url.is_empty() {
        let parsed =
            url::Url::parse(proxy_url).map_err(|_| "代理地址格式无效".to_string())?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("代理地址不能包含用户名或密码".to_string());
        }
        let proxy = ureq::Proxy::new(proxy_url).map_err(|_| "代理地址无效".to_string())?;
        config = config.proxy(Some(proxy));
    }
    if !transport.verify_tls
        || !transport.client_cert_path.trim().is_empty()
        || !transport.client_key_path.trim().is_empty()
    {
        config = config.tls_config(http_tls_config(transport).map_err(|error| error.message)?);
    }
    Ok(config.build().into())
}

fn http_oauth2_send_token_request(
    fields: &BTreeMap<String, String>,
    transport: &fluxdb_core::HttpTransportSettings,
    form: &[(String, String)],
) -> Result<HttpOAuth2Token, String> {
    use http_auth_keys as keys;
    let token_url = http_oauth2_field(fields, keys::TOKEN_URL);
    if token_url.is_empty() {
        return Err("OAuth 2.0 需要填写 Token URL".to_string());
    }
    let parsed = url::Url::parse(token_url).map_err(|_| "Token URL 格式无效".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Token URL 仅支持 http/https".to_string());
    }
    let use_basic = http_oauth2_field(fields, keys::TOKEN_AUTH).eq_ignore_ascii_case("basic");
    let client_id = http_oauth2_field(fields, keys::CLIENT_ID);
    let client_secret = http_oauth2_field(fields, keys::CLIENT_SECRET);
    let mut form = form.to_vec();
    if !client_id.is_empty() {
        form.push(("client_id".to_string(), client_id.to_string()));
    }
    if !client_secret.is_empty() && !use_basic {
        form.push(("client_secret".to_string(), client_secret.to_string()));
    }
    let agent = http_oauth2_token_agent(transport)?;
    let mut request = agent.post(token_url);
    if use_basic && !client_id.is_empty() && !client_secret.is_empty() {
        let encoded = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("{client_id}:{client_secret}"),
        );
        request = request.header("Authorization", &format!("Basic {encoded}"));
    }
    let response = request
        .send_form(form.iter().map(|(key, value)| (key.as_str(), value.as_str())))
        .map_err(|error| match error {
            ureq::Error::Timeout(_) => "OAuth 2.0 取 token 超时".to_string(),
            ureq::Error::StatusCode(status) => {
                format!("OAuth 2.0 取 token 失败（HTTP {status}）")
            }
            _ => "OAuth 2.0 取 token 失败，请检查 Token URL 与网络".to_string(),
        })?;
    use std::io::Read as _;
    let status = response.status().as_u16();
    let mut body = String::new();
    response
        .into_body()
        .into_reader()
        .take(1024 * 1024)
        .read_to_string(&mut body)
        .map_err(|_| "OAuth 2.0 token 响应读取失败".to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("OAuth 2.0 取 token 失败（HTTP {status}）"));
    }
    http_oauth2_parse_token(&body)
}

fn http_oauth2_parse_token(body: &str) -> Result<HttpOAuth2Token, String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|_| "OAuth 2.0 token 响应不是合法 JSON".to_string())?;
    let access_token = value
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "OAuth 2.0 token 响应缺少 access_token".to_string())?;
    let refresh_token = value
        .get("refresh_token")
        .and_then(serde_json::Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_string);
    let expires_in = value
        .get("expires_in")
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .filter(|seconds| *seconds > 0);
    Ok(HttpOAuth2Token {
        access_token,
        refresh_token,
        expires_at: expires_in.map(|seconds| OAuthInstant::now() + OAuthDuration::from_secs(seconds)),
    })
}

fn http_oauth2_request_token(
    fields: &BTreeMap<String, String>,
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<HttpOAuth2Token, String> {
    use http_auth_keys as keys;
    let grant = http_oauth2_grant(fields);
    let mut form = vec![("grant_type".to_string(), grant.to_string())];
    let scope = http_oauth2_field(fields, keys::SCOPE);
    if !scope.is_empty() {
        form.push(("scope".to_string(), scope.to_string()));
    }
    match grant {
        "client_credentials" => {}
        "password" => {
            form.push((
                "username".to_string(),
                http_oauth2_field(fields, keys::USERNAME).to_string(),
            ));
            form.push((
                "password".to_string(),
                http_oauth2_field(fields, keys::PASSWORD).to_string(),
            ));
        }
        "authorization_code" => {
            return Err("OAuth 2.0 授权码模式需要先在鉴权页点击「授权」".to_string());
        }
        other => {
            return Err(format!(
                "OAuth 2.0 不支持授权类型 {other}（可选 client_credentials / password / authorization_code）"
            ));
        }
    }
    http_oauth2_send_token_request(fields, transport, &form)
}

fn http_oauth2_refresh(
    fields: &BTreeMap<String, String>,
    refresh_token: &str,
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<HttpOAuth2Token, String> {
    use http_auth_keys as keys;
    let mut form = vec![
        ("grant_type".to_string(), "refresh_token".to_string()),
        ("refresh_token".to_string(), refresh_token.to_string()),
    ];
    let scope = http_oauth2_field(fields, keys::SCOPE);
    if !scope.is_empty() {
        form.push(("scope".to_string(), scope.to_string()));
    }
    let mut token = http_oauth2_send_token_request(fields, transport, &form)?;
    // 部分 provider 刷新时不返回新的 refresh_token，保留旧值。
    if token.refresh_token.is_none() && !refresh_token.is_empty() {
        token.refresh_token = Some(refresh_token.to_string());
    }
    Ok(token)
}

/// 已绑定本地回调端口的授权请求；UI 打开 `authorization_url` 后交给后台等待回调。
pub struct HttpOAuth2PendingAuthorization {
    listener: TcpListener,
    fields: BTreeMap<String, String>,
    authorization_url: String,
    redirect_uri: String,
    expected_state: String,
    code_verifier: Option<String>,
}

impl HttpOAuth2PendingAuthorization {
    pub fn authorization_url(&self) -> &str {
        &self.authorization_url
    }
}

fn http_oauth2_random(len: usize) -> Result<Vec<u8>, String> {
    use ring::rand::SecureRandom as _;
    let mut bytes = vec![0u8; len];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "OAuth 2.0 随机数生成失败".to_string())?;
    Ok(bytes)
}

fn http_oauth2_base64url(bytes: &[u8]) -> String {
    base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes)
}

/// 绑定回调端口并生成授权 URL；必须在 UI 线程调用，随后立即 `open_url`。
pub fn http_oauth2_begin_authorization(
    fields: &BTreeMap<String, String>,
) -> Result<HttpOAuth2PendingAuthorization, String> {
    use http_auth_keys as keys;
    let authorization_url = http_oauth2_field(fields, keys::AUTHORIZATION_URL);
    if authorization_url.is_empty() {
        return Err("OAuth 2.0 授权码模式需要填写 Authorization URL".to_string());
    }
    let parsed = url::Url::parse(authorization_url)
        .map_err(|_| "Authorization URL 格式无效".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Authorization URL 仅支持 http/https".to_string());
    }
    let client_id = http_oauth2_field(fields, keys::CLIENT_ID);
    if client_id.is_empty() {
        return Err("OAuth 2.0 授权码模式需要填写 Client ID".to_string());
    }
    if http_oauth2_field(fields, keys::TOKEN_URL).is_empty() {
        return Err("OAuth 2.0 授权码模式需要填写 Token URL".to_string());
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|error| format!("OAuth 2.0 本地回调端口监听失败：{error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("OAuth 2.0 回调监听配置失败：{error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("OAuth 2.0 回调端口读取失败：{error}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let state = http_oauth2_base64url(&http_oauth2_random(16)?);
    let use_pkce = !http_oauth2_field(fields, keys::PKCE).eq_ignore_ascii_case("false");
    let code_verifier = if use_pkce {
        Some(http_oauth2_base64url(&http_oauth2_random(32)?))
    } else {
        None
    };
    let mut url = parsed;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        query.append_pair("client_id", client_id);
        query.append_pair("redirect_uri", &redirect_uri);
        query.append_pair("state", &state);
        let scope = http_oauth2_field(fields, keys::SCOPE);
        if !scope.is_empty() {
            query.append_pair("scope", scope);
        }
        if let Some(verifier) = code_verifier.as_deref() {
            use sha2::Digest as _;
            let digest = sha2::Sha256::digest(verifier.as_bytes());
            query.append_pair("code_challenge", &http_oauth2_base64url(&digest));
            query.append_pair("code_challenge_method", "S256");
        }
    }
    Ok(HttpOAuth2PendingAuthorization {
        listener,
        fields: fields.clone(),
        authorization_url: url.to_string(),
        redirect_uri,
        expected_state: state,
        code_verifier,
    })
}

fn http_oauth2_callback_response(stream: &mut TcpStream, success: bool) {
    use std::io::Write as _;
    let text = if success {
        "授权完成，可以关闭此窗口并返回 FluxDB。"
    } else {
        "授权未完成，请返回 FluxDB 查看错误信息。"
    };
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>FluxDB OAuth</title>\
         <body style=\"font-family:sans-serif;padding:48px\"><h2>{text}</h2></body>"
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn http_oauth2_callback_query(stream: &mut TcpStream) -> Option<Vec<(String, String)>> {
    use std::io::Read as _;
    stream
        .set_read_timeout(Some(OAuthDuration::from_secs(5)))
        .ok()?;
    let mut buffer = [0u8; 8192];
    let mut length = 0;
    loop {
        let read = stream.read(&mut buffer[length..]).ok()?;
        if read == 0 {
            break;
        }
        length += read;
        if buffer[..length].windows(4).any(|window| window == b"\r\n\r\n") || length == buffer.len()
        {
            break;
        }
    }
    let request = std::str::from_utf8(&buffer[..length]).ok()?;
    let target = request.lines().next()?.split_whitespace().nth(1)?;
    let url = url::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if url.path() != "/callback" {
        return None;
    }
    Some(
        url.query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect(),
    )
}

/// 等待浏览器回调并换 token；阻塞调用，必须放在后台线程。
/// `cancel` 由 UI 持有，重新授权或关闭标签页时置位即可提前结束。
pub fn http_oauth2_finish_authorization(
    pending: HttpOAuth2PendingAuthorization,
    transport: &fluxdb_core::HttpTransportSettings,
    cancel: &OAuthAtomicBool,
) -> Result<(), String> {
    let HttpOAuth2PendingAuthorization {
        listener,
        fields,
        redirect_uri,
        expected_state,
        code_verifier,
        ..
    } = pending;
    let deadline = OAuthInstant::now() + OAUTH2_CALLBACK_TIMEOUT;
    let (mut stream, _) = loop {
        if cancel.load(OAuthOrdering::Relaxed) {
            return Err("OAuth 2.0 授权已取消".to_string());
        }
        if OAuthInstant::now() >= deadline {
            return Err("OAuth 2.0 授权超时，请重新点击「授权」".to_string());
        }
        match listener.accept() {
            Ok((stream, _)) => break (stream, ()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(OAuthDuration::from_millis(100));
            }
            Err(_) => return Err("OAuth 2.0 等待回调失败".to_string()),
        }
    };
    let Some(query) = http_oauth2_callback_query(&mut stream) else {
        http_oauth2_callback_response(&mut stream, false);
        return Err("OAuth 2.0 回调地址无效".to_string());
    };
    if let Some((_, error)) = query.iter().find(|(key, _)| key == "error") {
        http_oauth2_callback_response(&mut stream, false);
        return Err(format!("OAuth 2.0 授权被拒绝（{error}）"));
    }
    let state = query
        .iter()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    if state != expected_state {
        http_oauth2_callback_response(&mut stream, false);
        return Err("OAuth 2.0 回调 state 校验失败".to_string());
    }
    let code = query
        .iter()
        .find(|(key, _)| key == "code")
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty());
    let Some(code) = code else {
        http_oauth2_callback_response(&mut stream, false);
        return Err("OAuth 2.0 回调缺少授权码".to_string());
    };
    let mut form = vec![
        ("grant_type".to_string(), "authorization_code".to_string()),
        ("code".to_string(), code.to_string()),
        ("redirect_uri".to_string(), redirect_uri),
    ];
    if let Some(verifier) = code_verifier {
        form.push(("code_verifier".to_string(), verifier));
    }
    let token = http_oauth2_send_token_request(&fields, transport, &form);
    match token {
        Ok(token) => {
            http_oauth2_store_token(&fields, token);
            http_oauth2_callback_response(&mut stream, true);
            Ok(())
        }
        Err(error) => {
            http_oauth2_callback_response(&mut stream, false);
            Err(error)
        }
    }
}

#[cfg(test)]
mod http_auth_oauth2_tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn requires_token_url() {
        let error =
            http_auth_oauth2_access_token(&fields(&[]), &Default::default()).unwrap_err();
        assert!(error.contains("Token URL"), "{error}");
    }

    #[test]
    fn rejects_unknown_grant() {
        let error = http_auth_oauth2_access_token(
            &fields(&[
                (http_auth_keys::TOKEN_URL, "http://127.0.0.1:9/token"),
                (http_auth_keys::GRANT_TYPE, "implicit"),
            ]),
            &Default::default(),
        )
        .unwrap_err();
        assert!(error.contains("授权类型"), "{error}");
    }

    #[test]
    fn parses_expiry_and_refresh_token() {
        let token =
            http_oauth2_parse_token(r#"{"access_token":"a","refresh_token":"r","expires_in":60}"#)
                .expect("token");
        assert_eq!(token.access_token, "a");
        assert_eq!(token.refresh_token.as_deref(), Some("r"));
        assert!(token.expires_at.is_some());
    }

    /// 最小 HTTP 服务：按顺序接受请求并返回预置响应，同时记录原始请求。
    fn serve_http(
        responses: Vec<String>,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::thread::JoinHandle<()>,
    ) {
        use std::io::{Read as _, Write as _};
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock server");
        let addr = listener.local_addr().expect("mock addr");
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = requests.clone();
        let handle = std::thread::spawn(move || {
            for response_body in responses {
                let (mut stream, _) = listener.accept().expect("accept mock request");
                stream
                    .set_read_timeout(Some(OAuthDuration::from_secs(5)))
                    .expect("read timeout");
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    let read = stream.read(&mut buffer).expect("read mock request");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    let Some((head, request_body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let content_length = head
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("content-length:")
                                .or_else(|| line.strip_prefix("Content-Length:"))
                        })
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request_body.len() >= content_length {
                        break;
                    }
                }
                captured
                    .lock()
                    .expect("capture request")
                    .push(String::from_utf8_lossy(&request).into_owned());
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (format!("http://{addr}/token"), requests, handle)
    }

    fn form_body(request: &str) -> &str {
        request.split_once("\r\n\r\n").map(|(_, body)| body).unwrap_or("")
    }

    #[test]
    fn authorization_code_uses_loopback_pkce_and_caches_token() {
        let (token_url, requests, server) = serve_http(vec![
            r#"{"access_token":"access-1","refresh_token":"refresh-1","expires_in":3600}"#
                .to_string(),
        ]);
        let fields = fields(&[
            (http_auth_keys::GRANT_TYPE, "authorization_code"),
            (
                http_auth_keys::AUTHORIZATION_URL,
                "http://127.0.0.1:9/authorize",
            ),
            (http_auth_keys::TOKEN_URL, token_url.as_str()),
            (http_auth_keys::CLIENT_ID, "client-auth-code"),
            (http_auth_keys::CLIENT_SECRET, "secret"),
            (http_auth_keys::PKCE, "true"),
        ]);
        let pending = http_oauth2_begin_authorization(&fields).expect("begin authorization");
        let authorization = url::Url::parse(pending.authorization_url()).expect("auth url");
        let query: std::collections::BTreeMap<_, _> = authorization
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let redirect_uri = query.get("redirect_uri").expect("redirect_uri").clone();
        let state = query.get("state").expect("state").clone();
        let challenge = query.get("code_challenge").expect("pkce challenge").clone();
        assert_eq!(
            query.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );

        let callback = std::thread::spawn(move || {
            use std::io::{Read as _, Write as _};
            let url = url::Url::parse(&redirect_uri).expect("redirect url");
            let port = url.port().expect("redirect port");
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect callback");
            let request = format!(
                "GET /callback?code=test-code&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).expect("send callback");
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
        });

        let cancel = OAuthAtomicBool::new(false);
        http_oauth2_finish_authorization(pending, &Default::default(), &cancel)
            .expect("finish authorization");
        callback.join().expect("callback thread");
        server.join().expect("token server");

        let token = http_auth_oauth2_access_token(&fields, &Default::default())
            .expect("cached access token");
        assert_eq!(token, "access-1");
        assert_eq!(
            http_oauth2_token_status(&fields),
            HttpOAuth2TokenStatus::Valid
        );

        let request = requests.lock().expect("requests").join("\n");
        let body = form_body(&request);
        assert!(body.contains("grant_type=authorization_code"), "{body}");
        assert!(body.contains("code=test-code"), "{body}");
        let verifier = body
            .split('&')
            .find_map(|pair| pair.strip_prefix("code_verifier="))
            .expect("code_verifier");
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(verifier.as_bytes());
        assert_eq!(http_oauth2_base64url(&digest), challenge);
    }

    #[test]
    fn expired_token_is_refreshed_without_persisting_tokens() {
        let (token_url, requests, server) = serve_http(vec![
            r#"{"access_token":"access-1","refresh_token":"refresh-1","expires_in":1}"#
                .to_string(),
            r#"{"access_token":"access-2","expires_in":3600}"#.to_string(),
        ]);
        let fields = fields(&[
            (http_auth_keys::GRANT_TYPE, "client_credentials"),
            (http_auth_keys::TOKEN_URL, token_url.as_str()),
            (http_auth_keys::CLIENT_ID, "client-refresh"),
            (http_auth_keys::CLIENT_SECRET, "secret"),
        ]);
        assert_eq!(
            http_auth_oauth2_access_token(&fields, &Default::default()).expect("first token"),
            "access-1"
        );
        assert_eq!(
            http_auth_oauth2_access_token(&fields, &Default::default()).expect("refreshed token"),
            "access-2"
        );
        server.join().expect("token server");
        let request = requests.lock().expect("requests").join("\n");
        assert!(request.contains("grant_type=client_credentials"), "{request}");
        assert!(request.contains("grant_type=refresh_token"), "{request}");
        assert!(request.contains("refresh_token=refresh-1"), "{request}");
    }
}
