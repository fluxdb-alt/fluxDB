// AWS Signature Version 4 签名。

pub(crate) fn http_auth_aws_sign(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
) -> Result<(String, String), String> {
    let (_, amzdate, date) = http_auth_now_utc();
    aws_sign_with_date(fields, request, &amzdate, &date)
}

fn http_auth_aws_field<'a>(
    fields: &'a std::collections::BTreeMap<String, String>,
    key: &str,
    default: &'a str,
) -> &'a str {
    match fields.get(key) {
        Some(value) if !value.trim().is_empty() => value.as_str(),
        _ => default,
    }
}

fn http_auth_aws_sha256(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).to_vec()
}

fn http_auth_aws_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn http_auth_aws_hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC 支持任意长度密钥");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn http_auth_aws_signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    let k_date = http_auth_aws_hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k_region = http_auth_aws_hmac(&k_date, region.as_bytes());
    let k_service = http_auth_aws_hmac(&k_region, service.as_bytes());
    http_auth_aws_hmac(&k_service, b"aws4_request")
}

/// 规范 URI：对 path 的每个字符做 RFC3986 编码，保留 `/`。
fn http_auth_aws_canonical_uri(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    path.split('/')
        .map(http_auth_percent)
        .collect::<Vec<_>>()
        .join("/")
}

/// 规范查询串：编码后按 key/value 排序，`k=v` 用 `&` 连接。
fn http_auth_aws_canonical_query(pairs: &[(String, String)]) -> String {
    let mut encoded = pairs
        .iter()
        .map(|(key, value)| (http_auth_percent(key), http_auth_percent(value)))
        .collect::<Vec<_>>();
    encoded.sort();
    encoded
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// 规范头值：去首尾空白并压缩连续空白。
fn http_auth_aws_canonical_value(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 组装规范头与 SignedHeaders（含 host、x-amz-date，可选 session token）。
fn http_auth_aws_canonical_headers(
    request: &HttpAuthRequest<'_>,
    host: &str,
    amzdate: &str,
    session_token: Option<&str>,
) -> (String, String) {
    let mut headers: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for line in request.headers.lines() {
        let trimmed = line.trim_start().trim_start_matches('#').trim_start();
        let Some((name, value)) = trimmed.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty()
            || name == "host"
            || name == "authorization"
            || name == "x-amz-date"
            || name == "x-amz-security-token"
        {
            continue;
        }
        headers
            .entry(name)
            .or_default()
            .push(http_auth_aws_canonical_value(value));
    }
    headers
        .entry("host".to_string())
        .or_default()
        .push(host.to_string());
    headers
        .entry("x-amz-date".to_string())
        .or_default()
        .push(amzdate.to_string());
    if let Some(token) = session_token {
        headers
            .entry("x-amz-security-token".to_string())
            .or_default()
            .push(token.to_string());
    }
    let mut canonical = String::new();
    let mut signed = Vec::with_capacity(headers.len());
    for (name, values) in &headers {
        canonical.push_str(name);
        canonical.push(':');
        canonical.push_str(&values.join(","));
        canonical.push('\n');
        signed.push(name.clone());
    }
    (canonical, signed.join(";"))
}

fn aws_sign_with_date(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
    amzdate: &str,
    date: &str,
) -> Result<(String, String), String> {
    use http_auth_keys as keys;
    let access_key = http_auth_aws_field(fields, keys::ACCESS_KEY, "")
        .trim()
        .to_string();
    let secret_key = http_auth_aws_field(fields, keys::SECRET_KEY, "").to_string();
    if access_key.is_empty() || secret_key.is_empty() {
        return Err("AWS 签名需要 Access Key 与 Secret Key".to_string());
    }
    let region = http_auth_aws_field(fields, keys::REGION, "us-east-1")
        .trim()
        .to_string();
    let service = http_auth_aws_field(fields, keys::SERVICE, "execute-api")
        .trim()
        .to_string();
    let session_token = fields
        .get(keys::SESSION_TOKEN)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let add_to_query = http_auth_aws_field(fields, keys::ADD_TO, "header")
        .trim()
        .eq_ignore_ascii_case("query");

    let method = request.method.to_ascii_uppercase();
    let parsed = url::Url::parse(request.url).map_err(|_| "AWS 签名需要合法的 URL".to_string())?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "AWS 签名需要 URL 含主机名".to_string())?
        .to_string();
    let host_header = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    let canonical_uri = http_auth_aws_canonical_uri(parsed.path());
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let credential = format!("{access_key}/{scope}");
    let query_pairs = parsed
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();

    let (canonical_query, canonical_headers, signed_headers, payload_hash) = if add_to_query {
        let signed_headers = "host".to_string();
        let mut pairs = query_pairs;
        pairs.push((
            "X-Amz-Algorithm".to_string(),
            "AWS4-HMAC-SHA256".to_string(),
        ));
        pairs.push(("X-Amz-Credential".to_string(), credential.clone()));
        pairs.push(("X-Amz-Date".to_string(), amzdate.to_string()));
        pairs.push(("X-Amz-Expires".to_string(), "3600".to_string()));
        pairs.push(("X-Amz-SignedHeaders".to_string(), signed_headers.clone()));
        if let Some(token) = &session_token {
            pairs.push(("X-Amz-Security-Token".to_string(), token.clone()));
        }
        (
            http_auth_aws_canonical_query(&pairs),
            format!("host:{host_header}\n"),
            signed_headers,
            "UNSIGNED-PAYLOAD".to_string(),
        )
    } else {
        let (canonical_headers, signed_headers) = http_auth_aws_canonical_headers(
            request,
            &host_header,
            amzdate,
            session_token.as_deref(),
        );
        (
            http_auth_aws_canonical_query(&query_pairs),
            canonical_headers,
            signed_headers,
            http_auth_aws_hex(&http_auth_aws_sha256(request.body.as_bytes())),
        )
    };

    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amzdate}\n{scope}\n{}",
        http_auth_aws_hex(&http_auth_aws_sha256(canonical_request.as_bytes()))
    );
    let signing_key = http_auth_aws_signing_key(&secret_key, date, &region, &service);
    let signature = http_auth_aws_hex(&http_auth_aws_hmac(&signing_key, string_to_sign.as_bytes()));

    if add_to_query {
        let mut url = request.url.to_string();
        url = http_auth_append_query(&url, "X-Amz-Algorithm", "AWS4-HMAC-SHA256");
        url = http_auth_append_query(&url, "X-Amz-Credential", &credential);
        url = http_auth_append_query(&url, "X-Amz-Date", amzdate);
        url = http_auth_append_query(&url, "X-Amz-Expires", "3600");
        url = http_auth_append_query(&url, "X-Amz-SignedHeaders", "host");
        if let Some(token) = &session_token {
            url = http_auth_append_query(&url, "X-Amz-Security-Token", token);
        }
        url = http_auth_append_query(&url, "X-Amz-Signature", &signature);
        Ok((url, request.headers.to_string()))
    } else {
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={credential}, SignedHeaders={signed_headers}, Signature={signature}"
        );
        let mut headers = http_auth_set_header(request.headers, "X-Amz-Date", amzdate);
        if let Some(token) = &session_token {
            headers = http_auth_set_header(&headers, "X-Amz-Security-Token", token);
        }
        headers = http_auth_set_header(&headers, "Authorization", &authorization);
        Ok((request.url.to_string(), headers))
    }
}

