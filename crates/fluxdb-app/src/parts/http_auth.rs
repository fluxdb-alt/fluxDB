// API 请求鉴权：把鉴权配置换算成实际发出的请求头 / 查询参数。
//
// 凭据只在本进程内存里流转：`HttpAuthConfig` 不派生 `Debug`，也不写日志、
// 不进入导出载荷。OAuth 2.0 取 token 与 Digest/NTLM 挑战应答需要联网，
// 只在发送线程里执行。

/// 鉴权类型；顺序与 Postman 的 Auth Type 下拉一致。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HttpAuthKind {
    /// 继承父级（集合）鉴权；当前没有父级配置时等同无鉴权。
    Inherit,
    #[default]
    None,
    Basic,
    Bearer,
    JwtBearer,
    Digest,
    OAuth1,
    OAuth2,
    Hawk,
    AwsSignature,
    Ntlm,
    ApiKey,
    AkamaiEdgeGrid,
    Asap,
}

impl HttpAuthKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::None => "none",
            Self::Basic => "basic",
            Self::Bearer => "bearer",
            Self::JwtBearer => "jwt_bearer",
            Self::Digest => "digest",
            Self::OAuth1 => "oauth1",
            Self::OAuth2 => "oauth2",
            Self::Hawk => "hawk",
            Self::AwsSignature => "aws_signature",
            Self::Ntlm => "ntlm",
            Self::ApiKey => "api_key",
            Self::AkamaiEdgeGrid => "akamai_edgegrid",
            Self::Asap => "asap",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value {
            "inherit" => Self::Inherit,
            "basic" => Self::Basic,
            "bearer" => Self::Bearer,
            "jwt_bearer" => Self::JwtBearer,
            "digest" => Self::Digest,
            "oauth1" => Self::OAuth1,
            "oauth2" => Self::OAuth2,
            "hawk" => Self::Hawk,
            "aws_signature" => Self::AwsSignature,
            "ntlm" => Self::Ntlm,
            "api_key" => Self::ApiKey,
            "akamai_edgegrid" => Self::AkamaiEdgeGrid,
            "asap" => Self::Asap,
            _ => Self::None,
        }
    }
}

/// 鉴权配置：类型 + 该类型的表单字段（键见 [`http_auth_keys`]）。
#[derive(Clone, Default, Eq, PartialEq)]
pub struct HttpAuthConfig {
    pub kind: HttpAuthKind,
    pub fields: BTreeMap<String, String>,
}

impl HttpAuthConfig {
    pub fn new(kind: HttpAuthKind) -> Self {
        Self {
            kind,
            fields: BTreeMap::new(),
        }
    }

    pub fn get(&self, key: &str) -> &str {
        self.fields.get(key).map(String::as_str).unwrap_or("")
    }

    /// 取字段值；空串回退到默认值。
    pub fn get_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        let value = self.get(key);
        if value.trim().is_empty() { default } else { value }
    }
}

// 手写 Debug：只打印类型，绝不带出字段值（可能是密码 / 令牌 / 私钥）。
impl fmt::Debug for HttpAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpAuthConfig")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// 鉴权表单字段的稳定键。
pub mod http_auth_keys {
    pub const USERNAME: &str = "username";
    pub const PASSWORD: &str = "password";
    pub const TOKEN: &str = "token";
    pub const KEY_NAME: &str = "key_name";
    pub const KEY_VALUE: &str = "key_value";
    pub const ADD_TO: &str = "add_to";
    pub const ALGORITHM: &str = "algorithm";
    pub const SECRET: &str = "secret";
    pub const PRIVATE_KEY: &str = "private_key";
    pub const PAYLOAD: &str = "payload";
    pub const PREFIX: &str = "prefix";
    pub const REALM: &str = "realm";
    pub const CONSUMER_KEY: &str = "consumer_key";
    pub const CONSUMER_SECRET: &str = "consumer_secret";
    pub const TOKEN_SECRET: &str = "token_secret";
    pub const SIGNATURE_METHOD: &str = "signature_method";
    pub const GRANT_TYPE: &str = "grant_type";
    pub const TOKEN_URL: &str = "token_url";
    pub const CLIENT_ID: &str = "client_id";
    pub const CLIENT_SECRET: &str = "client_secret";
    pub const SCOPE: &str = "scope";
    pub const CODE: &str = "code";
    pub const REDIRECT_URI: &str = "redirect_uri";
    pub const AUTHORIZATION_URL: &str = "authorization_url";
    /// `body`（默认）或 `basic`：客户端凭据放在表单还是 Basic 认证头。
    pub const TOKEN_AUTH: &str = "token_auth";
    /// `false` 关闭 PKCE；默认开启。
    pub const PKCE: &str = "pkce";
    pub const AUTH_ID: &str = "auth_id";
    pub const AUTH_KEY: &str = "auth_key";
    pub const USER: &str = "user";
    pub const NONCE: &str = "nonce";
    pub const TIMESTAMP: &str = "timestamp";
    pub const EXTRA_DATA: &str = "extra_data";
    pub const ACCESS_KEY: &str = "access_key";
    pub const SECRET_KEY: &str = "secret_key";
    pub const REGION: &str = "region";
    pub const SERVICE: &str = "service";
    pub const SESSION_TOKEN: &str = "session_token";
    pub const DOMAIN: &str = "domain";
    pub const WORKSTATION: &str = "workstation";
    pub const ACCESS_TOKEN: &str = "access_token";
    pub const CLIENT_TOKEN: &str = "client_token";
    pub const ISSUER: &str = "issuer";
    pub const AUDIENCE: &str = "audience";
    pub const KEY_ID: &str = "key_id";
}

