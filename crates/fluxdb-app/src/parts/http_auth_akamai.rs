// Akamai EdgeGrid 签名。

pub(crate) fn http_auth_akamai_authorization(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
) -> Result<String, String> {
    let now = time::OffsetDateTime::now_utc();
    let timestamp = format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}+0000",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let nonce = format!("{:x}", now.unix_timestamp_nanos());
    http_auth_akamai_authorization_at(fields, request, &timestamp, &nonce)
}

fn http_auth_akamai_sha256(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).to_vec()
}

fn http_auth_akamai_hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC 支持任意长度密钥");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn http_auth_akamai_authorization_at(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
    timestamp: &str,
    nonce: &str,
) -> Result<String, String> {
    use http_auth_keys as keys;
    let client_token = fields
        .get(keys::CLIENT_TOKEN)
        .map(|value| value.trim())
        .unwrap_or("");
    let access_token = fields
        .get(keys::ACCESS_TOKEN)
        .map(|value| value.trim())
        .unwrap_or("");
    let client_secret = fields
        .get(keys::CLIENT_SECRET)
        .map(String::as_str)
        .unwrap_or("");
    if client_token.is_empty() || access_token.is_empty() || client_secret.is_empty() {
        return Err("Akamai EdgeGrid 需要 Client Token、Access Token 与 Client Secret".to_string());
    }

    let parsed =
        url::Url::parse(request.url).map_err(|_| "Akamai 签名需要合法的 URL".to_string())?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| "Akamai 签名需要 URL 含主机名".to_string())?;
    let host_header = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let mut path = parsed.path().to_string();
    if let Some(query) = parsed.query() {
        path.push('?');
        path.push_str(query);
    }

    let method = request.method.to_ascii_uppercase();
    let content_hash = match method.as_str() {
        "POST" | "PUT" | "PATCH" => {
            http_auth_b64(&http_auth_akamai_sha256(request.body.as_bytes()))
        }
        _ => String::new(),
    };
    let auth_header = format!(
        "EG1-HMAC-SHA256 client_token={client_token};access_token={access_token};timestamp={timestamp};nonce={nonce};"
    );
    let signing_key = http_auth_b64(&http_auth_akamai_hmac(
        client_secret.as_bytes(),
        timestamp.as_bytes(),
    ));
    let data =
        format!("{method}\t{scheme}\t{host_header}\t{path}\t\t{content_hash}\t{auth_header}");
    let signature = http_auth_b64(&http_auth_akamai_hmac(
        signing_key.as_bytes(),
        data.as_bytes(),
    ));
    Ok(format!("{auth_header}signature={signature}"))
}

#[cfg(test)]
mod http_auth_akamai_tests {
    use super::*;

    #[test]
    fn akamai_signature_matches_manual() {
        let fields = std::collections::BTreeMap::from([
            (http_auth_keys::CLIENT_TOKEN.to_string(), "ct".to_string()),
            (http_auth_keys::ACCESS_TOKEN.to_string(), "at".to_string()),
            (
                http_auth_keys::CLIENT_SECRET.to_string(),
                "secret".to_string(),
            ),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "https://example.com/api/v1?x=1",
            headers: "",
            body: "",
        };
        let timestamp = "20240101T000000+0000";
        let nonce = "abc123";
        let header =
            http_auth_akamai_authorization_at(&fields, &request, timestamp, nonce).unwrap();

        let auth_header = format!(
            "EG1-HMAC-SHA256 client_token=ct;access_token=at;timestamp={timestamp};nonce={nonce};"
        );
        let signing_key = http_auth_b64(&http_auth_akamai_hmac(b"secret", timestamp.as_bytes()));
        let data = format!("GET\thttps\texample.com\t/api/v1?x=1\t\t\t{auth_header}");
        let expected = http_auth_b64(&http_auth_akamai_hmac(
            signing_key.as_bytes(),
            data.as_bytes(),
        ));

        assert!(header.starts_with("EG1-HMAC-SHA256 "));
        assert!(header.contains(&format!("signature={expected}")));
    }

    #[test]
    fn akamai_hashes_body_for_post() {
        let fields = std::collections::BTreeMap::from([
            (http_auth_keys::CLIENT_TOKEN.to_string(), "ct".to_string()),
            (http_auth_keys::ACCESS_TOKEN.to_string(), "at".to_string()),
            (
                http_auth_keys::CLIENT_SECRET.to_string(),
                "secret".to_string(),
            ),
        ]);
        let request = HttpAuthRequest {
            method: "POST",
            url: "https://example.com/api",
            headers: "",
            body: "{}",
        };
        let header =
            http_auth_akamai_authorization_at(&fields, &request, "20240101T000000+0000", "n")
                .unwrap();
        assert!(header.starts_with("EG1-HMAC-SHA256 "));
        assert!(header.contains("signature="));
    }
}
