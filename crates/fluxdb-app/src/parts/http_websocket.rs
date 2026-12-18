// WebSocket 客户端执行层。
//
// 一次调用对应一条连接：握手、收发帧、关闭都在后台线程内完成，UI 通过通道拿事件、
// 通过命令通道发文本。传输层沿用全局网络配置（代理、TLS 校验、mTLS、超时）；
// 消息正文可能含凭据，不写日志、不落库。
//
// 本文件经 include! 汇入 crate-root，顶层不导入短名（与其它 include! 文件重名）。

use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// 单条消息展示上限：超出部分截断，避免大帧拖垮 UI。
pub const WEB_SOCKET_MESSAGE_LIMIT: usize = 256 * 1024;

/// 后台连接发回 UI 的事件。
pub enum WebSocketEvent {
    Connected,
    /// 文本帧（已按上限截断）。
    Text(String),
    /// 二进制帧（Base64 编码，已按上限截断）。
    Binary(String),
    /// 对端或本地正常关闭，附带关闭原因。
    Closed(Option<String>),
    /// 连接/协议错误；只带底层细节，展示文案由 UI 层按语言映射。
    Error(WebSocketError),
}

/// WebSocket 错误分类；`detail` 可能含地址或底层错误文本，不含请求头与凭据。
pub enum WebSocketError {
    InvalidScheme,
    InvalidUrl,
    InvalidHeaderName,
    InvalidHeaderValue,
    RuntimeStart(String),
    ConnectFailed(String),
    ConnectTimeout,
    InvalidProxy,
    ProxyUnsupported,
    ProxyConnectFailed(String),
    TlsConfig(String),
    SendFailed(String),
    ConnectionLost(String),
}

/// UI 发往连接线程的命令。
pub enum WebSocketCommand {
    Text(String),
    Close,
}

fn validate_headers(headers: &[(String, String)]) -> Result<(), WebSocketError> {
    for (name, value) in headers {
        if name.trim().is_empty() || name.contains(['\r', '\n', ':']) {
            return Err(WebSocketError::InvalidHeaderName);
        }
        if value.contains(['\r', '\n']) {
            return Err(WebSocketError::InvalidHeaderValue);
        }
    }
    Ok(())
}

fn ws_truncate_bytes(mut bytes: Vec<u8>) -> (Vec<u8>, bool) {
    if bytes.len() <= WEB_SOCKET_MESSAGE_LIMIT {
        return (bytes, false);
    }
    bytes.truncate(WEB_SOCKET_MESSAGE_LIMIT);
    (bytes, true)
}

/// 连接阶段上限。总超时为 0（HTTP 语义为不设限）时仍给握手一个上限，
/// 避免后台线程在不可达地址上永久阻塞。
fn websocket_connect_timeout(transport: &fluxdb_core::HttpTransportSettings) -> std::time::Duration {
    if transport.timeout_ms == 0 {
        std::time::Duration::from_secs(60)
    } else {
        std::time::Duration::from_millis(transport.timeout_ms)
    }
}

/// 关闭证书校验时的验证器：只跳过链与主机名校验，签名仍按协议验证。
#[derive(Debug)]
struct WebSocketNoVerify {
    provider: std::sync::Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for WebSocketNoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 组装 WebSocket 的 rustls 配置。
///
/// 始终显式指定 provider，避免进程内多个 crypto feature 并存时默认 provider 不确定；
/// 根证书固定用 webpki 内置集合，保持与 HTTP 客户端的判定一致。证书与私钥必须成对，
/// 文件内容只进入内存配置。
fn websocket_tls_config(
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<std::sync::Arc<rustls::ClientConfig>, WebSocketError> {
    let cert_path = transport.client_cert_path.trim();
    let key_path = transport.client_key_path.trim();
    if cert_path.is_empty() != key_path.is_empty() {
        return Err(WebSocketError::TlsConfig(
            "客户端证书和私钥必须成对配置".to_string(),
        ));
    }
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.to_vec());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|error| WebSocketError::TlsConfig(error.to_string()))?
        .with_root_certificates(roots);
    let mut config = if cert_path.is_empty() {
        builder.with_no_client_auth()
    } else {
        let cert_pem = std::fs::read(cert_path).map_err(|error| {
            WebSocketError::TlsConfig(format!("客户端证书读取失败：{error}"))
        })?;
        let key_pem = std::fs::read(key_path).map_err(|error| {
            WebSocketError::TlsConfig(format!("客户端私钥读取失败：{error}"))
        })?;
        let certs = rustls_pemfile::certs(&mut &cert_pem[..])
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                WebSocketError::TlsConfig(format!("客户端证书解析失败：{error}"))
            })?;
        if certs.is_empty() {
            return Err(WebSocketError::TlsConfig(
                "客户端证书文件里没有找到证书".to_string(),
            ));
        }
        let key = rustls_pemfile::private_key(&mut &key_pem[..])
            .map_err(|error| {
                WebSocketError::TlsConfig(format!("客户端私钥解析失败：{error}"))
            })?
            .ok_or_else(|| {
                WebSocketError::TlsConfig("客户端私钥文件里没有找到私钥".to_string())
            })?;
        builder
            .with_client_auth_cert(certs, key)
            .map_err(|error| {
                WebSocketError::TlsConfig(format!("客户端证书与私钥不匹配：{error}"))
            })?
    };
    if !transport.verify_tls {
        config
            .dangerous()
            .set_certificate_verifier(std::sync::Arc::new(WebSocketNoVerify { provider }));
    }
    Ok(std::sync::Arc::new(config))
}

