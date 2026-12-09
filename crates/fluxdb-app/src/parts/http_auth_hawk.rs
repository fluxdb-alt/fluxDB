// Hawk 鉴权（header 模式）。

pub(crate) fn http_auth_hawk_authorization(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
) -> Result<String, String> {
    let (unix, _, _) = http_auth_now_utc();
    let auto_nonce = format!(
        "{:x}",
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    );
    http_auth_hawk_authorization_at(fields, request, &unix.to_string(), &auto_nonce)
}

fn http_auth_hawk_field<'a>(
    fields: &'a std::collections::BTreeMap<String, String>,
    key: &str,
    default: &'a str,
) -> &'a str {
    match fields.get(key) {
        Some(value) if !value.trim().is_empty() => value.as_str(),
        _ => default,
    }
}

fn http_auth_hawk_sha256(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).to_vec()
}

fn http_auth_hawk_mac(algorithm: &str, key: &[u8], data: &[u8]) -> Result<String, String> {
    use hmac::{Hmac, Mac};
    let bytes = match algorithm {
        "sha1" => {
            let mut mac = Hmac::<sha1::Sha1>::new_from_slice(key)
                .map_err(|_| "Hawk HMAC 初始化失败".to_string())?;
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        "sha256" => {
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key)
                .map_err(|_| "Hawk HMAC 初始化失败".to_string())?;
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        _ => return Err("Hawk 仅支持 sha256 或 sha1".to_string()),
    };
    Ok(http_auth_b64(&bytes))
}

/// ext 在 base string / 请求头里需要转义反斜杠与换行。
fn http_auth_hawk_escape_ext(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\n', "\\n")
}

fn http_auth_hawk_authorization_at(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
    default_timestamp: &str,
    default_nonce: &str,
) -> Result<String, String> {
    use http_auth_keys as keys;
    let auth_id = http_auth_hawk_field(fields, keys::AUTH_ID, "")
        .trim()
        .to_string();
    let auth_key = fields.get(keys::AUTH_KEY).map(String::as_str).unwrap_or("");
    if auth_id.is_empty() || auth_key.trim().is_empty() {
        return Err("Hawk 鉴权需要 Auth ID 与 Auth Key".to_string());
    }
    let algorithm = http_auth_hawk_field(fields, keys::ALGORITHM, "sha256")
        .trim()
        .to_ascii_lowercase();
    let timestamp = match fields.get(keys::TIMESTAMP).map(|value| value.trim()) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => default_timestamp.to_string(),
    };
    let nonce = match fields.get(keys::NONCE).map(|value| value.trim()) {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => default_nonce.to_string(),
    };
    let extra = fields
        .get(keys::EXTRA_DATA)
        .map(String::as_str)
        .unwrap_or("");

    let parsed = url::Url::parse(request.url).map_err(|_| "Hawk 鉴权需要合法的 URL".to_string())?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "Hawk 鉴权需要 URL 含主机名".to_string())?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "Hawk 鉴权无法确定端口".to_string())?;
    let mut resource = parsed.path().to_string();
    if let Some(query) = parsed.query() {
        resource.push('?');
        resource.push_str(query);
    }

    let method = request.method.to_ascii_uppercase();
    let body_hash = if request.body.is_empty() {
        String::new()
    } else {
        http_auth_b64(&http_auth_hawk_sha256(request.body.as_bytes()))
    };
    let escaped_ext = http_auth_hawk_escape_ext(extra);

    let base = format!(
        "hawk.1.header\n{timestamp}\n{nonce}\n{method}\n{resource}\n{host}\n{port}\n{body_hash}\n{escaped_ext}\n"
    );
    let mac = http_auth_hawk_mac(&algorithm, auth_key.as_bytes(), base.as_bytes())?;

    let mut header = format!("Hawk id=\"{auth_id}\", ts=\"{timestamp}\", nonce=\"{nonce}\"");
    if !body_hash.is_empty() {
        header.push_str(&format!(", hash=\"{body_hash}\""));
    }
    if !escaped_ext.is_empty() {
        header.push_str(&format!(", ext=\"{escaped_ext}\""));
    }
    header.push_str(&format!(", mac=\"{mac}\""));
    Ok(header)
}

#[cfg(test)]
mod http_auth_hawk_tests {
    use super::*;

    #[test]
    fn hawk_mac_matches_manual_hmac() {
        let fields = std::collections::BTreeMap::from([
            (
                http_auth_keys::AUTH_ID.to_string(),
                "dh37fgj492je".to_string(),
            ),
            (
                http_auth_keys::AUTH_KEY.to_string(),
                "werxhqb98rpaxn39848xrunpaw3489ruxnpa98w4rxn".to_string(),
            ),
            (http_auth_keys::NONCE.to_string(), "j4h3g2".to_string()),
            (
                http_auth_keys::TIMESTAMP.to_string(),
                "1353832234".to_string(),
            ),
            (
                http_auth_keys::EXTRA_DATA.to_string(),
                "some-app-ext-data".to_string(),
            ),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "http://example.com:8000/resource/1?b=1&a=2",
            headers: "",
            body: "",
        };
        let header = http_auth_hawk_authorization(&fields, &request).unwrap();

        let base = "hawk.1.header\n1353832234\nj4h3g2\nGET\n/resource/1?b=1&a=2\nexample.com\n8000\n\nsome-app-ext-data\n";
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(b"werxhqb98rpaxn39848xrunpaw3489ruxnpa98w4rxn").unwrap();
        mac.update(base.as_bytes());
        let expected = http_auth_b64(&mac.finalize().into_bytes());

        assert!(header.contains("id=\"dh37fgj492je\""));
        assert!(header.contains(&format!("mac=\"{expected}\"")));
        assert!(!header.contains("hash="));
    }

    #[test]
    fn hawk_hashes_non_empty_body_and_escapes_ext() {
        let fields = std::collections::BTreeMap::from([
            (http_auth_keys::AUTH_ID.to_string(), "id".to_string()),
            (http_auth_keys::AUTH_KEY.to_string(), "key".to_string()),
            (http_auth_keys::NONCE.to_string(), "n".to_string()),
            (http_auth_keys::TIMESTAMP.to_string(), "1".to_string()),
            (
                http_auth_keys::EXTRA_DATA.to_string(),
                "a\\nb\nc".to_string(),
            ),
        ]);
        let request = HttpAuthRequest {
            method: "POST",
            url: "https://example.com/x",
            headers: "",
            body: "payload",
        };
        let header = http_auth_hawk_authorization(&fields, &request).unwrap();
        assert!(header.contains("hash=\""));
        assert!(header.contains("ext=\"a\\\\nb\\nc\""));
        assert!(header.contains("mac=\""));
    }
}
