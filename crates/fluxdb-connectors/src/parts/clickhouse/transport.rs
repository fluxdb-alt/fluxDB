// ClickHouse HTTP 传输：一次 POST 一条语句，结果统一按
// `TabSeparatedWithNamesAndTypes` 返回。
//
// 不走原生 TCP（9000/9440）：HTTP 是 Cloud 与托管实例的通用入口，且同步
// `ureq` 与 Connector 的阻塞契约一致。`USE` / `SET` 这类会话状态不保证跨请求
// 保留，因此每条语句都显式带上目标 database。

use std::io::Read as _;

/// 单次响应体上限。超过时明确报错，而不是无界读进内存。
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

/// ClickHouse 服务端异常码：认证失败。
const EXCEPTION_AUTHENTICATION_FAILED: u16 = 516;
/// ClickHouse 服务端异常码：权限不足。
const EXCEPTION_ACCESS_DENIED: u16 = 497;

pub(crate) struct ClickHouseClient {
    agent: ureq::Agent,
    /// 不含 database 参数的请求地址；每次请求按当前库拼接。
    base_url: String,
    database: Option<String>,
    username: String,
    password: String,
    /// SSH 隧道需与客户端同生命周期存活；Drop 时关闭本地转发。
    _tunnel: Option<SshTunnel>,
}

pub(crate) struct ClickHouseReply {
    pub body: String,
    pub written_rows: u64,
}

impl ClickHouseClient {
    pub(crate) fn connect(config: &ConnectionConfig) -> fluxdb_core::Result<Self> {
        let target = ClickHouseTarget::from_config(config)?;
        // SSH 隧道按原始主机/端口拨号；URL 仍保留原主机名，Host 头与 TLS SNI
        // 才与服务端证书一致（隧道只替换解析出的套接字地址）。
        let tunnel = if ssh_enabled(&config.options) {
            Some(clickhouse_open_ssh_tunnel(config, &target)?)
        } else {
            None
        };
        let mut config_builder = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_recv_body(Some(Duration::from_secs(300)));
        if target.scheme == "https" {
            config_builder = config_builder.tls_config(clickhouse_tls_config(config, target.verified)?);
        }
        let agent = match &tunnel {
            Some(tunnel) => ureq::Agent::with_parts(
                config_builder.build(),
                ureq::unversioned::transport::DefaultConnector::default(),
                ClickHouseTunnelResolver {
                    port: tunnel.local_port,
                },
            ),
            None => ureq::Agent::new_with_config(config_builder.build()),
        };
        Ok(Self {
            agent,
            base_url: target.base_url(),
            database: target.database,
            username: target.username,
            password: target.password,
            _tunnel: tunnel,
        })
    }

    /// 发送一条语句。`read_only` 为真时追加服务端 `readonly=2`，让非只读语句
    /// 由服务端拒绝（客户端护栏之外的纵深防线）。
    pub(crate) fn query(
        &self,
        statement: &str,
        read_only: bool,
    ) -> fluxdb_core::Result<ClickHouseReply> {
        self.query_on(statement, read_only, None)
    }

    /// 在指定库上下文执行；`database` 为 `None` 时回落到连接配置的默认库。
    pub(crate) fn query_on(
        &self,
        statement: &str,
        read_only: bool,
        database: Option<&str>,
    ) -> fluxdb_core::Result<ClickHouseReply> {
        self.query_on_with_session(statement, read_only, database, None, None)
    }

    /// 带 HTTP 会话与查询 ID 执行。
    ///
    /// `session_id` 让 `SET` / 临时表在同一编辑器标签内跨多次执行保留；
    /// `query_id` 出现在 `system.processes`，供服务器面板按 ID 终止查询。
    pub(crate) fn query_on_with_session(
        &self,
        statement: &str,
        read_only: bool,
        database: Option<&str>,
        session_id: Option<&str>,
        query_id: Option<&str>,
    ) -> fluxdb_core::Result<ClickHouseReply> {
        self.query_on_with_session_params(
            statement,
            read_only,
            database,
            session_id,
            query_id,
            &[],
        )
    }