/// 建立到 WebSocket 服务端的 TCP 流；有代理时先完成隧道。
///
/// 只接受无内嵌凭据的 `http://` 与 `socks5://` 代理；HTTPS 代理需要额外 TLS 隧道，
/// 当前明确报不支持，避免静默直连。
async fn websocket_open_stream(
    request: &tokio_tungstenite::tungstenite::http::Request<()>,
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<tokio::net::TcpStream, WebSocketError> {
    let uri = request.uri();
    let tls = uri.scheme_str() == Some("wss");
    let host = uri.host().ok_or(WebSocketError::InvalidUrl)?.to_string();
    let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
    let port = uri
        .port_u16()
        .unwrap_or(if tls { 443 } else { 80 });
    let proxy = transport.proxy_url.trim();
    if proxy.is_empty() {
        return tokio::net::TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|error| WebSocketError::ConnectFailed(error.to_string()));
    }
    let parsed = url::Url::parse(proxy).map_err(|_| WebSocketError::InvalidProxy)?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "socks5" && scheme != "socks5h" {
        return Err(WebSocketError::ProxyUnsupported);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WebSocketError::InvalidProxy);
    }
    let proxy_host = parsed
        .host_str()
        .ok_or(WebSocketError::InvalidProxy)?
        .to_string();
    let proxy_port = parsed
        .port()
        .unwrap_or(if scheme == "http" { 80 } else { 1080 });
    match scheme {
        "http" => {
            let mut stream = tokio::net::TcpStream::connect((proxy_host.as_str(), proxy_port))
                .await
                .map_err(|error| {
                    WebSocketError::ProxyConnectFailed(error.to_string())
                })?;
            let authority = if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            };
            let request =
                format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
            stream
                .write_all(request.as_bytes())
                .await
                .map_err(|error| {
                    WebSocketError::ProxyConnectFailed(error.to_string())
                })?;
            let mut response = Vec::with_capacity(256);
            let mut byte = [0u8; 1];
            while !response.ends_with(b"\r\n\r\n") {
                if response.len() >= 8192 {
                    return Err(WebSocketError::ProxyConnectFailed(
                        "代理响应头过大".to_string(),
                    ));
                }
                if stream.read(&mut byte).await.map_err(|error| {
                    WebSocketError::ProxyConnectFailed(error.to_string())
                })? == 0
                {
                    return Err(WebSocketError::ProxyConnectFailed(
                        "代理在返回完整响应前关闭了连接".to_string(),
                    ));
                }
                response.push(byte[0]);
            }
            let status = std::str::from_utf8(&response)
                .ok()
                .and_then(|head| head.lines().next())
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|code| code.parse::<u16>().ok())
                .unwrap_or(0);
            if !(200..300).contains(&status) {
                return Err(WebSocketError::ProxyConnectFailed(format!(
                    "HTTP {status}"
                )));
            }
            Ok(stream)
        }
        _ => {
            let stream = tokio_socks::tcp::Socks5Stream::connect(
                (proxy_host.as_str(), proxy_port),
                (host.as_str(), port),
            )
            .await
            .map_err(|error| {
                WebSocketError::ProxyConnectFailed(error.to_string())
            })?;
            Ok(stream.into_inner())
        }
    }
}