/// 一种鉴权类型的表单字段描述；UI 直接按表渲染，避免每类各写一套布局。
#[derive(Clone, Copy)]
pub struct HttpAuthFieldSpec {
    pub key: &'static str,
    /// i18n 键。
    pub label: &'static str,
    pub default: &'static str,
    pub secret: bool,
    pub multiline: bool,
}

const NO_FIELDS: &[HttpAuthFieldSpec] = &[];

const BASIC_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::USERNAME,
        label: "app.http.auth.username",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PASSWORD,
        label: "app.http.auth.password",
        default: "",
        secret: true,
        multiline: false,
    },
];

const BEARER_FIELDS: &[HttpAuthFieldSpec] = &[HttpAuthFieldSpec {
    key: http_auth_keys::TOKEN,
    label: "app.http.auth.token",
    default: "",
    secret: true,
    multiline: false,
}];

const JWT_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::ALGORITHM,
        label: "app.http.auth.algorithm",
        default: "HS256",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::SECRET,
        label: "app.http.auth.jwt_secret",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PRIVATE_KEY,
        label: "app.http.auth.private_key",
        default: "",
        secret: true,
        multiline: true,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PAYLOAD,
        label: "app.http.auth.jwt_payload",
        default: "{\n  \"sub\": \"user\"\n}",
        secret: false,
        multiline: true,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PREFIX,
        label: "app.http.auth.jwt_prefix",
        default: "Bearer",
        secret: false,
        multiline: false,
    },
];

const DIGEST_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::USERNAME,
        label: "app.http.auth.username",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PASSWORD,
        label: "app.http.auth.password",
        default: "",
        secret: true,
        multiline: false,
    },
];

const OAUTH1_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::CONSUMER_KEY,
        label: "app.http.auth.consumer_key",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::CONSUMER_SECRET,
        label: "app.http.auth.consumer_secret",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::TOKEN,
        label: "app.http.auth.oauth_token",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::TOKEN_SECRET,
        label: "app.http.auth.token_secret",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::SIGNATURE_METHOD,
        label: "app.http.auth.signature_method",
        default: "HMAC-SHA1",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::REALM,
        label: "app.http.auth.realm",
        default: "",
        secret: false,
        multiline: false,
    },
];

const OAUTH2_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::GRANT_TYPE,
        label: "app.http.auth.grant_type",
        default: "client_credentials",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::AUTHORIZATION_URL,
        label: "app.http.auth.authorization_url",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::TOKEN_URL,
        label: "app.http.auth.token_url",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::CLIENT_ID,
        label: "app.http.auth.client_id",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::CLIENT_SECRET,
        label: "app.http.auth.client_secret",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::SCOPE,
        label: "app.http.auth.scope",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::USERNAME,
        label: "app.http.auth.username",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PASSWORD,
        label: "app.http.auth.password",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::TOKEN_AUTH,
        label: "app.http.auth.token_auth",
        default: "body",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PKCE,
        label: "app.http.auth.pkce",
        default: "true",
        secret: false,
        multiline: false,
    },
];