#[cfg(test)]
mod http_auth_aws_tests {
    use super::*;

    #[test]
    fn aws_matches_official_list_users_vector() {
        let fields = std::collections::BTreeMap::from([
            (
                http_auth_keys::ACCESS_KEY.to_string(),
                "AKIDEXAMPLE".to_string(),
            ),
            (
                http_auth_keys::SECRET_KEY.to_string(),
                "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_string(),
            ),
            (http_auth_keys::REGION.to_string(), "us-east-1".to_string()),
            (http_auth_keys::SERVICE.to_string(), "iam".to_string()),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "https://iam.amazonaws.com/?Action=ListUsers&Version=2010-05-08",
            headers: "Content-Type: application/x-www-form-urlencoded; charset=utf-8",
            body: "",
        };
        let (url, headers) =
            aws_sign_with_date(&fields, &request, "20150830T123600Z", "20150830").unwrap();
        assert_eq!(url, request.url);
        assert!(headers.contains(
            "Signature=5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        ));
        assert!(headers.contains("SignedHeaders=content-type;host;x-amz-date"));
    }

    #[test]
    fn aws_query_mode_signs_and_appends() {
        let fields = std::collections::BTreeMap::from([
            (http_auth_keys::ACCESS_KEY.to_string(), "AK".to_string()),
            (http_auth_keys::SECRET_KEY.to_string(), "SK".to_string()),
            (http_auth_keys::ADD_TO.to_string(), "query".to_string()),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "https://example.com/items?x=1",
            headers: "",
            body: "",
        };
        let (url, _) =
            aws_sign_with_date(&fields, &request, "20240101T000000Z", "20240101").unwrap();
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(url.contains("X-Amz-SignedHeaders=host"));
        assert!(url.contains("X-Amz-Signature="));
    }
}