/// 建立 WebSocket 连接并持续运行，直到关闭、出错或 `cancel` 置位。
///
/// `transport` 决定代理、TLS 校验、mTLS 与连接超时；该函数阻塞当前线程，
/// 调用方必须放到后台线程 / executor。
pub fn run_websocket_client(
    url: &str,
    headers: &[(String, String)],
    transport: &fluxdb_core::HttpTransportSettings,
    events: std::sync::mpsc::Sender<WebSocketEvent>,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<WebSocketCommand>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let scheme = url
        .split_once(':')
        .map(|(scheme, _)| scheme.to_ascii_lowercase())
        .unwrap_or_default();
    if scheme != "ws" && scheme != "wss" {
        let _ = events.send(WebSocketEvent::Error(WebSocketError::InvalidScheme));
        return;
    }
    if let Err(message) = validate_headers(headers) {
        let _ = events.send(WebSocketEvent::Error(message));
        return;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = events.send(WebSocketEvent::Error(WebSocketError::RuntimeStart(
                error.to_string(),
            )));
            return;
        }
    };
    runtime.block_on(async move {
        let mut request = match url.into_client_request() {
            Ok(request) => request,
            Err(_) => {
                let _ = events.send(WebSocketEvent::Error(WebSocketError::InvalidUrl));
                return;
            }
        };
        for (name, value) in headers {
            match (
                name.parse::<tokio_tungstenite::tungstenite::http::HeaderName>(),
                value.parse::<tokio_tungstenite::tungstenite::http::HeaderValue>(),
            ) {
                (Ok(name), Ok(value)) => {
                    request.headers_mut().append(name, value);
                }
                _ => {
                    let _ = events.send(WebSocketEvent::Error(WebSocketError::InvalidHeaderValue));
                    return;
                }
            }
        }
        let tls = match websocket_tls_config(transport) {
            Ok(tls) => tls,
            Err(error) => {
                let _ = events.send(WebSocketEvent::Error(error));
                return;
            }
        };
        let connect = tokio::time::timeout(
            websocket_connect_timeout(transport),
            async {
                let stream = websocket_open_stream(&request, transport).await?;
                let connector = Some(tokio_tungstenite::Connector::Rustls(
                    tls.clone(),
                ));
                tokio_tungstenite::client_async_tls_with_config(
                    request, stream, None, connector,
                )
                .await
                .map_err(|error| WebSocketError::ConnectFailed(error.to_string()))
            },
        )
        .await;
        let mut socket = match connect {
            Ok(Ok((socket, _response))) => socket,
            Ok(Err(error)) => {
                let _ = events.send(WebSocketEvent::Error(error));
                return;
            }
            Err(_) => {
                let _ = events.send(WebSocketEvent::Error(WebSocketError::ConnectTimeout));
                return;
            }
        };
        if events.send(WebSocketEvent::Connected).is_err() {
            return;
        }
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(WebSocketCommand::Text(text)) => {
                        if let Err(error) = socket.send(Message::text(text)).await {
                            let _ = events.send(WebSocketEvent::Error(WebSocketError::SendFailed(
                                error.to_string(),
                            )));
                            return;
                        }
                    }
                    Some(WebSocketCommand::Close) | None => {
                        let _ = socket.close(None).await;
                        let _ = events.send(WebSocketEvent::Closed(None));
                        return;
                    }
                },
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        let (bytes, truncated) = ws_truncate_bytes(text.as_bytes().to_vec());
                        let mut text = String::from_utf8_lossy(&bytes).into_owned();
                        if truncated {
                            text.push_str("\n…（消息已截断）");
                        }
                        if events.send(WebSocketEvent::Text(text)).is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        use base64::Engine as _;
                        let (bytes, truncated) = ws_truncate_bytes(bytes.to_vec());
                        let mut text = base64::engine::general_purpose::STANDARD.encode(bytes);
                        if truncated {
                            text.push_str("\n…（消息已截断）");
                        }
                        if events.send(WebSocketEvent::Binary(text)).is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let _ = events.send(WebSocketEvent::Closed(
                            frame.map(|frame| frame.reason.to_string()),
                        ));
                        return;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        let _ = events.send(WebSocketEvent::Error(WebSocketError::ConnectionLost(
                            error.to_string(),
                        )));
                        return;
                    }
                    None => {
                        let _ = events.send(WebSocketEvent::Closed(None));
                        return;
                    }
                },
                _ = tick.tick() => {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        let _ = socket.close(None).await;
                        let _ = events.send(WebSocketEvent::Closed(None));
                        return;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod websocket_tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    /// 最小握手 + 单条文本帧的测试服务；只验证客户端握手与收发路径。
    fn spawn_server() -> (String, std::sync::mpsc::Receiver<String>) {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut raw = Vec::new();
            let mut buf = [0u8; 2048];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut buf).expect("read handshake");
                if read == 0 {
                    return;
                }
                raw.extend_from_slice(&buf[..read]);
            }
            let request = String::from_utf8_lossy(&raw).to_string();
            let _ = tx.send(request.clone());
            // 按客户端随机 key 计算 Sec-WebSocket-Accept（RFC 6455 §4.2.2）。
            use base64::Engine as _;
            use sha1::{Digest as _, Sha1};
            let key = request
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| value.trim().to_string())
                })
                .expect("client key");
            let digest = Sha1::digest(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
            let accept = base64::engine::general_purpose::STANDARD.encode(digest);
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .expect("write handshake");
            // 发送一帧未掩码文本 "hi"（服务端帧不掩码）。
            stream.write_all(&[0x81, 0x02, b'h', b'i']).expect("write frame");
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        (format!("ws://{address}"), rx)
    }

    #[test]
    fn connects_receives_text_and_closes() {
        let (url, request_rx) = spawn_server();
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = std::thread::spawn(move || {
            run_websocket_client(
                &url,
                &[("X-Test".into(), "1".into())],
                &fluxdb_core::HttpTransportSettings::default(),
                event_tx,
                command_rx,
                cancel,
            );
        });
        let request = request_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("handshake request");
        assert!(request.starts_with("GET / HTTP/1.1"), "{request}");
        assert!(
            request.to_ascii_lowercase().contains("x-test: 1"),
            "自定义请求头未发送：{request}"
        );
        let first = event_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("event");
        assert!(matches!(first, WebSocketEvent::Connected));
        let second = event_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("event");
        match second {
            WebSocketEvent::Text(text) => assert_eq!(text, "hi"),
            _ => panic!("expected text frame"),
        }
        command_tx.send(WebSocketCommand::Close).expect("close command");
        thread.join().expect("client thread");
    }

    /// 最小 HTTP CONNECT 代理：接受一条隧道请求后双向转发字节。
    fn spawn_http_connect_proxy() -> String {
        use std::net::{TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind proxy");
        let address = listener.local_addr().expect("proxy addr");
        std::thread::spawn(move || {
            let (mut client, _) = listener.accept().expect("proxy accept");
            let mut raw = Vec::new();
            let mut buf = [0u8; 1024];
            while !raw.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = client.read(&mut buf).expect("read connect");
                if read == 0 {
                    return;
                }
                raw.extend_from_slice(&buf[..read]);
            }
            let head = String::from_utf8_lossy(&raw).to_string();
            let authority = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .expect("connect authority");
            let mut upstream = TcpStream::connect(authority).expect("connect upstream");
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .expect("proxy response");
            let mut client_read = client.try_clone().expect("clone client");
            let mut upstream_write = upstream.try_clone().expect("clone upstream");
            let forward = std::thread::spawn(move || {
                let _ = std::io::copy(&mut client_read, &mut upstream_write);
            });
            let _ = std::io::copy(&mut upstream, &mut client);
            let _ = forward.join();
        });
        format!("http://{address}")
    }

    #[test]
    fn connects_through_http_proxy() {
        let (url, _request_rx) = spawn_server();
        let proxy = spawn_http_connect_proxy();
        let transport = fluxdb_core::HttpTransportSettings {
            proxy_url: proxy,
            ..Default::default()
        };
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = std::thread::spawn(move || {
            run_websocket_client(&url, &[], &transport, event_tx, command_rx, cancel);
        });
        let first = event_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("event");
        assert!(matches!(first, WebSocketEvent::Connected));
        let second = event_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("event");
        match second {
            WebSocketEvent::Text(text) => assert_eq!(text, "hi"),
            _ => panic!("expected text frame through proxy"),
        }
        command_tx.send(WebSocketCommand::Close).expect("close command");
        thread.join().expect("client thread");
    }

    #[test]
    fn tls_config_requires_cert_and_key_pair() {
        let transport = fluxdb_core::HttpTransportSettings {
            client_cert_path: "/tmp/only-cert.pem".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            websocket_tls_config(&transport),
            Err(WebSocketError::TlsConfig(_))
        ));
        let transport = fluxdb_core::HttpTransportSettings {
            verify_tls: false,
            ..Default::default()
        };
        assert!(websocket_tls_config(&transport).is_ok());
    }

    #[test]
    fn rejects_unsupported_proxy_scheme() {
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let (_command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let transport = fluxdb_core::HttpTransportSettings {
            proxy_url: "https://127.0.0.1:1".to_string(),
            ..Default::default()
        };
        run_websocket_client(
            "ws://127.0.0.1:1",
            &[],
            &transport,
            event_tx,
            command_rx,
            cancel,
        );
        match event_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(WebSocketEvent::Error(WebSocketError::ProxyUnsupported)) => {}
            other => panic!("unexpected event: {}", match other {
                Ok(WebSocketEvent::Error(_)) => "other error",
                Ok(_) => "non-error event",
                Err(_) => "no event",
            }),
        }
    }
}