/// OAuth 2.0 表单按授权类型展示字段；隐藏与当前流程无关的凭据输入。
pub fn http_auth_oauth2_field_visible(grant: &str, key: &str) -> bool {
    let grant = match grant.trim() {
        "" => "client_credentials",
        value => value,
    };
    match key {
        http_auth_keys::GRANT_TYPE
        | http_auth_keys::TOKEN_URL
        | http_auth_keys::CLIENT_ID
        | http_auth_keys::CLIENT_SECRET
        | http_auth_keys::SCOPE
        | http_auth_keys::TOKEN_AUTH => true,
        http_auth_keys::AUTHORIZATION_URL | http_auth_keys::PKCE => {
            grant == "authorization_code"
        }
        http_auth_keys::USERNAME | http_auth_keys::PASSWORD => grant == "password",
        _ => false,
    }
}

const HAWK_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::AUTH_ID,
        label: "app.http.auth.auth_id",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::AUTH_KEY,
        label: "app.http.auth.auth_key",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::ALGORITHM,
        label: "app.http.auth.algorithm",
        default: "sha256",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::USER,
        label: "app.http.auth.user",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::NONCE,
        label: "app.http.auth.nonce",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::TIMESTAMP,
        label: "app.http.auth.timestamp",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::EXTRA_DATA,
        label: "app.http.auth.extra_data",
        default: "",
        secret: false,
        multiline: false,
    },
];

const AWS_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::ACCESS_KEY,
        label: "app.http.auth.access_key",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::SECRET_KEY,
        label: "app.http.auth.secret_key",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::REGION,
        label: "app.http.auth.region",
        default: "us-east-1",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::SERVICE,
        label: "app.http.auth.service",
        default: "execute-api",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::SESSION_TOKEN,
        label: "app.http.auth.session_token",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::ADD_TO,
        label: "app.http.auth.add_to",
        default: "header",
        secret: false,
        multiline: false,
    },
];

const NTLM_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::USERNAME,
        label: "app.http.auth.username",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PASSWORD,
        label: "app.http.auth.password",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::DOMAIN,
        label: "app.http.auth.domain",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::WORKSTATION,
        label: "app.http.auth.workstation",
        default: "",
        secret: false,
        multiline: false,
    },
];

const API_KEY_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::KEY_NAME,
        label: "app.http.auth.key_name",
        default: "X-API-Key",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::KEY_VALUE,
        label: "app.http.auth.key_value",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::ADD_TO,
        label: "app.http.auth.add_to",
        default: "header",
        secret: false,
        multiline: false,
    },
];

const AKAMAI_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::ACCESS_TOKEN,
        label: "app.http.auth.akamai_access_token",
        default: "",
        secret: true,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::CLIENT_TOKEN,
        label: "app.http.auth.akamai_client_token",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::CLIENT_SECRET,
        label: "app.http.auth.akamai_client_secret",
        default: "",
        secret: true,
        multiline: false,
    },
];

const ASAP_FIELDS: &[HttpAuthFieldSpec] = &[
    HttpAuthFieldSpec {
        key: http_auth_keys::ISSUER,
        label: "app.http.auth.issuer",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::AUDIENCE,
        label: "app.http.auth.audience",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::KEY_ID,
        label: "app.http.auth.key_id",
        default: "",
        secret: false,
        multiline: false,
    },
    HttpAuthFieldSpec {
        key: http_auth_keys::PRIVATE_KEY,
        label: "app.http.auth.private_key",
        default: "",
        secret: true,
        multiline: true,
    },
];

pub fn http_auth_field_specs(kind: HttpAuthKind) -> &'static [HttpAuthFieldSpec] {
    match kind {
        HttpAuthKind::Inherit | HttpAuthKind::None => NO_FIELDS,
        HttpAuthKind::Basic => BASIC_FIELDS,
        HttpAuthKind::Bearer => BEARER_FIELDS,
        HttpAuthKind::JwtBearer => JWT_FIELDS,
        HttpAuthKind::Digest => DIGEST_FIELDS,
        HttpAuthKind::OAuth1 => OAUTH1_FIELDS,
        HttpAuthKind::OAuth2 => OAUTH2_FIELDS,
        HttpAuthKind::Hawk => HAWK_FIELDS,
        HttpAuthKind::AwsSignature => AWS_FIELDS,
        HttpAuthKind::Ntlm => NTLM_FIELDS,
        HttpAuthKind::ApiKey => API_KEY_FIELDS,
        HttpAuthKind::AkamaiEdgeGrid => AKAMAI_FIELDS,
        HttpAuthKind::Asap => ASAP_FIELDS,
    }
}