    /// 带服务端查询参数执行（`{p1:Type}` 占位符 + `param_p1=value`）。
    pub(crate) fn query_on_with_session_params(
        &self,
        statement: &str,
        read_only: bool,
        database: Option<&str>,
        session_id: Option<&str>,
        query_id: Option<&str>,
        parameters: &[(String, String)],
    ) -> fluxdb_core::Result<ClickHouseReply> {
        self.query_with_context(
            statement,
            read_only,
            database,
            session_id,
            query_id,
            parameters,
            true,
        )
    }

    /// 不携带连接默认库的请求：`CREATE/DROP DATABASE` 与服务器级查询使用，
    /// 避免默认库刚好是操作目标（尤其是删除当前库）时被服务端提前解析失败。
    pub(crate) fn query_server(
        &self,
        statement: &str,
        read_only: bool,
    ) -> fluxdb_core::Result<ClickHouseReply> {
        self.query_with_context(statement, read_only, None, None, None, &[], false)
    }

    fn query_with_context(
        &self,
        statement: &str,
        read_only: bool,
        database: Option<&str>,
        session_id: Option<&str>,
        query_id: Option<&str>,
        parameters: &[(String, String)],
        use_default_database: bool,
    ) -> fluxdb_core::Result<ClickHouseReply> {
        let database = database
            .map(str::trim)
            .filter(|database| !database.is_empty())
            .or_else(|| use_default_database.then_some(self.database.as_deref()).flatten());
        let url = self.request_url(
            None,
            read_only,
            database,
            session_id,
            query_id,
            parameters,
        );
        self.send(&url, statement.as_bytes())
    }

    /// 把查询放在 URL、数据放在请求体里发送。
    ///
    /// 用于 `INSERT ... FORMAT RawBLOB/Values`：大字段正文作为请求体流式传输，
    /// SQL 本身保持很小，不触发服务端的查询文本长度限制。
    pub(crate) fn query_with_body(
        &self,
        statement: &str,
        database: Option<&str>,
        body: &mut dyn std::io::Read,
    ) -> fluxdb_core::Result<ClickHouseReply> {
        let database = database
            .map(str::trim)
            .filter(|database| !database.is_empty())
            .or(self.database.as_deref());
        let url = self.request_url(Some(statement), false, database, None, None, &[]);
        self.send(&url, ureq::SendBody::from_reader(body))
    }

    /// 执行查询并把响应体流式写入 `writer`；用于可能超过内存上限的导出。
    pub(crate) fn query_to_writer(
        &self,
        statement: &str,
        database: Option<&str>,
        writer: &mut dyn std::io::Write,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> fluxdb_core::Result<u64> {
        // 语句只走请求体：同时放进 URL 与服务端会把两段文本拼成一个查询。
        let database = database
            .map(str::trim)
            .filter(|database| !database.is_empty())
            .or(self.database.as_deref());
        let url = self.request_url(None, false, database, None, None, &[]);
        let mut response = self.execute(&url, statement.as_bytes())?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let exception_code = response
                .headers()
                .get("x-clickhouse-exception-code")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok());
            let body = response
                .body_mut()
                .with_config()
                .limit(MAX_RESPONSE_BYTES)
                .read_to_string()
                .unwrap_or_default();
            return Err(clickhouse_error(status, exception_code, &body));
        }
        let mut reader = response.into_body().into_reader();
        let mut buffer = [0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::new(ErrorKind::Cancelled, "备份已取消"));
            }
            let read = reader.read(&mut buffer).map_err(|error| {
                Error::new(
                    ErrorKind::Query,
                    format!("读取 ClickHouse 响应失败：{error}"),
                )
            })?;
            if read == 0 {
                break;
            }
            writer.write_all(&buffer[..read]).map_err(|error| {
                Error::new(
                    ErrorKind::Internal,
                    format!("写入备份文件失败：{error}"),
                )
            })?;
            written += read as u64;
        }
        Ok(written)
    }

    fn request_url(
        &self,
        query: Option<&str>,
        read_only: bool,
        database: Option<&str>,
        session_id: Option<&str>,
        query_id: Option<&str>,
        parameters: &[(String, String)],
    ) -> String {
        let mut url = self.base_url.clone();
        if let Some(database) = database {
            url.push_str("&database=");
            url.push_str(&percent_encode(database));
        }
        if read_only {
            url.push_str("&readonly=2");
        }
        if let Some(session_id) = session_id.map(str::trim).filter(|id| !id.is_empty()) {
            url.push_str("&session_id=");
            url.push_str(&percent_encode(session_id));
        }
        if let Some(query_id) = query_id.map(str::trim).filter(|id| !id.is_empty()) {
            url.push_str("&query_id=");
            url.push_str(&percent_encode(query_id));
        }
        if let Some(query) = query {
            url.push_str("&query=");
            url.push_str(&percent_encode(query));
        }
        // 服务端查询参数与 SQL 文本分离传输，值不参与 SQL 解析。
        for (name, value) in parameters {
            url.push_str("&param_");
            url.push_str(&percent_encode(name));
            url.push('=');
            url.push_str(&percent_encode(value));
        }
        url
    }

    fn send(
        &self,
        url: &str,
        body: impl ureq::AsSendBody,
    ) -> fluxdb_core::Result<ClickHouseReply> {
        let mut response = self.execute(url, body)?;
        let status = response.status().as_u16();
        let exception_code = response
            .headers()
            .get("x-clickhouse-exception-code")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok());
        let written_rows = response
            .headers()
            .get("x-clickhouse-summary")
            .and_then(|value| value.to_str().ok())
            .and_then(|summary| serde_json::from_str::<serde_json::Value>(summary).ok())
            .and_then(|summary| summary.get("written_rows")?.as_str()?.parse().ok())
            .unwrap_or(0);

        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_string()
            .map_err(|error| {
                Error::new(
                    ErrorKind::Query,
                    format!("读取 ClickHouse 响应失败：{error}"),
                )
            })?;

        if !(200..300).contains(&status) {
            return Err(clickhouse_error(status, exception_code, &body));
        }

        Ok(ClickHouseReply { body, written_rows })
    }

    fn execute(
        &self,
        url: &str,
        body: impl ureq::AsSendBody,
    ) -> fluxdb_core::Result<ureq::http::Response<ureq::Body>> {
        let mut request = self
            .agent
            .post(url)
            .header("Content-Type", "text/plain; charset=utf-8");
        if !self.username.is_empty() {
            request = request.header("X-ClickHouse-User", &self.username);
        }
        if !self.password.is_empty() {
            request = request.header("X-ClickHouse-Key", &self.password);
        }
        match request.send(body) {
            Ok(response) => Ok(response),
            Err(ureq::Error::Timeout(_)) => Err(Error::new(
                ErrorKind::Query,
                "ClickHouse 请求超时",
            )),
            Err(ureq::Error::ConnectionFailed) => Err(Error::new(
                ErrorKind::Connection,
                "无法连接 ClickHouse 服务",
            )),
            Err(error) => Err(Error::new(
                ErrorKind::Connection,
                format!("ClickHouse 传输失败：{error}"),
            )),
        }
    }
}

/// 已归一化的连接目标。
struct ClickHouseTarget {
    scheme: &'static str,
    /// HTTPS 是否校验证书链与主机名。`require`/`prefer` 只加密不校验。
    verified: bool,
    host: String,
    port: u16,
    database: Option<String>,
    username: String,
    password: String,
}

impl ClickHouseTarget {
    fn from_config(config: &ConnectionConfig) -> fluxdb_core::Result<Self> {
        let Endpoint::Tcp {
            host,
            port,
            database,
        } = &config.endpoint
        else {
            return Err(Error::new(
                ErrorKind::Connection,
                "ClickHouse 仅支持 TCP/HTTP 端点",
            ));
        };
        if host.trim().is_empty() {
            return Err(Error::new(ErrorKind::Connection, "ClickHouse 主机不能为空"));
        }

        let ssl_mode = config
            .options
            .get("ssl_mode")
            .map(|value| value.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let disabled = matches!(ssl_mode.as_str(), "disable" | "disabled" | "off" | "false");
        let tls = !disabled
            && (clickhouse_option_is_true(config.options.get("tls"))
                || matches!(
                    ssl_mode.as_str(),
                    "prefer"
                        | "require"
                        | "verify-ca"
                        | "verify-full"
                        | "verify_ca"
                        | "verify_identity"
                )
                || *port == 8443
                || *port == 9440);
        // 未显式指定模式时沿用历史行为：HTTPS 一律校验证书。
        let verified = !matches!(ssl_mode.as_str(), "prefer" | "require");
        let port = match *port {
            0 => {
                if tls {
                    8443
                } else {
                    8123
                }
            }
            port => port,
        };
        Ok(Self {
            scheme: if tls { "https" } else { "http" },
            verified,
            host: host.trim().to_string(),
            port,
            database: database
                .as_deref()
                .map(str::trim)
                .filter(|database| !database.is_empty())
                .map(str::to_string),
            username: config
                .options
                .get("username")
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "default".to_string()),
            password: config.options.get("password").cloned().unwrap_or_default(),
        })
    }