pub fn http_auth_help_key(kind: HttpAuthKind) -> &'static str {
    match kind {
        HttpAuthKind::Inherit => "app.http.auth.help_inherit",
        HttpAuthKind::None => "app.http.auth.help_none",
        HttpAuthKind::Basic => "app.http.auth.help_basic",
        HttpAuthKind::Bearer => "app.http.auth.help_bearer",
        HttpAuthKind::JwtBearer => "app.http.auth.help_jwt",
        HttpAuthKind::Digest => "app.http.auth.help_digest",
        HttpAuthKind::OAuth1 => "app.http.auth.help_oauth1",
        HttpAuthKind::OAuth2 => "app.http.auth.help_oauth2",
        HttpAuthKind::Hawk => "app.http.auth.help_hawk",
        HttpAuthKind::AwsSignature => "app.http.auth.help_aws",
        HttpAuthKind::Ntlm => "app.http.auth.help_ntlm",
        HttpAuthKind::ApiKey => "app.http.auth.help_api_key",
        HttpAuthKind::AkamaiEdgeGrid => "app.http.auth.help_akamai",
        HttpAuthKind::Asap => "app.http.auth.help_asap",
    }
}

/// 下拉里的顺序与显示名（i18n 键）。
pub fn http_auth_kinds() -> &'static [(HttpAuthKind, &'static str)] {
    &[
        (HttpAuthKind::Inherit, "app.http.auth.inherit"),
        (HttpAuthKind::None, "app.http.auth.none"),
        (HttpAuthKind::Basic, "app.http.auth.basic"),
        (HttpAuthKind::Bearer, "app.http.auth.bearer"),
        (HttpAuthKind::JwtBearer, "app.http.auth.jwt_bearer"),
        (HttpAuthKind::Digest, "app.http.auth.digest"),
        (HttpAuthKind::OAuth1, "app.http.auth.oauth1"),
        (HttpAuthKind::OAuth2, "app.http.auth.oauth2"),
        (HttpAuthKind::Hawk, "app.http.auth.hawk"),
        (HttpAuthKind::AwsSignature, "app.http.auth.aws"),
        (HttpAuthKind::Ntlm, "app.http.auth.ntlm"),
        (HttpAuthKind::ApiKey, "app.http.auth.api_key"),
        (
            HttpAuthKind::AkamaiEdgeGrid,
            "app.http.auth.akamai",
        ),
        (HttpAuthKind::Asap, "app.http.auth.asap"),
    ]
}

// ---- 通用工具（签名模块共用） ----

pub(crate) fn http_auth_b64(bytes: &[u8]) -> String {
    use base64::prelude::BASE64_STANDARD;
    use base64::Engine as _;
    BASE64_STANDARD.encode(bytes)
}

pub(crate) fn http_auth_b64url(bytes: &[u8]) -> String {
    use base64::prelude::BASE64_URL_SAFE_NO_PAD;
    use base64::Engine as _;
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
pub(crate) fn http_auth_b64url_decode(value: &str) -> Result<Vec<u8>, String> {
    use base64::prelude::BASE64_URL_SAFE_NO_PAD;
    use base64::Engine as _;
    BASE64_URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| "鉴权数据不是合法的 Base64URL".to_string())
}

/// RFC 3986 百分号编码（保留 `A-Z a-z 0-9 - . _ ~`）。
pub(crate) fn http_auth_percent(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 替换（或追加）一条请求头；同名行大小写不敏感地先删掉。
pub(crate) fn http_auth_set_header(headers: &str, name: &str, value: &str) -> String {
    let mut lines = headers
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start().trim_start_matches('#').trim_start();
            match trimmed.split_once(':') {
                Some((existing, _)) => !existing.trim().eq_ignore_ascii_case(name),
                None => true,
            }
        })
        .map(str::to_string)
        .collect::<Vec<_>>();
    lines.push(format!("{name}: {value}"));
    lines.join("\n")
}

/// 给 URL 追加一个查询参数（已有查询串保留）。
pub(crate) fn http_auth_append_query(url: &str, name: &str, value: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    parsed.query_pairs_mut().append_pair(name, value);
    parsed.to_string()
}

/// 当前 UTC 时间：unix 秒 + `YYYYMMDDTHHMMSSZ` + `YYYYMMDD`。
pub(crate) fn http_auth_now_utc() -> (i64, String, String) {
    let now = time::OffsetDateTime::now_utc();
    let stamp = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let date = format!(
        "{:04}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    );
    (now.unix_timestamp(), stamp, date)
}

/// 请求里的 method / URL / 请求头 / 正文，供签名使用。
pub(crate) struct HttpAuthRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a str,
    pub body: &'a [u8],
}