    fn base_url(&self) -> String {
        let host = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!(
            "{}://{}:{}/?default_format=TabSeparatedWithNamesAndTypes",
            self.scheme, host, self.port
        )
    }
}

fn clickhouse_option_is_true(value: Option<&String>) -> bool {
    value
        .map(|value| value.trim().to_ascii_lowercase())
        .is_some_and(|value| matches!(value.as_str(), "true" | "y" | "yes" | "1" | "on"))
}

/// 证书/私钥 PEM 文件上限：正常证书链远小于此，避免误读大文件进内存。
const MAX_TLS_FILE_BYTES: u64 = 1024 * 1024;

/// 按 `ssl_mode` 与扁平 TLS 选项构造 ureq 的 TLS 配置。
///
/// - `prefer` / `require`：只加密，不校验证书（与 libpq/MySQL 同名模式一致）。
/// - `verify-ca` / `verify-full`（含未显式指定模式的旧连接）：校验证书链；
///   ureq 无法单独关闭主机名校验，`verify-ca` 按更严格的 `verify-full` 执行。
/// - `tls_ca_ref`：CA PEM 文件路径；提供后只用该 CA，不回落到系统信任库。
/// - `tls_client_cert_ref` + `tls_client_key_ref`：双向 TLS，两者必须成对。
fn clickhouse_tls_config(
    config: &ConnectionConfig,
    verified: bool,
) -> fluxdb_core::Result<ureq::tls::TlsConfig> {
    let mut builder = ureq::tls::TlsConfig::builder();
    if !verified {
        // 只加密但客户端证书仍要发送：双向 TLS 与服务端证书校验是两件事。
        builder = builder.disable_verification(true);
    } else if let Some(ca_path) = clickhouse_option(config, "tls_ca_ref") {
        let certs = clickhouse_read_certificates(ca_path)?;
        if certs.is_empty() {
            return Err(Error::new(
                ErrorKind::Connection,
                format!("CA 证书文件 {ca_path} 中没有证书"),
            ));
        }
        builder = builder.root_certs(ureq::tls::RootCerts::new_with_certs(&certs));
    }
    match (
        clickhouse_option(config, "tls_client_cert_ref"),
        clickhouse_option(config, "tls_client_key_ref"),
    ) {
        (Some(cert_path), Some(key_path)) => {
            let certs = clickhouse_read_certificates(cert_path)?;
            let key = clickhouse_read_private_key(key_path)?;
            builder = builder.client_cert(Some(ureq::tls::ClientCert::new_with_certs(
                &certs, key,
            )));
        }
        (None, None) => {}
        _ => {
            return Err(Error::new(
                ErrorKind::Connection,
                "TLS 客户端证书与私钥需成对配置",
            ));
        }
    }
    Ok(builder.build())
}

fn clickhouse_option<'a>(config: &'a ConnectionConfig, key: &str) -> Option<&'a str> {
    config
        .options
        .get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

fn clickhouse_read_tls_file(path: &str) -> fluxdb_core::Result<Vec<u8>> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        Error::new(
            ErrorKind::Connection,
            format!("无法读取 TLS 文件 {path}: {error}"),
        )
    })?;
    if metadata.len() > MAX_TLS_FILE_BYTES {
        return Err(Error::new(
            ErrorKind::Connection,
            format!("TLS 文件 {path} 超过 {MAX_TLS_FILE_BYTES} 字节上限"),
        ));
    }
    std::fs::read(path).map_err(|error| {
        Error::new(
            ErrorKind::Connection,
            format!("无法读取 TLS 文件 {path}: {error}"),
        )
    })
}