/// 把配置换算成实际发送内容。返回 `None` 表示没有可预先计算的鉴权头
/// （Digest 等需要先收 401 挑战）。
pub(crate) fn http_auth_apply(
    config: &HttpAuthConfig,
    request: &HttpAuthRequest<'_>,
    transport: &fluxdb_core::HttpTransportSettings,
) -> Result<Option<(String, String)>, String> {
    use http_auth_keys as keys;
    let fields = &config.fields;
    let with_authorization = |value: String| {
        Ok(Some((
            request.url.to_string(),
            http_auth_set_header(request.headers, "Authorization", &value),
        )))
    };
    match config.kind {
        HttpAuthKind::Inherit | HttpAuthKind::None | HttpAuthKind::Digest => Ok(None),
        HttpAuthKind::Basic => {
            let credentials = format!(
                "{}:{}",
                config.get(keys::USERNAME),
                config.get(keys::PASSWORD)
            );
            with_authorization(format!("Basic {}", http_auth_b64(credentials.as_bytes())))
        }
        HttpAuthKind::Bearer => with_authorization(format!(
            "Bearer {}",
            config.get(keys::TOKEN).trim()
        )),
        HttpAuthKind::ApiKey => {
            let name = config.get_or(keys::KEY_NAME, "X-API-Key").trim().to_string();
            let value = config.get(keys::KEY_VALUE).to_string();
            if name.is_empty() {
                return Err("API Key 的键名不能为空".to_string());
            }
            if config.get_or(keys::ADD_TO, "header").eq_ignore_ascii_case("query") {
                Ok(Some((
                    http_auth_append_query(request.url, &name, &value),
                    request.headers.to_string(),
                )))
            } else {
                Ok(Some((
                    request.url.to_string(),
                    http_auth_set_header(request.headers, &name, &value),
                )))
            }
        }
        HttpAuthKind::JwtBearer => {
            let token = http_auth_jwt_bearer(fields)?;
            let prefix = config.get_or(keys::PREFIX, "Bearer").trim().to_string();
            if prefix.is_empty() {
                with_authorization(token)
            } else {
                with_authorization(format!("{prefix} {token}"))
            }
        }
        HttpAuthKind::Asap => {
            let token = http_auth_asap_token(fields)?;
            with_authorization(format!("Bearer {token}"))
        }
        HttpAuthKind::OAuth1 => {
            let header = http_auth_oauth1_authorization(fields, request.method, request.url)?;
            with_authorization(header)
        }
        HttpAuthKind::OAuth2 => {
            let token = http_auth_oauth2_access_token(fields, transport)?;
            with_authorization(format!("Bearer {token}"))
        }
        HttpAuthKind::Hawk => {
            let header = http_auth_hawk_authorization(fields, request)?;
            with_authorization(header)
        }
        HttpAuthKind::AwsSignature => {
            let (url, headers) = http_auth_aws_sign(fields, request)?;
            Ok(Some((url, headers)))
        }
        HttpAuthKind::AkamaiEdgeGrid => {
            let header = http_auth_akamai_authorization(fields, request)?;
            with_authorization(header)
        }
        HttpAuthKind::Ntlm => {
            let header = http_auth_ntlm_type1(fields);
            with_authorization(format!("NTLM {header}"))
        }
    }
}

/// 收到 401 挑战后计算应答头；非挑战类型返回 `None`。
pub(crate) fn http_auth_challenge_response(
    config: &HttpAuthConfig,
    request: &HttpAuthRequest<'_>,
    challenge: &str,
) -> Result<Option<String>, String> {
    match config.kind {
        HttpAuthKind::Digest if challenge.trim_start().to_ascii_lowercase().starts_with("digest") => {
            http_auth_digest_response(&config.fields, request, challenge).map(Some)
        }
        HttpAuthKind::Ntlm if challenge.trim_start().to_ascii_lowercase().starts_with("ntlm") => {
            http_auth_ntlm_type3(&config.fields, challenge).map(|value| Some(format!("NTLM {value}")))
        }
        _ => Ok(None),
    }
}

include!("http_auth_jwt.rs");
include!("http_auth_oauth1.rs");
include!("http_auth_aws.rs");
include!("http_auth_hawk.rs");
include!("http_auth_akamai.rs");
include!("http_auth_digest.rs");
include!("http_auth_ntlm.rs");
include!("http_auth_oauth2.rs");