fn clickhouse_read_certificates(
    path: &str,
) -> fluxdb_core::Result<Vec<ureq::tls::Certificate<'static>>> {
    let bytes = clickhouse_read_tls_file(path)?;
    let mut certificates = Vec::new();
    for item in ureq::tls::parse_pem(&bytes) {
        match item.map_err(|error| {
            Error::new(
                ErrorKind::Connection,
                format!("解析证书文件 {path} 失败: {error}"),
            )
        })? {
            ureq::tls::PemItem::Certificate(certificate) => certificates.push(certificate),
            ureq::tls::PemItem::PrivateKey(_) => {}
            _ => {}
        }
    }
    Ok(certificates)
}

fn clickhouse_read_private_key(path: &str) -> fluxdb_core::Result<ureq::tls::PrivateKey<'static>> {
    let bytes = clickhouse_read_tls_file(path)?;
    for item in ureq::tls::parse_pem(&bytes) {
        if let ureq::tls::PemItem::PrivateKey(key) = item.map_err(|error| {
            Error::new(
                ErrorKind::Connection,
                format!("解析私钥文件 {path} 失败: {error}"),
            )
        })? {
            return Ok(key);
        }
    }
    Err(Error::new(
        ErrorKind::Connection,
        format!("私钥文件 {path} 中没有私钥"),
    ))
}

fn clickhouse_open_ssh_tunnel(
    config: &ConnectionConfig,
    target: &ClickHouseTarget,
) -> fluxdb_core::Result<SshTunnel> {
    let Some(auth) = ssh_auth_from_options(&config.options, true) else {
        return Err(Error::new(
            ErrorKind::Connection,
            "SSH 隧道配置缺少认证参数",
        ));
    };
    let jump_host = config
        .options
        .get("ssh_host")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Connection, "请填写 SSH 跳板机主机"))?;
    let jump_port = config
        .options
        .get("ssh_port")
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(22);
    let options = SshTunnelOptions {
        connect_timeout_secs: config
            .options
            .get("ssh_connect_timeout_secs")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        keepalive_interval_secs: config
            .options
            .get("ssh_keepalive_interval_secs")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        host_key_policy: fluxdb_core::SshHostKeyPolicy::parse(
            config
                .options
                .get("ssh_host_key_policy")
                .map(String::as_str)
                .unwrap_or(""),
        ),
    };
    open_tunnel_with(
        (jump_host, jump_port),
        &auth,
        (&target.host, target.port),
        options,
    )
}

/// SSH 隧道下把任何请求地址解析到本地转发端口。
///
/// URL 仍使用数据库真实主机名，因此 Host 头、TLS SNI 与证书主机名校验
/// 都针对真实主机；只有实际拨号的套接字地址被替换。
struct ClickHouseTunnelResolver {
    port: u16,
}

impl std::fmt::Debug for ClickHouseTunnelResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClickHouseTunnelResolver")
    }
}

impl ureq::unversioned::resolver::Resolver for ClickHouseTunnelResolver {
    fn resolve(
        &self,
        _: &ureq::http::Uri,
        _: &ureq::config::Config,
        _: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let mut addresses =
            <Self as ureq::unversioned::resolver::Resolver>::empty(self);
        addresses.push(std::net::SocketAddr::from(([127, 0, 0, 1], self.port)));
        Ok(addresses)
    }
}

fn clickhouse_error(status: u16, exception_code: Option<u16>, body: &str) -> Error {
    let kind = match (status, exception_code) {
        (401 | 403, _) | (_, Some(EXCEPTION_AUTHENTICATION_FAILED)) => ErrorKind::Authentication,
        (_, Some(EXCEPTION_ACCESS_DENIED)) => ErrorKind::Permission,
        _ => ErrorKind::Query,
    };
    let message = body.trim();
    let message = if message.is_empty() {
        format!("ClickHouse 返回 HTTP {status}")
    } else {
        message.to_string()
    };
    Error::new(kind, message)
}

#[cfg(test)]
mod clickhouse_transport_tests {
    use super::*;

    #[test]
    fn percent_encodes_database_names() {
        assert_eq!(percent_encode("analytics"), "analytics");
        assert_eq!(percent_encode("a b/c"), "a%20b%2Fc");
    }
}
